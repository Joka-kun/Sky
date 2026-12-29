"""Pending cancellation must win before the first provider call, including batch jobs."""
import json
import os
import queue
import subprocess
import sys
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path

from cancel_mcp import Stub, entered, release


class Meter(Stub):
    requests = 0

    def do_POST(self):
        Meter.requests += 1
        super().do_POST()


def test(exe):
    with tempfile.TemporaryDirectory() as td, ThreadingHTTPServer(("127.0.0.1", 0), Meter) as srv:
        root = Path(td)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        project = root / "project"
        project.mkdir()
        (project / "sample").write_text("before")
        env = dict(PATH=os.environ["PATH"], HOME=td, TMPDIR=td, SKY_TELEMETRY="off",
                   SKY_PROVIDER="openai", SKY_MODEL="fixture", SKY_API_KEY="loopback-only",
                   SKY_BASE_URL=f"http://127.0.0.1:{srv.server_port}/v1")
        events = queue.Queue()
        cmd = [exe, "serve", "--base", root / "state"]
        with subprocess.Popen(cmd, cwd=td, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              text=True) as proc:
            def reader():
                for line in proc.stdout:
                    events.put(json.loads(line))

            threading.Thread(target=reader, daemon=True).start()

            def key(name):
                return {"project": str(project), "request_id": name}

            def edit(name):
                return dict(key(name), task="Update sample", write=["sample"],
                            checks=["test -s sample"], enable_cache=False)

            def call(i, name, args):
                print(json.dumps(dict(jsonrpc="2.0", method="tools/call", id=i,
                                      params=dict(name=name, arguments=args))), file=proc.stdin, flush=True)

            def reply(i):
                row = events.get(timeout=5)
                assert row["id"] == i, row
                return json.loads(row["result"]["content"][0]["text"])

            try:
                call(1, "sky_delegate", edit("active"))
                assert entered.wait(5)
                call(2, "sky_run", dict(edit("pending"), auto_apply=True))
                call(3, "sky_delegate_batch", {"tasks": [edit("batched")]})
                call(4, "sky_status", key("pending"))
                status = reply(4)
                call(5, "sky_cancel", key("pending"))
                cancel = reply(5)
                call(6, "sky_cancel", key("batched"))
                batch = reply(6)
                call(7, "sky_cancel", key("unknown"))
                assert not reply(7)["cancelled"]
                call(8, "sky_cancel", key("pending"))
                assert not reply(8)["cancelled"]
                call(9, "sky_result", key("pending"))
                saved = reply(9)
                release.set()
                assert reply(1)["state"] == "SUCCEEDED"
                second = reply(2)
                third = reply(3)
                print("status", status.get("state", status.get("error")),
                      "cancel", cancel["cancelled"], batch["cancelled"],
                      "requests", Meter.requests, "after", (project / "sample").read_text())
                assert status["state"] == "QUEUED"
                assert cancel["cancelled"] and batch["cancelled"]
                for r in [saved, second, third[0]]:
                    assert r["state"] == "CANCELLED" and not r.get("apply_token")
                assert not saved["usage"]["attempts"]
                assert not list((root / "state").rglob("pending"))
                assert Meter.requests == 1 and (project / "sample").read_text() == "before"
            finally:
                release.set()
                proc.stdin.close()
                srv.shutdown()
        request = dict(jsonrpc="2.0", method="tools/call", id=10,
                       params=dict(name="sky_result", arguments=key("batched")))
        out = subprocess.check_output(cmd, cwd=td, env=env, text=True,
                                      input=json.dumps(request) + "\n", timeout=5)
        assert json.loads(json.loads(out)["result"]["content"][0]["text"])["state"] == "CANCELLED"


if __name__ == "__main__":
    test(Path(sys.argv[1]).resolve(strict=True))
