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


# Pinned archive checksums from previous release manifests.
ARCHIVES = {
    "sky-native-0.1.0-beta.5.0.10-linux-x86_64.tar.gz": "192c075a9529a6ac5666fc18b3a2ef3144bd2101673ee464818c9918d1937a5e",
    "sky-native-0.1.0-beta.5.0.10-macos-arm64.tar.gz": "fde0a870b56d94d014a145bef19afa6d4e3b9944b2864075a7efe2a919e0f7e2",
    "sky-native-0.1.0-beta.5.0.10-windows-x86_64.tar.gz": "d843712ad120a95c1c97089b8a86cdf6d366f7b3d01732c55f94e7d14a134447",
    "sky-native-0.1.0-beta.5.0.9-linux-x86_64.tar.gz": "869a751667ecc2e1f06559c7223615e75ed4ca372a214738d1de64a8a210c767",
    "sky-native-0.1.0-beta.5.0.9-macos-arm64.tar.gz": "6dcb3bf2e89f32bf03e75b2b3bbaa7d3a9a6c4dd9118c03bdb31dc473886de8f",
    "sky-native-0.1.0-beta.5.0.9-windows-x86_64.tar.gz": "5ad7cb51c15b2018ab5fa6c0a06daceff495df81a562ed4cc199359341378f03",
    "sky-native-0.1.0-beta.5.0.8-linux-x86_64.tar.gz": "f4661f6edf74fff85659f7670a5f134f85ee5b4f258f44a1a75991f7d1efa955",
    "sky-native-0.1.0-beta.5.0.8-macos-arm64.tar.gz": "071388144ce9ea01b3b8ccdd5abf15a8bd6487bf75028b30d377886a9b8a1125",
    "sky-native-0.1.0-beta.5.0.8-windows-x86_64.tar.gz": "bb61ba1bd915e933b764c5d3986bf1fa539f164f9584df0e7f4be8a3541e8303",
    "sky-native-0.1.0-beta.5.0.7-linux-x86_64.tar.gz": "a63d6251a8a7c0e08f769792f213ad834ed48007c7f98c2879f52d4ed660da97",
    "sky-native-0.1.0-beta.5.0.7-macos-arm64.tar.gz": "f7b54df1103a9109f2527560177c840d24e905eb50fc03fb44a0a8e8d71b3af7",
    "sky-native-0.1.0-beta.5.0.7-windows-x86_64.tar.gz": "aeb54e621d7d35bad5f61aa76f95ff791b88086d201c4aafa2cf32fc53a0d21e",
    "sky-native-0.1.0-beta.5.0.6-linux-x86_64.tar.gz": "951174938c8ae0fd7c639288d1e525c44c128ad28ded2afc3aafbe5c07ae7355",
    "sky-native-0.1.0-beta.5.0.6-macos-arm64.tar.gz": "9682ecbd49ce9b8b35a0a1b836a31390eb7004c3cb8c4daf53267efc377fc84f",
    "sky-native-0.1.0-beta.5.0.6-windows-x86_64.tar.gz": "8974addf4150fd150b246658e0cfc34ba259a771c6721d906e6257d080732aac",
    "sky-native-0.1.0-beta.5.0.5-linux-x86_64.tar.gz": "8feaa0cbb0450dc8c87c6f91a55c04a24f413dc4293e84917b89225db5d3bb5b",
    "sky-native-0.1.0-beta.5.0.5-macos-arm64.tar.gz": "b400342114ecd4f7b1aff39140e8130dcab626e8cc8ead48d4e61f90aa438bc8",
    "sky-native-0.1.0-beta.5.0.5-windows-x86_64.tar.gz": "9439ffb2ae9f56bbacd7f5943e727dff56056a56e913ef4c026a82252816f8a6",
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
    "sky-native-0.1.0-beta.5.0.4-linux-x86_64.tar.gz": "2144067469f3832ee7d287601bb100e0a3d10491a483d5bb1c4028b3e9e86e6e",
    "sky-native-0.1.0-beta.5.0.4-macos-arm64.tar.gz": "9ccdcb154bc388690ab494f1e6a52c49de5d79263cb8c050300948cfaf4b3014",
    "sky-native-0.1.0-beta.5.0.4-windows-x86_64.tar.gz": "07e562b99a72bfa7760cd8ee86e431e76069ca26c339911c4384fc846fdb7958",
    "sky-native-0.1.0-beta.5.0.3-linux-x86_64.tar.gz": "1a525e0918551d1c0cb7aeabe52bd4138474d88d6a76d55851aac3a0b2827823",
    "sky-native-0.1.0-beta.5.0.3-macos-arm64.tar.gz": "a7392ecf051aae5481cef5b9818e9ca3a2d00034557994c62045e3a9f79deb50",
    "sky-native-0.1.0-beta.5.0.3-windows-x86_64.tar.gz": "a214da194889b10724164729bbdf7bf6ebe8c420dc72dba624ebbac9ad36cdbf",
}


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_upgrade(previous, candidate, root):
    home = root / "test codex"
    home.mkdir(mode=0o700)
    env = dict(os.environ, SKY_TELEMETRY="off", CODEX_HOME=str(home))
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

    prior_hook = cli(first, "--version")["version"] in ("0.1.0-beta.5.0.8", "0.1.0-beta.5.0.9", "0.1.0-beta.5.0.10")
    if prior_hook:
        old_hooks = (home / "hooks.json").read_bytes()
        skill = Path("skills/sky-info/SKILL.md")
        old_skill = (home / skill).read_bytes()
        cli(current, "agent-config", "--base", new, "--codex", "--unregister", rejected=True)
        require(config.read_bytes() == old_config, "Wrong prefix changed the active profile")
        cli(current, "agent-config", "--base", old, "--codex", "--unregister")
        require(config.read_bytes() == initial, "Removing the old MCP touched other settings")
        require(not (home / skill).exists(), "Previous managed skill left in the profile")
        cli(current, "agent-config", "--base", new, "--codex")
    else:
        # Legacy upgrades used the documented manual replacement of this table.
        snippet = cli(current, "agent-config", "--base", new)["codex_toml"]
        config.write_bytes(initial + b"\n" + snippet.encode())
    merged = config.read_bytes()
    for _ in range(2):
        installed = cli(current, "agent-config", "--base", new, "--codex")
        require(config.read_bytes() == merged, "Registration is not idempotent")
    if prior_hook:
        require((home / skill).read_bytes() == (new / skill).read_bytes(), "Stale profile skill")
    require(installed["info_hook"]["status"] == "registered", "Missing Sky info hook")

    def skill_context():
        return subprocess.run([current, "sky-info-hook"], env=env, capture_output=True,
                              input=b'{"hook_event_name":"UserPromptSubmit","prompt":"What is Sky?"}',
                              check=True, timeout=5).stdout

    require(b"sky_costs.py --markdown" in skill_context(), "Hook missing after upgrade")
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
    if prior_hook:
        cli(current, "agent-config", "--base", new, "--codex", "--unregister")
    else:
        config.write_bytes(old_config)
    cli(first, "agent-config", "--base", old, "--codex")
    if prior_hook:
        require((home / "hooks.json").read_bytes() == old_hooks, "Rollback changed the previous hook")
        require((home / skill).read_bytes() == old_skill, "Rollback changed the previous skill")
    require(config.read_bytes() == old_config, "Rollback changed the previous registration")
    require(not skill_context(), "Inactive Sky installation still injects skill on rollback")
    if prior_hook:
        # Exercise removal again after rollback, this time with an operator edit.
        edited = old_skill + b"\nLocal customization\n"
        (home / skill).write_bytes(edited)
        cli(current, "agent-config", "--base", old, "--codex", "--unregister")
        require((home / skill).read_bytes() == edited, "Removed a customized profile skill")
    return {"from": cli(first, "--version")["version"],
            "to": cli(current, "--version")["version"], "rollback": True, "hook_silent_after_rollback": True}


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
