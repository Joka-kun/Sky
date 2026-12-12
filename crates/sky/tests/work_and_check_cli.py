"""Linux standalone CLI regressions, using an in-process scripted SSE provider."""
import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        script = self.server.script
        if not script:
            self.send_error(400, "Unexpected extra provider request")
            return
        name, args = script.pop(0)
        if name == "report":
            tools = {tool["function"]["name"] for tool in request["tools"]}
            name = "write" if "write" in tools else "code_write"
            args = dict(args, path=re.search(r"Result-\d+-\d+-\d+\.md", json.dumps(request))[0])
        if name == "read":
            tools = {tool["function"]["name"] for tool in request["tools"]}
            name = "read" if "read" in tools else "code_read"
        if name == "create":
            tools = {tool["function"]["name"] for tool in request["tools"]}
            name = "write" if "write" in tools else "code_write"
        call = {"index": 0, "id": f"step{len(script)}", "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)}}
        frames = [
            {"choices": [{"index": 0, "finish_reason": "tool_calls",
                          "delta": {"role": "assistant", "tool_calls": [call]}}]},
            {"choices": [], "usage": {"prompt_tokens": 40, "completion_tokens": 12}},
        ]
        if name == "text":
            frames[0]["choices"][0].update(
                finish_reason="stop", delta={"role": "assistant", "content": args["content"]})
        data = ("".join("data: " + json.dumps(frame) + "\n\n" for frame in frames) + "data: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def exercise(binary, root, provider):
    base = root / "install"
    env = {"PATH": os.environ["PATH"], "HOME": str(root), "SKY_API_KEY": "fixture-only"}

    def cli(*args, expected=0):
        proc = subprocess.run([binary, *args], env=env, cwd=root, text=True, capture_output=True, timeout=30)
        assert proc.returncode == expected, (proc.returncode, proc.stderr, proc.stdout)
        return json.loads(proc.stdout if proc.stdout else proc.stderr)

    cli("install", "--prefix", base)
    binary = base / "bin/sky-rs"
    cli("setup", "--base", base, "--model", "fixture", "--engine", "host", "--python", sys.executable,
        "--base-url", f"http://127.0.0.1:{provider.server_port}/v1")
    project = root / "project"
    project.mkdir()
    (project / "answer.md").write_text("OK\n")
    (project / "TASK.md").write_text("Verify the answer.")
    run = ["run", "--base", base, "--project", project, "--engine", "host"]
    verify = ("code_verify", {"complete": True})
    ws = root / "completion"
    (ws / "Inputs").mkdir(parents=True)
    (ws / "TASK.md").write_text("Produce a short Markdown report.")
    work = ["work", "--base", base, "--workspace", ws, "--engine", "host"]
    progress = ("text", {"content": "I will finish the report."})
    report = "# Completed\n"
    provider.script = [progress, ("report", {"content": report}), verify]
    recovered = cli(*work)
    assert recovered["ok"] and Path(recovered["report"]).read_text() == report and not provider.script
    provider.script = [progress, progress]
    exhausted = cli(*work, expected=1)
    assert exhausted["error_code"] == "INCOMPLETE_SUBMISSION" and not provider.script
    (ws / "Inputs" / "sample.txt").write_text("Example input.")
    pending = [("report", {"content": report}), verify]
    provider.script = [progress, ("read", {"path": "TASK.md"}),
                       ("read", {"path": "Inputs/sample.txt"}), *pending]
    exhausted = cli(*work, expected=1)
    assert exhausted["error_code"] == "INCOMPLETE_SUBMISSION" and provider.script == pending
    assert exhausted["worker_telemetry"]["measured_requests"] == 3
    provider.script = [progress, verify]
    plain = cli(*run, "--task", "Check answer.md", "--write", "answer.md",
                "--check", "sky-file-check markdown answer.md", expected=1)
    assert plain["error_code"] == "INCOMPLETE_SUBMISSION" and provider.script == [verify]
    print("work recovered once, bounded repeated stops, preserved plain run behavior", flush=True)

    original = (project / "answer.md").read_bytes()
    digest = hashlib.sha256(original).hexdigest()
    provider.script = [
        ("read", {"path": "answer.md"}),
        ("edit", {"action": "batch_replace", "path": "answer.md",
                   "edits": [{"old": "MISSING", "new": "X"}], "complete": True}),
        ("read", {"path": "answer.md"}),
        progress,
    ]
    rejected = cli(*run, "--task", "Update answer.md", "--write", "answer.md", "--apply",
                   "--check", f"sky-file-check sha256 answer.md {digest}", expected=1)
    worker = json.loads((Path(rejected["artifacts"]) / "stdout.json").read_text())
    results = worker["turns"][1]["tool_results"]
    assert len(results) == 2, results
    edit, verification = results
    assert not edit["ok"] and edit["code"] == "PATCH_NOT_UNIQUE", edit
    assert verification["ok"] and verification["checks"][0]["passed"], verification
    assert rejected["error_code"] == "INCOMPLETE_SUBMISSION"
    assert "a tool failed in the last submission turn" in rejected["error"]
    assert not rejected["submitted"] and not rejected["applied"]
    assert (project / "answer.md").read_bytes() == original
    assert not provider.script
    print("failed edit with passing fused verification remains unapplied", flush=True)

    for size in (12000, 12001):
        provider.script = [verify]
        check = f'''python3 -I -B -c "print('x'*{size - 1})"'''
        result = cli(*run, "--task-file", "TASK.md", "--write", "answer.md", "--check", check)
        worker = json.loads((Path(result["artifacts"]) / "stdout.json").read_text())
        receipt = worker["turns"][0]["tool_results"][0]["checks"][0]
        cmd = receipt["command"]
        assert result["ok"] and receipt["passed"] and cmd["exit_code"] == 0
        assert not cmd["output_truncated"] and not cmd["timed_out"] and not provider.script
        assert cmd["stdout"] == ("x" * (size - 1) + "\n")[:12000]
        print(f"check captured={size} displayed={len(cmd['stdout'])} exit=0 passed=true", flush=True)

    provider.script = [verify]
    oversized = """python3 -I -B -c "import sys; sys.stdout.buffer.write(b'x'*16777217)" """
    result = cli(*run, "--task-file", "TASK.md", "--write", "answer.md",
                 "--check", oversized.strip(), expected=1)
    assert not result["ok"] and result["error_code"] == "CHECK_BACKEND_FAILED" and not provider.script
    print("16 MiB + 1 byte exceeds the actual capture limit", flush=True)

    for copies in (1, 2):
        provider.script = [("create", {"path": "new.md", "content": "# New\n"}), verify]
        result = cli(*run, "--task", "Write new.md", *(["--create", "new.md"] * copies),
                     "--check", "sky-file-check markdown new.md")
        assert result["ok"] and (Path(result["candidate"]) / "new.md").read_text() == "# New\n"
        assert not (project / "new.md").exists() and not provider.script
        print(f"--create occurrences={copies} one verified candidate", flush=True)
    # The final write and its automatic verification fit on the wire, but
    # their replay into model history would exceed the 16 kB context budget.
    payload = "Measured content.\n" * 1000
    digest = hashlib.sha256(payload.encode()).hexdigest()
    provider.script = [("create", {"path": "large.txt", "content": payload, "complete": True})]
    result = cli(*run, "--task", "Create large.txt with the supplied content.", "--create", "large.txt",
                 "--max-context-bytes", "16000", "--check", f"sky-file-check sha256 large.txt {digest}")
    assert result["ok"] and not provider.script and not (project / "large.txt").exists()
    assert (Path(result["candidate"]) / "large.txt").read_text() == payload
    worker = json.loads((Path(result["artifacts"]) / "stdout.json").read_text())
    assert len(worker["turns"]) == 1
    final = worker["turns"][0]
    assert [call["name"] for call in final["tool_calls"]] == ["code_write", "code_verify"]
    proof = final["tool_results"][-1]
    assert proof["checks"][0]["passed"] and proof["checks"][0]["revision"] == proof["revision"]
    print("verified oversized final write, one model request, matching candidate", flush=True)

    (project / "new.md").write_text("already here\n")
    conflict = cli(*run, "--task", "Write new.md", "--create", "new.md", "--create", "new.md",
                   "--check", "sky-file-check markdown new.md", expected=2)
    assert "Create paths must be absent: new.md" in conflict["error"]

    with subprocess.Popen([binary, *run, "--task-stdin", "--task-file", "TASK.md", "--write", "answer.md",
                           "--check", "sky-file-check markdown answer.md"],
                          env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        try:
            assert proc.wait(timeout=3) == 2  # stdin stays open for this entire wait
        finally:
            proc.kill()
        assert "Conflicting task input" in json.load(proc.stderr)["error"]
    print("task argument conflict returned exit=2 with stdin still open", flush=True)

    ws = root / "reports"
    work = ["work", "--base", base, "--workspace", ws, "--engine", "host"]
    cli(*work, "--prepare")
    (ws / "TASK.md").write_text("Read the requested route and produce a Markdown report.")
    previous = set()
    for route in ["Inputs/app/en/page.tsx", "Inputs/app/[lang]/page.tsx"]:
        route_file = ws / route
        route_file.parent.mkdir(parents=True)
        route_file.write_text("export default function Page() { return 'Hello' }\n")
        content = f"# Route\n\n{route}\n"
        provider.script = [("read", {"path": route}), ("report", {"content": content}), verify]
        result = cli(*work)
        assert result["ok"] and result["applied"] and not provider.script
        worker = json.loads((Path(result["artifacts"]) / "stdout.json").read_text())
        read = worker["turns"][0]["tool_results"][0]
        assert read["ok"] and "export default function Page" in json.dumps(read), read
        report = Path(result["report"])
        assert report.parent == ws and report.read_text() == content
        assert set(ws.glob("Result-*.md")) == previous | {report} and report not in previous
        assert json.loads((Path(result["artifacts"]) / "RESULT.json").read_text())["report"] == str(report)
        previous.add(report)
        print(f"read={route} applied report={report.name}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider:
        provider.script = []
        thread = threading.Thread(target=provider.serve_forever, daemon=True)
        thread.start()
        try:
            exercise(binary, Path(tmp).resolve(), provider)
        finally:
            provider.shutdown()
            thread.join()
