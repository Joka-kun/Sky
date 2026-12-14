"""Opt-in SSH acceptance on the disposable parser fixture in docs/SKY-5-REMOTE.ru.md.
Requires an operator-provided dedicated controller-mode test policy. No real API key.
"""
import argparse
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import threading
import time
import tomllib

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("--host", required=True)
parser.add_argument("--remote-base", required=True)
parser.add_argument("--policy-sha256", required=True)
parser.add_argument("--model", required=True)
args = parser.parse_args()
binary = args.binary.resolve(strict=True)
seen = []
waiting = threading.Event()
release = threading.Event()
cancel = False


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert self.path == "/v1/chat/completions" and body["model"] == args.model
        seen.append(self.headers["Authorization"])
        if cancel:
            waiting.set()
            release.wait(25)
            return

        def tool(index, name, **params):
            assert name in {t["function"]["name"] for t in body["tools"]}
            return dict(index=index, id=f"test{len(seen)}_{index}", type="function",
                        function=dict(name=name, arguments=json.dumps(params)))

        calls = ([tool(0, "read", path="parser.py")] if len(seen) == 1 else [
            tool(0, "edit", action="replace", path="parser.py", old="return text",
                 new="return int(text.strip())"),
            tool(1, "code_verify", complete=True),
        ])
        delta = dict(role="assistant", content="", tool_calls=calls)
        event = dict(choices=[dict(index=0, delta=delta, finish_reason="tool_calls")],
                     usage=dict(prompt_tokens=11, completion_tokens=17, total_tokens=28))
        data = ("data: " + json.dumps(event) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


with tempfile.TemporaryDirectory() as directory, ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    base = Path(directory).resolve() / "controller"
    url = f"http://127.0.0.1:{server.server_port}/v1"
    env = {k: os.environ[k] for k in ("PATH", "HOME", "SSH_AUTH_SOCK", "TMPDIR") if k in os.environ}

    def cli(*argv, data=None, ok=True):
        p = subprocess.run([binary, *argv], env=env, input=data, text=True,
                           timeout=90, capture_output=True)
        assert (p.returncode == 0) == ok, (argv, p.stderr, p.stdout)
        return p.stdout

    binary = json.loads(cli("install", "--prefix", base))["command"]
    for label in ["one", "two"]:
        cli("login", "--provider", "omp", "--account", label, "--base-url", url,
            "--token-stdin", data="fixture-" + label + "\n")
    cli("setup", "--model", args.model, "--engine", "host", "--provider", "omp",
        "--base-url", url, "--account", "one", "--account", "two")
    for target, pin in [("valid", args.policy_sha256), ("invalid", "0"*64)]:
        cli("target-add", "--target", target, "--host", args.host, "--remote-base",
            args.remote_base, "--policy-sha256", pin, "--controller")
    cli("remote-check", "--target", "invalid", ok=False)
    assert not seen
    report = json.loads(cli("remote-check", "--target", "valid"))
    assert report["controller"] and report["ok"] and report["run_disk_ready"]
    assert report["run_disk_free_bytes"] >= report["run_disk_min_bytes"] == 5 * 1024**3
    assert not seen
    config = tomllib.loads(cli("remote-config", "--target", "valid", "--codex"))
    entry = config["mcp_servers"]["sky_remote"]
    assert "env_vars" not in entry

    def advertised_tools(client):
        requests = [
            {"id": 1, "method": "initialize", "params": {"clientInfo": {"name": client, "version": "1"}}},
            {"id": 2, "method": "tools/list", "params": {}},
        ]
        frames = "".join(json.dumps(dict(r, jsonrpc="2.0")) + "\n" for r in requests)
        responses = cli(*entry["args"], data=frames).splitlines()
        init, listing = map(json.loads, responses)
        assert init["result"]["serverInfo"]["name"] == "sky-remote"
        instructions = init["result"]["instructions"]
        assert "sky_delegate once" in instructions and "auto-apply" in instructions
        assert "missing constraints" in instructions
        if client == "codex_cli_rs":
            assert "functions.exec" in instructions and "No store/load" in instructions
            assert "isError" in instructions and "SUCCEEDED" in instructions and "exit()" in instructions
            assert "yield_time_ms" in instructions and "stopping on error" in instructions
        else:
            assert "functions." not in instructions and "yield_time_ms" not in instructions
        return {t["name"]: t for t in listing["result"]["tools"]}

    codex = advertised_tools("codex_cli_rs")
    native = advertised_tools("other-client")
    assert codex.keys() == native.keys() == {"sky_delegate", "sky_result", "sky_status", "sky_cancel"}
    for name in codex:
        assert codex[name]["inputSchema"] == native[name]["inputSchema"]
        assert codex[name]["inputSchema"]["properties"]["target"]["enum"] == ["valid"]
        if name != "sky_delegate":
            assert codex[name] == native[name]
    guide = codex["sky_delegate"]["description"]
    assert "yield_time_ms" in guide and "same cell" in guide and "stopping on error" in guide
    assert "SUCCEEDED" in guide and "without polling" in guide
    for catalog in (codex, native):
        assert "Never auto-apply" in catalog["sky_delegate"]["description"]
    assert "functions.exec" not in native["sky_delegate"]["description"]
    assert not seen

    with subprocess.Popen([entry["command"], *entry["args"]], env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True) as p:
        def send(i, method, **params):
            p.stdin.write(json.dumps(dict(id=i, jsonrpc="2.0", method=method, params=params)) + "\n")
            p.stdin.flush()

        def read(i):
            row = p.stdout.readline()
            assert row and "fixture-one" not in row and "fixture-two" not in row
            doc = json.loads(row)
            assert doc["id"] == i, doc
            result = doc["result"]
            if "content" not in result:
                return result
            assert not result["isError"], result
            return json.loads(result["content"][0]["text"])

        def call(i, name, request_id, **kwargs):
            send(i, "tools/call", name=name, arguments=dict(target="valid", request_id=request_id, **kwargs))

        try:
            send(1, "initialize")
            assert read(1)["serverInfo"]["name"] == "sky-remote"
            rid = secrets.token_hex(8)
            task = "Make parse return an integer after stripping whitespace."
            call(2, "sky_delegate", rid, task=task)
            receipt = read(2)
            assert receipt["state"] == "SUCCEEDED", receipt
            assert "int(text.strip())" in receipt["verified_artifact"]["untrusted_content"]
            assert not receipt["final"]["result"]["applied"]
            assert seen and all(s == "Bearer fixture-one" for s in seen)
            time.sleep(.2)
            call(3, "sky_result", rid)
            assert read(3)["state"] == "SUCCEEDED"
            cancel = True
            call(4, "sky_delegate", rid + "b", task=task)
            assert waiting.wait(45)
            assert seen[-1] == "Bearer fixture-two"
            call(5, "sky_status", rid + "b")
            assert read(5)["state"] == "IN_PROGRESS"
            call(6, "sky_cancel", rid + "b")
            assert read(6)["state"] == "CANCELLING"
            terminal = read(4)
            assert terminal["state"] == "CANCELLED", terminal
            print("PASS policy pin, scoped candidate, result recovery, profile rotation, status and cancellation")
        finally:
            release.set()
            p.stdin.close()
            p.wait(timeout=30)
    server.shutdown()
