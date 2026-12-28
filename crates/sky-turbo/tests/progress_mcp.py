"""Verify retained usage after losing an MCP process during its second HTTP call."""
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def test(exe):
    blocked, release = threading.Event(), threading.Event()

    class Gateway(BaseHTTPRequestHandler):
        calls = 0

        def log_message(self, *args):
            pass

        def do_POST(self):
            self.rfile.read(int(self.headers["content-length"]))
            Gateway.calls += 1
            if Gateway.calls > 1:
                blocked.set()
                release.wait(20)
                return
            action = {"name": "code_read", "arguments": json.dumps({"path": "sample"})}
            reply = {
                "choices": [{"message": {"role": "assistant", "tool_calls": [
                    {"id": "inspect", "type": "function", "function": action}]}}],
                "usage": {"prompt_tokens": 72, "completion_tokens": 16,
                          "prompt_tokens_details": {"cached_tokens": 34},
                          "completion_tokens_details": {"reasoning_tokens": 8}},
            }
            data = json.dumps(reply).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory() as td, ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as srv:
        root = Path(td)
        project = root / "project"
        project.mkdir()
        (project / "sample").write_text("before")
        env = dict(PATH=os.environ["PATH"], HOME=td, TMPDIR=td, SKY_TELEMETRY="off",
                   SKY_PROVIDER="openai", SKY_MODEL="fixture", SKY_API_KEY="loopback-only",
                   SKY_BASE_URL=f"http://127.0.0.1:{srv.server_port}/v1")
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        def start():
            proc = subprocess.Popen([exe, "serve", "--base", root / "base"], cwd=td,
                                    env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                    text=True)
            replies = queue.Queue()

            def read():
                for line in proc.stdout:
                    replies.put(json.loads(line))

            threading.Thread(target=read, daemon=True).start()

            def rpc(tag, name, **details):
                args = dict(project=str(project), request_id="progress", **details)
                params = dict(name=name, arguments=args)
                request = dict(jsonrpc="2.0", method="tools/call", id=tag, params=params)
                print(json.dumps(request), file=proc.stdin, flush=True)
                if name == "sky_delegate":
                    return None
                r = replies.get(timeout=8)
                assert r["id"] == tag
                return json.loads(r["result"]["content"][0]["text"])

            return proc, rpc

        try:
            p, rpc = start()
            try:
                rpc(1, "sky_delegate", task="Update sample", write=["sample"], checks=["test -s sample"])
                assert blocked.wait(12)
                live = rpc(2, "sky_status")
            finally:
                p.kill()
                p.wait(timeout=5)
                p.stdin.close()
                release.set()
            p, rpc = start()
            try:
                retained = rpc(3, "sky_result")
                assert retained["state"] == "RUNNING" and not retained.get("apply_token")
                assert rpc(4, "sky_cancel")["cancelled"]
                cancelled = rpc(5, "sky_result")
                assert cancelled["state"] == "CANCELLED"
                assert cancelled["usage"] == retained["usage"]
                assert Gateway.calls == 2 and (project / "sample").read_text() == "before"
                print(json.dumps({"live": live, "usage": retained["usage"]}), flush=True)
                assert live["turns"] == 1 and live["input_tokens"] == 72 and live["output_tokens"] == 16
                u = retained["usage"]
                assert u["attempts"] == 2 and u["turns"] == 1 and u["incomplete_usage"] == 1
                assert u["cached_input_tokens"] == 34 and u["reasoning_tokens"] == 8
                assert u["missing_reasoning"] == 1 and u["tool_calls"] == 1
            finally:
                p.stdin.close()
                p.wait(timeout=5)
        finally:
            srv.shutdown()


if __name__ == "__main__":
    test(Path(sys.argv[1]).resolve(strict=True))
