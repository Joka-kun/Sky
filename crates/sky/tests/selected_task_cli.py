"""Check which task an installed Sky sends, publishes and records using a local HTTP peer."""
import argparse
import hashlib
from http.server import HTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading

from launcher_apply_cli import Model


class TaskPeer(Model):
    def next_call(self, request, tools, turn):
        messages = request["messages"]
        self.server.requests.append(messages)
        if self.server.mode == "unavailable":
            self.send_response(503)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return None
        if self.server.mode == "verify":
            return "code_verify", {"complete": True}
        if turn == 0:
            report = re.search(r"Result-\d+-\d+-\d+\.md", json.dumps(messages))[0]
            text = "\ufeff\n"
            if self.server.mode == "work":
                # This provider never calls read. Its only source is the first request.
                task = next(m["content"] for m in reversed(messages) if m["role"] == "user")
                marker = re.search(r"REFERENCE-\d+", task)[0]
                text = f"\ufeff# {marker}\n"
            return "write" if "write" in tools else "code_write", {"path": report, "content": text}
        if turn == 1:
            return "code_verify", {"complete": True}
        return "code_task", {"action": "blocked", "text": "The fixture cannot repair the report."}


def exercise(binary, root, peer):
    base = root / "install"
    project = root / "project"
    project.mkdir()
    engine = "native" if sys.platform == "darwin" else "host"
    env = {key: os.environ[key] for key in ("PATH", "SystemRoot", "TEMP", "TMP", "WINDIR") if key in os.environ}
    env["SKY_TELEMETRY"] = "off"
    env.update(HOME=str(root), USERPROFILE=str(root), SKY_API_KEY="fixture-only")

    def cli(*args, expected=0, stdin=None):
        proc = subprocess.run([binary, *args], env=env, cwd=root, input=stdin,
                              capture_output=True, timeout=60)
        assert proc.returncode == expected, (proc.returncode, proc.stderr, proc.stdout)
        return json.loads(proc.stdout or proc.stderr)

    cli("install", "--prefix", base)
    binary = base / "bin" / ("sky-rs.exe" if os.name == "nt" else "sky-rs")
    cli("setup", "--base", base, "--engine", engine, "--model", "fixture",
        "--base-url", f"http://127.0.0.1:{peer.server_port}/v1")
    run = ["run", "--base", base, "--engine", engine, "--project", project,
           "--write", "answer.md", "--check", "sky-file-check markdown answer.md"]
    (project / "answer.md").write_bytes(b"OK")
    (project / "TASK.md").write_text("ARCHIVED-EXCLUDE-ME", encoding="utf-8")
    tail = ' конец "цитаты"\r\n'
    padding = "a" * (16_000 - len(("\ufeff" + tail).encode()))
    spec = padding + tail
    (project / "instructions.md").write_bytes(("\ufeff" + spec).encode())
    inline = "Ответ для выбранного задания."

    def reset(mode):
        peer.mode, peer.turn, peer.requests = mode, 0, []

    def check_status(result, expected):
        artifacts = Path(result["artifacts"])
        assert result == json.loads((artifacts / "RESULT.json").read_bytes())
        events = [json.loads(line) for line in (artifacts / "events.jsonl").read_bytes().splitlines()]
        done = [event for event in events if event["event"] == "run_done"]
        assert len(done) == 1 and done[0]["status"] == result["status"] == expected, result

    for mode_name, flags, task, source, stdin in [
        ("inline", ["--task", inline], inline, "user", None),
        ("stdin", ["--task-stdin"], inline, "user", inline.encode()),
        ("file", ["--task-file", "instructions.md"], spec, "instructions.md", None),
    ]:
        for mode, code, status in [("verify", 0, "DONE"), ("unavailable", 1, "FAILED")]:
            reset(mode)
            result = cli(*run, *flags, expected=code, stdin=stdin)
            check_status(result, status)
            first = peer.requests[0]
            # Standalone prefill appends a read after the task. The selected
            # text must still follow the contract verbatim, exactly once.
            assert [m["role"] for m in first[:3]] == ["system", "user", "user"]
            assert first[2] == {"role": "user", "content": task}
            if source == "user":
                assistant, reply = first[3:]
                assert assistant["role"] == "assistant" and assistant["content"] is None
                call, = assistant["tool_calls"]
                assert call["id"] == reply["tool_call_id"] == "sky_controller_prefill_0"
                assert call["function"]["name"] == "read"
                assert json.loads(call["function"]["arguments"]) == {"path": "answer.md"}
                assert reply["role"] == "tool"
                header, text = reply["content"].split("\n", 1)
                assert json.loads(header) == {"ok": True, "path": "answer.md", "truncated": False}
                assert text == "1: OK"
            else:
                # The required task file exceeds the automatic read budget.
                assert len(first) == 3
            contract = json.loads(first[1]["content"].removeprefix("Task contract data:\n"))
            assert "TASK.md" in contract["inputs"] and contract["requirements"][0]["source"] == source
            assert "TASK.md" not in first[0]["content"] and "ARCHIVED-EXCLUDE-ME" not in json.dumps(first)
            if source != "user":
                assert result["task_input_sha256"] == hashlib.sha256((project / source).read_bytes()).hexdigest()
            print(mode_name, status, flush=True)

    ws = root / "office"
    work = ["work", "--base", base, "--workspace", ws, "--engine", engine]
    cli(*work, "--prepare")
    task_file = ws / "TASK.md"
    reset("work")
    task_file.write_bytes(b"\xef\xbb\xbf\r\n\t ")
    assert "UTF-8 task text" in cli(*work, expected=2)["error"] and not peer.requests
    task_file.write_bytes("\ufeffInclude REFERENCE-7043.\n".encode())
    result = cli(*work)
    check_status(result, "DONE")
    assert len(peer.requests) == 2 and Path(result["report"]).read_bytes() == "\ufeff# REFERENCE-7043\n".encode()
    existing = set(ws.glob("Result-*.md"))
    reset("blank")
    result = cli(*work, expected=1)
    assert not result["ok"] and not result["submitted"] and not result.get("report"), result
    assert result.get("last_failed_check"), result
    assert set(ws.glob("Result-*.md")) == existing
    print("work received the specification, preserved valid BOM text and rejected blank BOM input/output", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), TaskPeer) as peer:
        thread = threading.Thread(target=peer.serve_forever, daemon=True)
        thread.start()
        try:
            exercise(binary, Path(tmp).resolve(), peer)
        finally:
            peer.shutdown()
            thread.join()
