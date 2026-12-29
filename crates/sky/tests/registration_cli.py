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
SKILL = Path("skills/sky-info/SKILL.md")
SOURCE = Path(__file__).resolve().parents[1] / SKILL
WAIT_DIRECTIVE = '// @exec: {"yield_time_ms": 720000}'


def cli(binary, profile, *args, ok=True):
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR") if k in os.environ}
    env["SKY_TELEMETRY"] = "off"
    env.update(CODEX_HOME=str(profile), HOME=str(profile.parent), USERPROFILE=str(profile.parent))
    result = subprocess.run([binary, *args], env=env, capture_output=True, encoding="utf-8", timeout=60)
    if ok:
        assert result.returncode == 0, (args, result.stderr)
        return json.loads(result.stdout)
    assert result.returncode != 0, (args, result.stdout)
    return result.stderr


def submit(binary, profile, prompt="Как Sky проверяет PR?", raw=None, mode=None):
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot", "WINDIR") if k in os.environ}
    env.update(CODEX_HOME=str(profile), HOME=str(profile.parent), USERPROFILE=str(profile.parent))
    if mode is not None:
        env["SKY_DELEGATION"] = mode
    if raw is None:
        raw = json.dumps({"hook_event_name": "UserPromptSubmit", "prompt": prompt}).encode()
    result = subprocess.run([binary, "sky-info-hook"], env=env, input=raw,
                            capture_output=True, check=True, timeout=5)
    assert not result.stderr
    return result.stdout


def hook_profiles(root, outer, register):
    # Each tuple records the exact operator bytes expected after removal.
    restore = []
    for label, seed, status in (
        ("existing", b' \r\n{ "hooks": {"Stop":[], "UserPromptSubmit": ['
                     b'{"hooks":[{"type":"command","command":"echo hand-picked"}]} ] } }\r\n', "registered"),
        ("foreign-hook", b'{"hooks":{"UserPromptSubmit":[{"hooks":['
                         b'{"type":"command","command":"other sky-info-hook"}]}]}}', "preserved"),
        ("invalid", b'{"hooks":{"UserPromptSubmit":true}}', "unavailable"),
        ("broken", b'{"hooks":', "unavailable"),
    ):
        home = root / label
        home.mkdir()
        path = home / "hooks.json"
        path.write_bytes(seed)
        assert cli(outer, home, *register)["info_hook"]["status"] == status
        if status == "registered":
            groups = json.loads(path.read_bytes())["hooks"]["UserPromptSubmit"]
            assert len(groups) == 2 and groups[0]["hooks"][0]["command"] == "echo hand-picked"
        else:
            assert path.read_bytes() == seed
        restore.append((path, seed))
    home = root / "inline hooks"
    home.mkdir()
    config = home / "config.toml"
    seed = (b'# operator\r\n[[hooks.UserPromptSubmit]]\r\n[[hooks.UserPromptSubmit.hooks]]\r\n'
            b'type = "command"\r\ncommand = "echo mine"\r\n')
    config.write_bytes(seed)
    for _ in range(2):
        state = cli(outer, home, *register)["info_hook"]
        assert state["status"] == "registered" and state["file"] == "config.toml"
    assert not (home / "hooks.json").exists()
    assert len(tomllib.loads(config.read_text())["hooks"]["UserPromptSubmit"]) == 2
    restore.append((config, seed))
    home = root / "edited hook"
    cli(outer, home, *register)
    path = home / "hooks.json"
    original = path.read_bytes()
    edited = original.replace(b"sky-info-hook", b"operator-hook")
    assert edited != original
    path.write_bytes(edited)
    assert cli(outer, home, *register)["info_hook"]["status"] == "preserved"
    restore.append((path, edited))
    home = root / "removed hook"
    cli(outer, home, *register)
    (home / "hooks.json").unlink()
    assert cli(outer, home, *register)["info_hook"]["status"] == "preserved"
    assert not (home / "hooks.json").exists()
    home = root / "state only"
    home.mkdir()
    config = home / "config.toml"
    seed = b'[features]\nhooks = false\n[hooks.state."existing"]\nenabled = false\ntrusted_hash = "keep"\n'
    config.write_bytes(seed)
    assert cli(outer, home, *register)["info_hook"]["file"] == "hooks.json"
    assert tomllib.loads(config.read_text())["hooks"] == tomllib.loads(seed.decode())["hooks"]
    assert tomllib.loads(config.read_text())["features"]["hooks"] is False
    restore.append((config, seed))
    # An operator may add a new group while the Sky hook is installed.
    path = home / "hooks.json"
    data = json.loads(path.read_bytes())
    later = {"hooks": [{"type": "command", "command": "echo later"}]}
    data["hooks"]["UserPromptSubmit"].append(later)
    path.write_text(json.dumps(data))
    expected = {"hooks": {"UserPromptSubmit": [later]}}
    restore.append((path, json.dumps(expected).encode()))
    if os.name == "posix":
        home = root / "linked hook"
        home.mkdir()
        outside = root / "external-hooks.json"
        outside.write_bytes(b"{}")
        (home / "hooks.json").symlink_to(outside)
        assert cli(outer, home, *register)["info_hook"]["status"] == "unavailable"
        restore.append((outside, b"{}"))
    return restore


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
    if "sky_delegate" in terminal_tools:
        assert "https://github.com/teo-nex/Sky" in instructions and "without polling" in instructions
        assert "Sky Auto" in instructions and "each new step" in instructions and "architecture" in instructions
        assert "relevant diff" in descriptions["sky_delegate"]
        assert "review a PR" in descriptions["sky_delegate"] and "pinned diff" in descriptions["sky_delegate"]
        assert "original ID" in descriptions["sky_result"]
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
            init = request(1, "initialize", {"clientInfo": {"name": "pi", "version": "fixture"}})
            assert "https://github.com/teo-nex/Sky" in init["instructions"]
            assert "coverage gaps" in init["instructions"] and "without polling" in init["instructions"]
            first = request(2, "tools/list", {})
            description = first["tools"][0]["description"]
            assert "SUCCEEDED" in description and "relevant diff" in description and "second review" in description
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
    for subcommand, term in (("agent-config", "sky-info"), ("install", "SKILL.md"),
                             ("benchmark", "sky_costs.py")):
        help_text = subprocess.check_output([outer, subcommand, "--help"], text=True)
        assert term in help_text
    installed_receipt = cli(outer, profile, "install", "--prefix", base)
    bundled = base / SKILL
    assert bundled.is_file() and bundled.read_bytes() == SOURCE.read_bytes()
    guide = bundled.read_text(encoding="utf-8")
    assert len(guide.splitlines()) <= 10
    for term in ("Sky#readme", "releases/latest", "docs/RESULTS.md", "Luna 6", "PR review",
                 "pinned diff", "SUCCEEDED", "user benchmarks", "API USD", "parent + all workers",
                 "failures and retries", "uncached, cached and output", "sky_costs.py --markdown",
                 "docs/BENCHMARKS.md", "savings in USD and %", "sky_result", "Flag missing data"):
        assert term in guide, term
    assert Path(installed_receipt["info_skill"]).samefile(bundled)
    assert not (profile / "skills").exists()
    bundled.write_bytes(b"edited")
    cli(outer, profile, "verify", "--base", base, ok=False)
    bundled.write_bytes(SOURCE.read_bytes())
    cli(outer, profile, "verify", "--base", base)
    cli(outer, profile, "setup", "--base", base, "--engine", "host", "--model", "fixture")
    cli(outer, profile, "agent-config", "--base", base)
    assert not (profile / "hooks.json").exists()
    native_catalog_survives_model_change(outer, base, profile)
    register = ("agent-config", "--base", base, "--codex")

    for conflict in ('[mcp_servers."sky"]\ncommand = "foreign"\n',
                     '[mcp_servers . sky]\ncommand = "foreign"\n',
                     'mcp_servers = { sky = { command = "foreign" } }\n'):
        assert tomllib.loads(conflict)["mcp_servers"]["sky"]["command"] == "foreign"
        target.write_bytes(conflict.encode())
        cli(outer, profile, *register, ok=False)
        assert target.read_bytes() == conflict.encode()
        assert not (profile / "skills").exists()
    print("K07: three valid conflicting forms preserved byte-for-byte", flush=True)

    original = (b'# operator profile\n[projects."/a"]\ntrust_level = "trusted"\n'
                b'[projects."/b"]\ntrust_level = "trusted"\n'
                b'[mcp_servers.other] # keep\ncommand = "other"\n')
    target.write_bytes(original)
    result = cli(outer, profile, *register)
    skill = profile / SKILL
    assert result["client_loaded"] == "unverified"
    assert result["info_skill"]["status"] == "installed"
    assert Path(result["info_skill"]["path"]).samefile(skill)
    assert skill.read_bytes() == SOURCE.read_bytes()
    extras = result["info_skill"]["additional"]
    assert {Path(row["path"]).parent.name for row in extras} == {"sky", "sky-review", "sky-doctor", "sky-cost"}
    for row in extras:
        path = Path(row["path"])
        assert row["status"] == "installed"
        # Windows receipts may use the extended-length prefix. Compare
        # identity against the expected profile before verifying its bytes.
        relative = Path("skills") / path.parent.name / "SKILL.md"
        assert path.samefile(profile / relative)
        assert path.read_bytes() == (base / relative).read_bytes()
    edited_extra = Path(extras[1]["path"])
    edited_extra.write_bytes(b"custom review skill")
    original_skill_time = skill.stat().st_mtime_ns
    before = target.read_bytes()
    doc = tomllib.loads(before.decode())
    for name in ("DO_NOT_TRACK", "SKY_TELEMETRY", "SKY_PREFIX_READ", "SKY_DELEGATION"):
        assert doc["mcp_servers"]["sky"]["env_vars"].count(name) == 1
        assert result["mcp"]["env_vars"].count(name) == 1
    assert doc["projects"] == {p: {"trust_level": "trusted"} for p in ("/a", "/b")}
    assert doc["mcp_servers"]["other"] == {"command": "other"}
    session = doc["mcp_servers"]["sky"]
    installed = base / "bin" / ("sky-rs.exe" if os.name == "nt" else "sky-rs")
    hook = profile / "hooks.json"
    hooks = hook.read_bytes()
    if os.name == "nt":
        group, = json.loads(hooks)["hooks"]["UserPromptSubmit"]
        command = group["hooks"][0]["command"]
        assert command == f'"{installed}" sky-info-hook'
        old_command = '"' + "\\\\?\\" + command[1:]
        legacy = hooks.replace(json.dumps(command).encode(), json.dumps(old_command).encode())
        assert legacy != hooks
        hook.write_bytes(legacy)
        assert cli(outer, profile, *register)["info_hook"]["status"] == "registered"
        assert hook.read_bytes() == hooks
        event = json.dumps({"hook_event_name":"UserPromptSubmit","prompt":"continue"}).encode()
        with_spaces = subprocess.run(command, shell=True, input=event, check=True, capture_output=True,
                                     env=dict(os.environ, CODEX_HOME=str(profile), SKY_TELEMETRY="off"), timeout=10)
        assert json.loads(with_spaces.stdout)["hookSpecificOutput"]["additionalContext"].startswith("Sky Auto")
    assert result["info_hook"]["status"] == "registered" and result["info_hook"]["trust"] == "unchanged"
    assert "hooks" not in doc
    body = guide.split("\n---\n", 1)[1].strip()
    assert result["info_hook"]["mode"] == "auto"
    def context(prompt, mode=None):
        output = json.loads(submit(installed, profile, prompt, mode=mode))["hookSpecificOutput"]
        assert output["hookEventName"] == "UserPromptSubmit"
        return output["additionalContext"]
    auto = context("продолжи")
    assert auto.startswith("Sky Auto") and len(auto) < 400
    assert context("Sky user-prompt-marker") == auto + "\nSky (sky-info skill)\n" + body
    for text in ("Review this PR", "fix CANARY", "исправь опечатку на сайте", "разберись",
                 "запускай тесты", "blue sky", "design a 3D logo", "Skype"):
        assert context(text) == auto
    assert context("Продолжи", "ask").startswith("Sky Ask")
    for mode in ("manual", "bad-mode"):
        assert context("Продолжи", mode).startswith("Sky Manual")
    for raw in (b"", b"{", b'{"hook_event_name":"Stop","prompt":"Sky"}',
                b'{"hook_event_name":"UserPromptSubmit","prompt":42}',
                b'{"hook_event_name":"UserPromptSubmit","prompt":"Sky"}' + b" " * 1048576):
        assert not submit(installed, profile, raw=raw)
    for prompt in ("  ", "$sky-info Sky", "$sky", "$sky-review", "$sky-cost", "$sky-doctor", "работай без Ская", "No Sky"):
        assert not submit(installed, profile, prompt)
    off = b'\n[[skills.config]]\nname = "sky-info"\nenabled = false\n'
    by_path = f'\n[[skills.config]]\npath = {json.dumps(str(skill))}\nenabled = '.encode()
    for suffix in (off, by_path + b'false\n'):
        target.write_bytes(before + suffix)
        assert not submit(installed, profile)
    target.write_bytes(before + off + by_path + b'true\n')
    assert submit(installed, profile)
    target.write_bytes(before)
    # A launcher can opt in only for this exact prefix and absolute command.
    def wrapped(launcher, pin, install_path):
        target.write_text("[mcp_servers.sky]\ncommand = " + json.dumps(str(launcher)) +
                          "\nargs = " + json.dumps([*session["args"][:-1], str(install_path)]) +
                          "\nenv = { SKY_HOOK_LAUNCHER = " + json.dumps(str(pin)) + " }\n")
        return submit(installed, profile, "продолжи")
    launcher = root / "operator-launcher"
    assert not wrapped(launcher, "different", session["args"][-1])
    assert not wrapped(launcher, launcher, root / "other-install")
    assert not wrapped("relative", "relative", session["args"][-1])
    assert wrapped(launcher, launcher, session["args"][-1])
    target.write_bytes(before)
    recover_hooks = hook_profiles(root, outer, register)
    assert result["mcp"] == session and os.path.samefile(session["command"], installed)
    assert os.path.samefile(session["args"][-1], base)
    header = "[mcp_servers.sky]\n"
    prefix, fields = before.decode().split(header)
    reordered = (prefix + header + "\n".join(reversed(fields.splitlines())) + "\n").encode()
    target.write_bytes(reordered)
    assert tomllib.loads(reordered.decode()) == doc
    cli(outer, profile, *register)
    assert target.read_bytes() == reordered
    assert hook.read_bytes() == hooks
    assert skill.stat().st_mtime_ns == original_skill_time
    assert not (root / ".codex" / SKILL).exists()
    assert not (root / ".agents" / SKILL).exists()
    assert not (profile / "AGENTS.md").exists()
    customized = root / "custom profile"
    cli(outer, customized, *register)
    (customized / SKILL).write_bytes(b"edited after registration")
    assert not submit(installed, customized)
    assert cli(outer, customized, *register)["info_skill"]["status"] == "preserved"
    for label, content in [("same", SOURCE.read_bytes()), ("foreign", b"existing operator skill")]:
        preexisting = root / label
        (preexisting / SKILL).parent.mkdir(parents=True)
        (preexisting / SKILL).write_bytes(content)
        state = cli(outer, preexisting, *register)["info_skill"]
        assert state["status"] == "preserved"
        assert not (preexisting / "hooks.json").exists()
        assert (preexisting / SKILL).read_bytes() == content
    sibling = root / "other skills" / "skills" / "mine" / "SKILL.md"
    sibling.parent.mkdir(parents=True)
    sibling.write_bytes(b"untouched")
    cli(outer, root / "other skills", *register)
    assert (root / "other skills" / SKILL).read_bytes() == SOURCE.read_bytes()
    if os.name == "posix":
        outside = root / "external"
        outside.mkdir()
        linked = root / "linked profile"
        linked.mkdir()
        (linked / "skills").symlink_to(outside, target_is_directory=True)
        assert cli(outer, linked, *register)["info_skill"]["status"] == "unavailable"
        assert not list(outside.iterdir())
        moved = root / "changed path"
        cli(outer, moved, *register)
        (moved / SKILL).parent.rename(outside / "sky-info")
        (moved / "skills" / "sky-info").symlink_to(outside / "sky-info", target_is_directory=True)
    print("Sky info skill installed once, preserved user content and profile boundaries")
    print("K09/K12/K13: two trusted projects, reordered fields, comma in one argument", flush=True)

    # Code Mode decides when to yield before a dynamic tool can answer.
    # Re-registration upgrades profiles with an existing MCP entry as well.
    modes = [
        ('[features.code_mode]\nenabled = true\nexperimental_show_cell_overhead = true\n', 300000),
        ('[features]\ncode_mode = true # operator\n', 300000),
        ('features = { code_mode = { enabled = true } }\n', 300000),
        ('[features]\ncode_mode = false\n', None),
        ('[features.code_mode]\nenabled = false\n', None),
        ('[features.code_mode]\nenabled = true\ndefault_exec_yield_time_ms = 9000\n', 9000),
        ('[features.code_mode]\nenabled = true\ndefault_exec_yield_time_ms = 120000\n', 120000),
        ('[features]\r\ncode_mode_only = true\r\n', 300000),
        ('[features]\r\ncode_mode = true # operator', 300000),
        ('[features]\ncode_mode_only = true\n[features.code_mode]\nexperimental_show_cell_overhead = true\n', 300000),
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
        if index == 1:
            # Simulate the legacy installer, then upgrade and restore its boolean on uninstall.
            record = next(f for f in (base / "codex-registrations").glob("*.json")
                          if Path(json.loads(f.read_text())["path"]).samefile(config))
            data = json.loads(record.read_text())
            data["wait_origin"] = "bool"
            record.write_text(json.dumps(data))
            config.write_bytes(registered.replace(b"300000", b"120000"))
            cli(outer, home, *register)
            assert config.read_bytes() == registered
        cleanups.append((config, seed))
    edited = root / "changed yield"
    edited.mkdir()
    edited_config = edited / "config.toml"
    edited_config.write_text(modes[0][0])
    cli(outer, edited, *register)
    edited_config.write_text(edited_config.read_text().replace("300000", "25000"))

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
    assert not skill.exists()
    assert edited_extra.read_bytes() == b"custom review skill"
    assert all(not Path(row["path"]).exists() for row in extras if Path(row["path"]) != edited_extra)
    assert not hook.exists()
    for path, content in recover_hooks:
        assert path.read_bytes() == content, path
    print("Sky prompt hook: scoped context, settings, ownership and uninstall passed", flush=True)
    assert (second / SKILL).read_bytes() == SOURCE.read_bytes()
    assert (customized / SKILL).read_bytes() == b"edited after registration"
    assert (root / "same" / SKILL).read_bytes() == SOURCE.read_bytes()
    assert (root / "foreign" / SKILL).read_bytes() == b"existing operator skill"
    assert sibling.read_bytes() == b"untouched" and not (root / "other skills" / SKILL).exists()
    if os.name == "posix":
        assert (outside / "sky-info" / "SKILL.md").read_bytes() == SOURCE.read_bytes()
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
