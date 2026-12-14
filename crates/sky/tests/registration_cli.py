"""Codex registration and uninstall regressions. Run with a standalone sky-rs binary."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib

BINARY = Path(sys.argv[1]).resolve()
WAIT_DIRECTIVE = '// @exec: {"yield_time_ms": 720000}'


def cli(binary, profile, *args, ok=True):
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR") if k in os.environ}
    env.update(CODEX_HOME=str(profile), HOME=str(profile.parent), USERPROFILE=str(profile.parent))
    result = subprocess.run([binary, *args], env=env, capture_output=True, text=True, timeout=60)
    if ok:
        assert result.returncode == 0, (args, result.stderr)
        return json.loads(result.stdout)
    assert result.returncode != 0, (args, result.stdout)
    return result.stderr


def start_registered(entry, profile, terminal_tools):
    # No model call. tools/list proves the recorded command and arguments work
    # after removing the temporary distribution binary.
    requests = [
        {"id": 1, "jsonrpc": "2.0", "method": "initialize", "params": {"protocolVersion": "2025-11-25"}},
        {"id": 2, "jsonrpc": "2.0", "method": "tools/list", "params": {}},
    ]
    reply = subprocess.run([entry["command"], *entry["args"]],
                           input="".join(json.dumps(r) + "\n" for r in requests),
                           capture_output=True, text=True, timeout=30,
                           env={"PATH": os.environ["PATH"], "CODEX_HOME": str(profile),
                                "HOME": str(profile.parent), "USERPROFILE": str(profile.parent),
                                **{k: os.environ[k] for k in ("SystemRoot", "WINDIR") if k in os.environ}})
    assert reply.returncode == 0, reply.stderr
    responses = {r["id"]: r["result"] for r in map(json.loads, reply.stdout.splitlines())}
    instructions = responses[1]["instructions"]
    expected_namespace_directive = bool(terminal_tools) and "sky_delegate" not in terminal_tools
    assert (WAIT_DIRECTIVE in instructions) == expected_namespace_directive, instructions
    descriptions = {t["name"]: t["description"] for t in responses[2]["tools"]}
    assert descriptions, responses
    assert {name for name, text in descriptions.items() if WAIT_DIRECTIVE in text} == terminal_tools, descriptions
    for name in terminal_tools:
        assert "check isError" in descriptions[name], (name, descriptions[name])
        assert "require state SUCCEEDED" in descriptions[name], (name, descriptions[name])
    if not terminal_tools:
        assert {"sky_submit", "sky_review", "sky_feedback"} <= descriptions.keys(), descriptions
        assert {"sky_run", "sky_run_plan"}.isdisjoint(descriptions), descriptions


def native_catalog_survives_model_change(binary, base, profile):
    fragment = cli(binary, profile, "agent-config", "--base", base, "--client", "pi")
    server = fragment["mcpServers"]["sky"]
    config = base / "config.json"
    original = config.read_bytes()
    with subprocess.Popen([server["command"], *server["args"]], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True) as process:
        def request(index, method, params):
            process.stdin.write(json.dumps(dict(jsonrpc="2.0", id=index, method=method, params=params)) + "\n")
            process.stdin.flush()
            return json.loads(process.stdout.readline())["result"]
        try:
            request(1, "initialize", {"clientInfo": {"name": "pi", "version": "fixture"}})
            first = request(2, "tools/list", {})
            description = first["tools"][0]["description"]
            assert "functions.exec" not in description and "Configured worker model" not in description
            changed = json.loads(original)
            changed["model"] = "new-worker"
            config.write_text(json.dumps(changed))
            assert first == request(3, "tools/list", {})
        finally:
            config.write_bytes(original)
            process.stdin.close()


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    outer = root / BINARY.name
    shutil.copy2(BINARY, outer)
    base = root / "install, first"
    profile = root / "first profile"
    profile.mkdir()
    target = profile / "config.toml"
    cli(outer, profile, "install", "--prefix", base)
    cli(outer, profile, "setup", "--base", base, "--engine", "host", "--model", "fixture")
    native_catalog_survives_model_change(outer, base, profile)
    register = ("agent-config", "--base", base, "--codex")

    for conflict in ('[mcp_servers."sky"]\ncommand = "foreign"\n',
                     '[mcp_servers . sky]\ncommand = "foreign"\n',
                     'mcp_servers = { sky = { command = "foreign" } }\n'):
        assert tomllib.loads(conflict)["mcp_servers"]["sky"]["command"] == "foreign"
        target.write_bytes(conflict.encode())
        cli(outer, profile, *register, ok=False)
        assert target.read_bytes() == conflict.encode()
    print("K07: three valid conflicting forms preserved byte-for-byte", flush=True)

    original = (b'# operator profile\n[projects."/a"]\ntrust_level = "trusted"\n'
                b'[projects."/b"]\ntrust_level = "trusted"\n'
                b'[mcp_servers.other] # keep\ncommand = "other"\n')
    target.write_bytes(original)
    result = cli(outer, profile, *register)
    before = target.read_bytes()
    doc = tomllib.loads(before.decode())
    assert doc["projects"] == {p: {"trust_level": "trusted"} for p in ("/a", "/b")}
    assert doc["mcp_servers"]["other"] == {"command": "other"}
    session = doc["mcp_servers"]["sky"]
    installed = base / "bin" / ("sky-rs.exe" if os.name == "nt" else "sky-rs")
    assert result["mcp"] == session and os.path.samefile(session["command"], installed)
    assert os.path.samefile(session["args"][-1], base)
    header = "[mcp_servers.sky]\n"
    prefix, fields = before.decode().split(header)
    reordered = (prefix + header + "\n".join(reversed(fields.splitlines())) + "\n").encode()
    target.write_bytes(reordered)
    assert tomllib.loads(reordered.decode()) == doc
    cli(outer, profile, *register)
    assert target.read_bytes() == reordered
    print("K09/K12/K13: two trusted projects, reordered fields, comma in one argument", flush=True)

    # Code Mode decides when to yield before a dynamic tool can answer.
    # Re-registration upgrades profiles with an existing MCP entry as well.
    modes = [
        ('[features.code_mode]\nenabled = true\nexperimental_show_cell_overhead = true\n', 120000),
        ('[features]\ncode_mode = true # operator\n', 120000),
        ('features = { code_mode = { enabled = true } }\n', 120000),
        ('[features]\ncode_mode = false\n', None),
        ('[features.code_mode]\nenabled = false\n', None),
        ('[features.code_mode]\nenabled = true\ndefault_exec_yield_time_ms = 9000\n', 9000),
        ('[features.code_mode]\nenabled = true\ndefault_exec_yield_time_ms = 120000\n', 120000),
        ('[features]\r\ncode_mode_only = true\r\n', 120000),
        ('[features]\r\ncode_mode = true # operator', 120000),
        ('[features]\ncode_mode_only = true\n[features.code_mode]\nexperimental_show_cell_overhead = true\n', 120000),
    ]
    cleanups = []
    for index, (seed, expected_wait) in enumerate(modes):
        home = root / f"code-mode-{index}"
        home.mkdir()
        config = home / "config.toml"
        initial = seed + ("\n\n" + result["codex_toml"] if index == 0 else "")
        config.write_bytes(initial.encode())
        cli(outer, home, *register)
        registered = config.read_bytes()
        cli(outer, home, *register)
        assert registered == config.read_bytes()
        mode = tomllib.loads(registered.decode())["features"]["code_mode"]
        assert (mode.get("default_exec_yield_time_ms") if isinstance(mode, dict) else None) == expected_wait, mode
        cleanups.append((config, seed))
    edited = root / "changed yield"
    edited.mkdir()
    edited_config = edited / "config.toml"
    edited_config.write_text(modes[0][0])
    cli(outer, edited, *register)
    edited_config.write_text(edited_config.read_text().replace("120000", "25000"))

    second = root / "second profile"
    second.mkdir()
    inline = second / "config.toml"
    inline.write_text('mcp_servers = { other = { command = "keep" } } # preserve\n')
    cli(outer, second, *register)
    cli(outer, second, *register)
    assert tomllib.loads(inline.read_text())["mcp_servers"] == {"other": {"command": "keep"}, "sky": session}
    project = root / "project"
    project.mkdir()
    (project / "rules.md").write_text("Complete the fixture.\n")
    fixed_args = ("agent-init", "--base", base, "--project", project,
                  "--engine", "host", "--codex", "--scoped", "--read", "rules.md",
                  "--create", "answer.md", "--check", "sky-file-check markdown answer.md")
    policy = cli(outer, profile, *fixed_args)
    fixed = tomllib.loads((project / ".codex/config.toml").read_text())["mcp_servers"]["sky"]
    assert fixed == policy["mcp"] and os.path.samefile(fixed["command"], installed)
    assert WAIT_DIRECTIVE in (project / "AGENTS.md").read_text()
    outer.unlink()
    start_registered(session, profile, {"sky_delegate"})
    start_registered(fixed, profile, {"sky_run", "sky_run_plan"})
    print("K24: session and fixed-policy commands answered tools/list after archive removal", flush=True)

    # Recreate an external copy for Windows, which locks running executables.
    shutil.copy2(BINARY, outer)
    cli(outer, profile, "agent-remove", "--base", base, "--project", project)
    for mode, terminal_tools in [("--codex-handoff-only", {"sky_run_plan"}), ("--parent-feedback", set())]:
        cli(outer, profile, *fixed_args, mode)
        entry = tomllib.loads((project / ".codex/config.toml").read_text())["mcp_servers"]["sky"]
        start_registered(entry, profile, terminal_tools)
        instructions = (project / "AGENTS.md").read_text()
        assert (WAIT_DIRECTIVE in instructions) == bool(terminal_tools), instructions
        cli(outer, profile, "agent-remove", "--base", base, "--project", project)
    later = b'\n[mcp_servers.new]\ncommand = "later" # preserve\n'
    with target.open("ab") as output:
        output.write(later)
    expected = tomllib.loads(target.read_text())
    del expected["mcp_servers"]["sky"]
    # Replacing a recorded entry with a different installation must preserve it.
    replacement = inline.read_text().replace(session["command"].replace("\\", "\\\\"), "another-install")
    assert replacement != inline.read_text()
    inline.write_text(replacement)
    cli(outer, root / "uninstall profile", "uninstall", "--base", base, "--yes", "--purge")
    for config, seed in cleanups:
        assert tomllib.loads(config.read_text()) == tomllib.loads(seed), config.read_text()
        if "\r\n" in seed:
            assert config.read_bytes() == seed.encode(), config.read_bytes()
        if "# operator" in seed:
            assert "# operator" in config.read_text()
    assert tomllib.loads(edited_config.read_text())["features"]["code_mode"]["default_exec_yield_time_ms"] == 25000
    assert not base.exists() and inline.read_text() == replacement
    assert tomllib.loads(target.read_text()) == expected
    assert original in target.read_bytes() and later.strip() in target.read_bytes()

    base = root / "second install"
    cli(outer, profile, "install", "--prefix", base)
    cli(outer, profile, "setup", "--base", base, "--engine", "host", "--model", "fixture")
    cli(outer, profile, "agent-config", "--base", base, "--codex")
    result = tomllib.loads(target.read_text())
    assert os.path.samefile(Path(result["mcp_servers"].pop("sky")["command"]).parent.parent, base)
    assert result == expected
    print("K25: uninstall with another CODEX_HOME, preserve unrelated servers, re-register in new prefix")
