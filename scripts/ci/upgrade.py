"""Exercise the documented side-by-side upgrade in a disposable Codex profile."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import tomllib


# Pinned archive checksums from the 4.9, 4.9.1 and 4.9.2 release manifests.
ARCHIVES = {
    "sky-native-0.1.0-beta.4.9-linux-x86_64.tar.gz": "5a24cb4f043d09320de9ee8c56f2ec5df3b9e08385bb69ccb61e61a437655146",
    "sky-native-0.1.0-beta.4.9-macos-arm64.tar.gz": "b8e4eaa87033fa3ba89566f1869d9350715681ab33bec20e6d5b6139c03e2f65",
    "sky-native-0.1.0-beta.4.9-windows-x86_64.tar.gz": "a9aed7e2778bfaf516db5db0a856a2a40d6bc248f8482eb8f319e9789a52a245",
    "sky-native-0.1.0-beta.4.9.1-linux-x86_64.tar.gz": "a595b4c15fd3340382317800adbbf922c433fc7c97d61179ef7cf2a4a75f747e",
    "sky-native-0.1.0-beta.4.9.1-macos-arm64.tar.gz": "a2c15cde21fb230ea4eb160e52abef7b5c79755ddafee9812f801623965b0b8b",
    "sky-native-0.1.0-beta.4.9.1-windows-x86_64.tar.gz": "1fb49566f47fd3341d9509f81bb0d621c168cbfa2e9407aef9e88ed7cfc9094f",
    "sky-native-0.1.0-beta.4.9.2-linux-x86_64.tar.gz": "7c939e26337653e61e02c8613c43c63a35d6967fe8ece59430ea30e255c98805",
    "sky-native-0.1.0-beta.4.9.2-macos-arm64.tar.gz": "4efb8dc7916199d2d797fdf4858a919cc36768b4f87f07340db8b29051abee64",
    "sky-native-0.1.0-beta.4.9.2-windows-x86_64.tar.gz": "eb41e0c6eecf3693dbfcbf33897224d86106c68082db42d001e0838b13c9974e",
    "sky-native-0.1.0-beta.5.0.2-linux-x86_64.tar.gz": "e57e472f89c2a6add9ef6b34f1ff67533eef3a0887f055ef4a0ef0408e1fc772",
    "sky-native-0.1.0-beta.5.0.2-macos-arm64.tar.gz": "de35d551bc845f2ddc1b1b050ca91ba74c749ca5f2d3768ecdc8c36fd683e8ab",
    "sky-native-0.1.0-beta.5.0.2-windows-x86_64.tar.gz": "2c82a6cab5b7a7d79be16c716d6c2f340ec30b9f598e4a56212ce973d9d183e2",
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_upgrade(previous, candidate, root):
    home = root / "test codex"
    home.mkdir(mode=0o700)
    env = dict(os.environ, CODEX_HOME=str(home))
    config = home / "config.toml"
    initial = b'# preserved\nmodel = "fixture"\n[mcp_servers.other]\ncommand = "fixture"\n'
    config.write_bytes(initial)

    def cli(binary, *args, rejected=False):
        result = subprocess.run([binary, *args], env=env, capture_output=True,
                                text=True, timeout=60)
        if rejected:
            require(result.returncode != 0, f"{args[0]} unexpectedly succeeded")
            return result.stdout + result.stderr
        require(result.returncode == 0, f"{args[0]} failed: {result.stderr} {result.stdout}")
        return json.loads(result.stdout)

    def install(binary, prefix):
        cli(binary, "install", "--prefix", prefix, "--sha256", digest(binary))
        installed = prefix / "bin" / binary.name
        require(digest(installed) == digest(binary), "Installed executable differs")
        cli(installed, "verify", "--base", prefix)
        cli(installed, "setup", "--base", prefix, "--engine", "host", "--model", "fixture",
            "--base-url", "http://127.0.0.1:43128/v1")
        return installed

    old, new = root / "old sky", root / "new sky"
    first = install(previous, old)
    cli(first, "agent-config", "--base", old, "--codex")
    old_config = config.read_bytes()
    old_settings = digest(old / "config.json")
    cli(candidate, "install", "--prefix", old, rejected=True)
    require(digest(first) == digest(previous), "Upgrade overwrote the old executable")
    current = install(candidate, new)
    error = cli(current, "agent-config", "--base", new, "--codex", rejected=True)
    require("Existing Sky registration differs" in error, "Expected registration conflict")
    require(config.read_bytes() == old_config, "Conflict modified the active registration")

    # Simulate the documented manual replacement of this one table.
    snippet = cli(current, "agent-config", "--base", new)["codex_toml"]
    config.write_bytes(initial + b"\n" + snippet.encode())
    merged = config.read_bytes()
    for _ in range(2):
        cli(current, "agent-config", "--base", new, "--codex")
        require(config.read_bytes() == merged, "Registration is not idempotent")
    doc = tomllib.loads(merged.decode())
    entry = doc["mcp_servers"]["sky"]
    require(Path(entry["command"]).samefile(current), "Registration points at wrong executable")
    args = entry["args"]
    require(Path(args[args.index("--base") + 1]).samefile(new), "Registration points at wrong base")
    require(doc["model"] == "fixture" and doc["mcp_servers"]["other"]["command"] == "fixture",
            "Unrelated configuration changed")
    cli(current, "verify", "--base", new)
    cli(first, "verify", "--base", old)
    require(digest(old / "config.json") == old_settings, "Previous settings changed")
    config.write_bytes(old_config)
    cli(first, "agent-config", "--base", old, "--codex")
    require(config.read_bytes() == old_config, "Rollback changed the previous registration")
    return {"from": cli(first, "--version")["version"],
            "to": cli(current, "--version")["version"], "rollback": True}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("candidate", type=Path)
    options = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="sky-upgrade-") as work:
        root = Path(work).resolve()
        archive = options.previous
        require(digest(archive) == ARCHIVES.get(archive.name), "Unexpected previous release archive")
        previous = root / "previous"
        with tarfile.open(archive, "r:gz") as package:
            package.extractall(previous, filter="data")
        current = options.candidate.resolve(strict=True)
        print(json.dumps(check_upgrade(previous / current.name, current, root)))
