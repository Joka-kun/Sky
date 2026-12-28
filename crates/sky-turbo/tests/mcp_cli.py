"""Exercise the Turbo binary, stdio MCP and HTTP boundary with a loopback fixture."""

import json
import os
import queue
import subprocess
import sys
import tempfile
import threading
import tomllib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls.append((self.path, self.headers.get("Authorization"), payload))
        args = {"edits": [{"path": "source.txt", "content": "after"}]}
        function = {"name": "batch_edit_verify", "arguments": json.dumps(args)}
        call = {"id": "call-1", "type": "function", "function": function}
        reply = {
            "choices": [{"message": {"role": "assistant", "tool_calls": [call]}}],
            "usage": {"prompt_tokens": 32, "completion_tokens": 12,
                      "prompt_tokens_details": {"cached_tokens": 8}},
        }
        data = json.dumps(reply).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def exercise(exe, root, server, *, offline=False):
    project = root / ("проект с пробелом" if os.name == "nt" else "project")
    base = root / ("личная база" if os.name == "nt" else "private")
    project.mkdir()
    source = project / "source.txt"
    source.write_text("before")
    (project / "check.txt").write_text("check-only-canary")
    env = dict(HOME=str(root), PATH=os.environ["PATH"],
               SKY_PROVIDER="openai", SKY_API_KEY="fixture-only",
               SKY_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1", SKY_MODEL="fixture")
    if os.name == "nt":
        for name in ("SystemRoot", "ProgramFiles", "TEMP", "TMP", "USERPROFILE", "LOCALAPPDATA", "SKY_TURBO_IMAGE"):
            if name in os.environ:
                env[name] = os.environ[name]
    if sys.platform == "linux":
        env["SKY_TURBO_TRUSTED_HOST"] = "1"

    def cli(*args):
        raw = subprocess.check_output([exe, *args, "--base", base], env=env, timeout=12)
        if os.name == "nt":
            assert raw.isascii(), "Windows CLI pipe must survive legacy PowerShell code pages"
        return json.loads(raw)

    if offline:
        assert os.name == "nt"
        # No daemon is needed on hosted Windows runners. Do not touch a real Docker context.
        env.update(ProgramFiles=str(root / "no-docker"), SKY_TURBO_TRUSTED_HOST="1",
                   SKY_TURBO_WARM_PYTHON="1", LOCALAPPDATA=str(root))
        probe = subprocess.run([exe, "doctor"], env=env, capture_output=True, timeout=12)
        doctor = json.loads(probe.stdout)
        assert probe.returncode and not doctor["ok"] and doctor["checks_engine"] == "unavailable"
        assert "Docker Desktop" in doctor["checks_error"] and Path(doctor["base"]) == root / "sky-turbo"
        subprocess.run([os.environ["COMSPEC"], "/d", "/c", "mklink", "/J", "link", "sky-turbo"],
                       cwd=root, stdout=subprocess.PIPE, check=True, timeout=10)
        try:
            rejected = subprocess.run([exe, "list", "--base", root / "link"], env=env,
                                      capture_output=True, timeout=10)
            assert rejected.returncode and b"private Turbo directory" in rejected.stderr
        finally:
            (root / "link").rmdir()
    else:
        doctor = cli("doctor")
        assert doctor["ok"]
    if os.name == "nt" and not offline:
        assert doctor["checks_engine"] == "docker-desktop"
    registration = cli("agent-config", "--codex")
    config = tomllib.loads(registration["codex_toml"])["mcp_servers"]
    assert list(config) == ["sky_turbo"] and "fixture-only" not in json.dumps(registration)
    spec = config["sky_turbo"]
    assert Path(spec["args"][-1]) == base
    replies = queue.Queue()
    proc = subprocess.Popen([spec["command"], *spec["args"]], stdout=subprocess.PIPE,
                            stdin=subprocess.PIPE, text=True, env=env, encoding="utf-8")

    def read():
        for line in proc.stdout:
            replies.put(json.loads(line))

    threading.Thread(target=read, daemon=True).start()

    def rpc(method, params):
        msg = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
        print(json.dumps(msg), file=proc.stdin, flush=True)
        response = replies.get(timeout=20)
        assert response["id"] == 1 and "fixture-only" not in json.dumps(response), response
        return response

    def tool(name, args, error=False):
        result = rpc("tools/call", {"name": name, "arguments": args})["result"]
        assert result["isError"] == error, result
        return json.loads(result["content"][0]["text"])

    try:
        protocol = "2025-06-18"
        assert rpc("initialize", {"protocolVersion": protocol})["result"]["protocolVersion"] == protocol
        if os.name == "nt":
            assert tool("sky_policy", {})["engine"] == ("unavailable" if offline else "docker-desktop")
        args = {"project": str(project), "request_id": "first", "task": "Change source.txt to after",
                "write": ["source.txt"], "check_inputs": ["check.txt"],
                "checks": ['test "$(cat source.txt)" = after && test -s check.txt']}
        bad = dict(args, checks=["true", None])
        assert rpc("tools/call", {"name": "sky_delegate", "arguments": bad})["error"]["code"] == -32602
        assert not server.calls
        if offline:
            failed = tool("sky_delegate", args, error=True)
            assert "Docker Desktop" in json.dumps(failed)
            assert not server.calls and source.read_text() == "before"
        else:
            verify_delivery(tool, args, source, server, base)
    finally:
        proc.stdin.close()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        proc.stdout.close()
    assert proc.returncode == 0


def verify_delivery(tool, args, source, server, base):
    project = source.parent
    first = tool("sky_delegate", args)
    assert first["state"] == "SUCCEEDED" and first["checks"][0]["passed"]
    if os.name == "nt":
        assert Path(first["candidate"]).is_relative_to(base / "runs")
    assert first["usage"] == {"turns": 1, "in": 32, "cached": 8, "out": 12, "cache_hit": False}
    assert source.read_text() == "before"
    second = tool("sky_delegate", dict(args, request_id="second"))
    assert second["state"] == "SUCCEEDED" and second["usage"]["cache_hit"]
    assert second["usage"]["turns"] == 0 and second["checks"][0]["passed"]
    assert second["candidate"] != first["candidate"] and second["apply_token"] != first["apply_token"]
    path, auth, payload = server.calls[0]
    assert len(server.calls) == 1 and path == "/v1/chat/completions"
    assert auth == "Bearer fixture-only" and payload["model"] == "fixture"
    assert payload["max_tokens"] == 24000
    assert "before" in json.dumps(payload) and "check-only-canary" not in json.dumps(payload)
    ref = {"project": str(project), "request_id": "second"}
    applied = tool("sky_apply", dict(ref, apply_token=second["apply_token"]))
    assert applied["ok"] and applied["receipt_saved"] and source.read_text() == "after"
    receipt = tool("sky_result", ref)
    assert "apply_token" not in receipt and receipt["applied_files"] == ["source.txt"]
    tool("sky_apply", dict(ref, apply_token=second["apply_token"]), error=True)
    tool("sky_apply", dict(ref, request_id="first", apply_token=first["apply_token"]), error=True)
    assert source.read_text() == "after" and len(server.calls) == 1


if __name__ == "__main__":
    offline = sys.argv[2:] == ["--windows-offline"]
    with tempfile.TemporaryDirectory() as temp, ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        server.calls = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            exercise(Path(sys.argv[1]).resolve(strict=True), Path(temp), server, offline=offline)
        finally:
            server.shutdown()
    print("Windows refused delegation before the provider call." if offline else
          "Turbo MCP passed. Two verified candidates, one fixture request and one apply.")
