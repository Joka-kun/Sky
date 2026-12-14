#!/usr/bin/env python3
# Sky by NEXCORE · Created by Teo
# Copyright (c) 2026 Teo
# SPDX-License-Identifier: MPL-2.0
"""Offline macOS regression. Use a disposable HOME and an executable CLI fixture."""
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time

NEON = "gemini-4-neon-medium"
HYDROGEN = "gemini-4-hydrogen-medium"
VARIANTS = {
    "gemini-4-carbon": ("low", "medium", "high"),
    "gemini-4-neon": ("low", "medium", "high", "xhigh"),
    "gemini-4-hydrogen": ("low", "medium", "high", "xhigh"),
}
OUTER = ["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)"]
CHECK = "python3 -I -B tests/check.py"

FIXTURE = r'''#!/usr/bin/env python3
import json
import os
from pathlib import Path
import sys
import time

home = Path.home()
with (home / "calls").open("a") as log:
    print("called", file=log)
args = sys.argv[1:]
assert args[0] == "--model"
model = args[1]
with (home / "models").open("a") as log:
    print(model, file=log)
assert args[2:-1] == ["--mode", "accept-edits", "--sandbox", "--output-format", "stream-json", "--print"]
assert "SKY_API_KEY" not in os.environ and "GEMINI_API_KEY" not in os.environ
brief = json.loads(Path("SKY-BRIEF.md").read_text())
assert not Path("tests/check.py").exists() and not Path("ignored.txt").exists()
assert "check.py" not in str(brief)
assert Path("spec.md").read_text() == "Produce OK"
assert Path("answer.txt").read_text() == "TODO"
assert "answer.txt" in brief["writable"] and "note.txt" in brief["create"]
mode = (home / "case").read_text()
if mode == "unavailable":
    print(json.dumps(dict(event="result",result=dict(status="ERROR",error="invalid model selection (private marker)"))))
    sys.exit(1)
if mode == "mismatch":
    model = "gemini-4-hydrogen-medium"
print(json.dumps(dict(event="init", conversation_id="a", init=dict(cwd=os.getcwd(),model=model))), flush=True)
if mode == "quota":
    print(json.dumps(dict(event="result",result=dict(conversation_id="a", status="ERROR",error="quota exhausted - private marker"))))
    sys.exit(1)
if mode == "cancel":
    time.sleep(60)
print(json.dumps(dict(event="step_update", step_update=dict(conversation_id="a", step_type="tool"))))
Path("answer.txt").write_text("wrong" if mode == "bad_check" else "OK")
if mode == "symlink":
    Path("note.txt").symlink_to("answer.txt")
else:
    Path("note.txt").write_text("done")
if mode == "no_change":
    Path("answer.txt").write_text("TODO")
    Path("note.txt").unlink()
if mode == "extra":
    Path(".hidden").write_text("unexpected")
if mode == "readonly":
    Path("spec.md").write_text("changed")
if mode == "incomplete":
    sys.exit(0)
usage = dict(input_tokens=42,output_tokens=11,cache_read_tokens=13,total_tokens=53)
event = dict(event="result", result=dict(conversation_id="a",status="SUCCESS",response="private marker",usage=usage))
print(json.dumps(event))
if mode == "duplicate":
    print(json.dumps(event))
if mode == "nonzero":
    sys.exit(1)
'''

def invoke(command, env, code=0):
    p = subprocess.run(command, cwd=env["HOME"], env=env, capture_output=True, timeout=30, text=True)
    assert p.returncode == code, (p.returncode, p.stderr[:500], p.stdout[:500])
    return json.loads(p.stdout or p.stderr)


def delegate(reg, env, args, prefix, *, check_schema=False, deny=False):
    process = subprocess.Popen([*prefix, reg["command"], *reg["args"]], cwd=env["HOME"], env=env,
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
    replies = queue.Queue()

    def receive():
        for line in process.stdout:
            replies.put(json.loads(line))
        replies.put(None)

    def rpc(number, method, params):
        request = dict(jsonrpc="2.0", method=method, id=number, params=params)
        process.stdin.write(json.dumps(request) + "\n")
        process.stdin.flush()
        response = replies.get(timeout=40)
        assert response and response["id"] == number, response
        return response["result"]

    thread = threading.Thread(target=receive, daemon=True)
    thread.start()
    try:
        rpc(1, "initialize", {"protocolVersion": "2025-06-18"})
        if check_schema:
            tools = rpc(3, "tools/list", {})["tools"]
            props = next(t for t in tools if t["name"] == "sky_delegate")["inputSchema"]["properties"]
            assert props["reasoning_effort"]["enum"] == ["low", "medium", "high", "xhigh"]
            assert "gemini-4-carbon-high" in props["model"]["enum"]
        response = rpc(2, "tools/call", {"name": "sky_delegate", "arguments": args})
        if deny:
            assert "operator grant" in str(response), response
            return
        return json.loads(response["content"][0]["text"])
    finally:
        process.stdin.close()
        process.wait(timeout=10)
        thread.join(timeout=1)
        process.stdout.close()


def check_http_preflight(binary, home, env, project, args):
    """No provider contact even when doctor explicitly requests a probe."""
    attempts = []

    class Counter(BaseHTTPRequestHandler):
        def do_POST(self):
            attempts.append(self.path)
            self.send_error(503)

    base = home / "http"
    sky = base / "bin/sky-rs"
    invoke([binary, "install", "--prefix", base], env)
    with ThreadingHTTPServer(("127.0.0.1", 0), Counter) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            url = f"http://127.0.0.1:{server.server_port}/v1"
            invoke([sky, "setup", "--native-sandbox", "--base-url", url, "--model", "fixture"], env)
            doctor = invoke([*OUTER, sky, "doctor", "--check-model"], env, 1)
            assert not doctor["ok"] and doctor["model_probe_attempts"] == 0
            reg = invoke([sky, "agent-config"], env)["mcp"]
            result = delegate(reg, env, dict(args, project=str(project), request_id="nested-http"), OUTER)
            assert result["error_code"] == "CHECK_BACKEND_FAILED" and "sandbox_apply" in result["error"]
            assert not attempts, attempts
            print("nested HTTP preflight, provider requests", len(attempts), flush=True)
        finally:
            server.shutdown()
            thread.join(timeout=2)


def check_variants(binary, home, env, reg, args, command):
    models = home / "models"
    (home / "case").write_text("success")
    # Check the model received by the subprocess, not just the requested ID.
    ids = [f"{family}-{level}" for family, levels in VARIANTS.items() for level in levels]
    allowed = [flag for model in ids for flag in ("--allow-model", model)]
    server = dict(reg, args=[*reg["args"], *allowed])
    for i, model in enumerate(ids):
        models.write_text("")
        family, level = model.rsplit("-", 1)
        cli = invoke([*command[:-1], family, "--reasoning-effort", level], env)
        mcp = delegate(server, env, dict(args, request_id=f"variant-{i}", model=model),
                       [], check_schema=i == 0)
        assert cli["submitted"] and mcp["state"] == "SUCCEEDED", (cli, mcp)
        assert models.read_text().splitlines() == [model, model]
        for result in (cli, mcp):
            assert result["model"] == result["external_agent"]["reported_model"] == model
            assert result["external_agent"]["model_effort"] == level
        print("CLI + MCP", model, flush=True)

    models.write_text("")
    override = delegate(server, env, dict(args, request_id="level", reasoning_effort="xhigh"), [])
    assert override["model"] == "gemini-4-neon-xhigh"
    limited = dict(reg, args=[*reg["args"], "--allow-model", NEON])
    delegate(limited, env, dict(args, request_id="denied", model=NEON,
                                reasoning_effort="high"), [], deny=True)
    assert models.read_text().splitlines() == ["gemini-4-neon-xhigh"]
    # Also exercise a future ID outside the example catalog, and the original
    # setup failures against real installed binaries with isolated prefixes.
    for i, (name, flags, expected) in enumerate([
        ("gemini-4-carbon-high", [], "gemini-4-carbon-high"),
        (NEON, ["--reasoning-effort", "high"], "gemini-4-neon-high"),
        ("fixture-next", ["--effort", "max"], "fixture-next-max"),
    ]):
        base = home / f"model-{i}"
        sky = base / "bin/sky-rs"
        invoke([binary, "install", "--prefix", base], env)
        invoke([sky, "setup", "--native-sandbox", "--provider", "antigravity",
                "--agy-bin", home / "agy", "--model", name, *flags], env)
        config = json.loads((base / "config.json").read_text())
        assert config["model"] == expected and config["reasoning_effort"] == expected.rsplit("-", 1)[1]
        assert invoke([sky, *command[1:-2]], env)["external_agent"]["reported_model"] == expected
    once = invoke([*command[:-2], "--effort", "low"], env)
    assert once["model"] == "gemini-4-neon-low"
    assert invoke(command[:-2], env)["model"] == NEON


def exercise(binary, home):
    env = dict(HOME=str(home), PATH=os.environ["PATH"], SKY_API_KEY="fixture", GEMINI_API_KEY="fixture")
    settings = home / ".gemini/antigravity-cli/settings.json"
    settings.parent.mkdir(parents=True)
    settings.write_text('{"useG1Credits":false}')
    agy = home / "agy"
    agy.write_text(FIXTURE)
    agy.chmod(0o700)
    base = home / "isolated"
    sky = base / "bin/sky-rs"
    invoke([binary, "install", "--prefix", base], env)
    invoke([sky, "setup", "--native-sandbox", "--provider", "antigravity",
            "--agy-bin", agy, "--model", NEON], env)
    reg = invoke([sky, "agent-config"], env)["mcp"]
    doctor = invoke([sky, "doctor"], env)
    assert doctor["ok"] and doctor["model_route"] == "external_agent"
    doctor = invoke([*OUTER, sky, "doctor", "--check-model"], env, 1)
    assert "sandbox_apply" in doctor["engine_error"] and doctor["model_probe_attempts"] == 0
    project = home / "project"
    (project / "tests").mkdir(parents=True)
    (project / "spec.md").write_text("Produce OK")
    (project / "answer.txt").write_text("TODO")
    (project / "ignored.txt").write_text("not selected")
    (project / "tests/check.py").write_text(
        "from pathlib import Path\n"
        "assert Path('answer.txt').read_text() == 'OK'\n"
        "assert Path('note.txt').read_text() == 'done'\n"
        "assert not Path('SKY-BRIEF.md').exists()\n")
    args = dict(project=str(project), task="Implement the spec and create the note",
                read=["spec.md"], write=["answer.txt"], create=["note.txt"],
                check_inputs=["tests/check.py"], checks=[CHECK])
    check_http_preflight(binary, home, env, project, args)
    calls = home / "calls"
    calls.touch()
    for case in ("nested", "success"):
        (home / "case").write_text(case)
        result = delegate(reg, env, dict(args, request_id="agy-" + case), OUTER if case == "nested" else [])
        print(case, result["state"], flush=True)
        if case == "nested":
            assert result["state"] == "FAILED" and not calls.read_text()
            assert result["error_code"] == "CHECK_BACKEND_FAILED" and "sandbox_apply" in result["error"]
            assert result["usage"]["input_tokens"] == result["usage"]["output_tokens"] == 0
            assert result["external_agent"]["status"] == "NOT_STARTED"
        else:
            assert result["state"] == "SUCCEEDED", result
            assert result["external_agent"]["status"] == "SUCCEEDED"
            assert result["usage"]["input_tokens"] == 42
            assert calls.read_text().splitlines() == ["called"]
            assert result["checks"] == [{"id": "acceptance", "passed": True}]
            assert result["changed_file_count"] == 2
            assert Path(result["candidate"], "answer.txt").read_text() == "OK"
            agent = result["external_agent"]
            patch = base / "runs" / result["run_id"] / agent["patch"]
            assert hashlib.sha256(patch.read_bytes()).hexdigest() == agent["patch_sha256"]
            assert "check.py" not in patch.read_text()
    command = [sky, "run", "--project", project, "--task", args["task"], "--scoped",
               "--write", "answer.txt", "--create", "note.txt", "--read", "spec.md",
               "--check-input", "tests/check.py", "--check", CHECK, "--model", HYDROGEN]

    def run(case, code=1, launch=True):
        calls.write_text("")
        (home / "case").write_text(case)
        result = invoke(command, env, code)
        print(case, result.get("error"), flush=True)
        assert calls.read_text().splitlines() == (["called"] if launch else [])
        assert "private marker" not in str(result)
        if code:
            assert not result.get("candidate") and not result["submitted"]
        return result

    for flag in ["--apply", "--stdio"]:
        refused = subprocess.run([*command, flag], cwd=home, env=env, stdin=subprocess.DEVNULL,
                                 text=True, capture_output=True, timeout=10)
        assert refused.returncode and "candidate-only" in refused.stdout + refused.stderr
    assert calls.read_text().splitlines() == ["called"]
    assert run("hydrogen", 0)["external_agent"]["reported_model"] == HYDROGEN
    check_variants(binary, home, env, reg, args, command)
    assert run("unavailable")["error"] == "AGY_MODEL_UNAVAILABLE"
    for case in ["readonly", "extra", "symlink"]:
        result = run(case)
        assert result["error"] == "AGY_SCOPE_VIOLATION"
        assert result["external_agent"]["status"] == "SUCCEEDED"
        assert result["usage"]["cached_input_tokens"] == 13
    assert run("no_change")["error"] == "AGY_NO_CHANGES"
    assert run("nonzero")["error"] == "AGY_AGENT_FAILED"
    assert run("duplicate")["error"] == "AGY_INVALID_STREAM"
    assert run("incomplete")["error"] == "AGY_INVALID_STREAM"
    assert run("quota")["error"] == "AGY_QUOTA_EXHAUSTED"
    (home / "case").write_text("success")
    hydrogen = dict(reg, args=[*reg["args"], "--allow-model", HYDROGEN])
    second = delegate(hydrogen, env, dict(args, request_id="agy-override", model=HYDROGEN), [])
    assert second["state"] == "SUCCEEDED" and second["external_agent"]["reported_model"] == HYDROGEN
    (home / "case").write_text("bad_check")
    rejected = delegate(reg, env, dict(args, request_id="agy-check-failed"), [])
    assert rejected["state"] == "FAILED" and not rejected.get("candidate")
    assert rejected["external_agent"]["status"] == "SUCCEEDED" and rejected["external_agent"]["patch_sha256"]
    command[-1] = NEON
    assert run("mismatch")["error"] == "AGY_MODEL_MISMATCH"
    result = run("bad_check")
    assert result["external_agent"]["status"] == "SUCCEEDED"
    assert result["external_agent"]["patch_sha256"] and result["status"] == "FAILED"
    assert result["usage"]["input_tokens"] == 42
    calls.write_text("")
    (home / "case").write_text("cancel")
    marker = home / "cancel"
    with subprocess.Popen([*command, "--cancel-file", marker], env=env, cwd=home,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as process:
        for _ in range(150):
            if calls.read_text():
                break
            time.sleep(0.05)
        marker.touch()
        try:
            stdout, stderr = process.communicate(timeout=10)
        finally:
            if process.poll() is None:
                process.kill()
        assert calls.read_text() and json.loads(stdout)["status"] == "CANCELLED", stderr
    settings.write_text('{"useG1Credits":true}')
    assert run("paid", launch=False)["error"] == "AGY_CREDITS_NOT_DISABLED"
    settings.write_text('{}')
    assert run("missing", launch=False)["error"] == "AGY_CREDITS_NOT_DISABLED"
    settings.write_text('{"useG1Credits":false}')
    agy.write_text(FIXTURE + "\n")
    assert run("pin", launch=False)["error"] == "AGY_BINARY_CHANGED"
    assert (project / "answer.txt").read_text() == "TODO"
    assert not (project / "note.txt").exists()


if __name__ == "__main__":
    os.umask(0o077)
    if sys.platform != "darwin":
        raise SystemExit("This regression requires macOS sandbox-exec")
    with tempfile.TemporaryDirectory() as temp:
        exercise(Path(sys.argv[1]).resolve(), Path(temp).resolve())
