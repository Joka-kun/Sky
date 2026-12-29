"""Verify worker file edits, search diagnostics and handoffs through an installed Linux CLI."""
import argparse
import hashlib
from http.server import HTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

from launcher_apply_cli import Model


class ScriptedModel(Model):
    def next_call(self, request, tools, turn):
        if turn >= len(self.server.steps):
            self.send_error(400, "Unexpected model turn")
            return None
        name, args = self.server.steps[turn]
        if name == "code_tools" and "code_search" in tools:
            return "code_search", {"path": "keep.txt", "query": "marker"}
        if callable(args):
            args = args(request)
        return name, args


def copied_source(request):
    reply = next(m["content"] for m in reversed(request["messages"]) if m["role"] == "tool")
    _, _, numbered = reply.partition("\n")
    return "".join(line.split(": ", 1)[1] for line in numbered.splitlines(keepends=True))


def exact_edit(request):
    first_two = "".join(copied_source(request).splitlines(keepends=True)[:2])
    old = first_two.removesuffix("\r\n") if first_two.endswith("\r\n") else first_two.removesuffix("\n")
    return {"action": "replace", "path": "sample.txt", "old": old, "new": "joined"}


def exercise(binary, directory, model):
    prefix = directory / "install"
    project = directory / "project"
    project.mkdir()
    sample = project / "sample.txt"
    (project / "keep.txt").write_bytes(b"marker\n")
    env = {"SKY_TELEMETRY": "off", "HOME": str(directory), "PATH": os.defpath, "SKY_API_KEY": "synthetic-loopback-token"}

    def cli(*args):
        return subprocess.run([binary, *args], env=env, text=True, capture_output=True, timeout=60)

    install = cli("install", "--prefix", prefix)
    assert install.returncode == 0, install.stderr
    binary = prefix / "bin" / "sky-rs"
    setup = cli("setup", "--base", prefix, "--engine", "host", "--model", "fixture",
                "--base-url", f"http://127.0.0.1:{model.server_port}/v1")
    assert setup.returncode == 0, setup.stderr

    def run(name, source, steps, expected=None, extra=(), check=None):
        sample.write_bytes(source)
        model.steps, model.turn = steps, 0
        if check is None:
            check = "sky-file-check sha256 sample.txt " + hashlib.sha256(expected or source).hexdigest()
        result = cli("run", "--base", prefix, "--engine", "host", "--project", project,
                     "--task", "Update the selected files.", "--write", "sample.txt",
                     "--apply", *extra, "--check", check)
        receipt = json.loads(result.stdout)
        artifacts = Path(receipt["artifacts"])
        assert receipt == json.loads((artifacts / "RESULT.json").read_text())
        if expected is not None:
            assert result.returncode == 0 and receipt["applied"] and sample.read_bytes() == expected, receipt
        worker = json.loads((artifacts / "stdout.json").read_text())
        replies = [reply for turn in worker["turns"] for reply in turn["tool_results"]]
        print(name, result.returncode, receipt.get("status", ""), flush=True)
        return receipt, replies

    read = ("read", {"path": "sample.txt"})
    verify = ("code_verify", {"complete": True})
    # A wrapper is syntactically valid JSON, but cannot satisfy the requested object.
    wrapped = ("write", {"path": "sample.txt", "content": '[{"count":2}]'})
    repaired = ("write", {"path": "sample.txt", "content": '{"count":2}'})
    out, replies = run("json shape repair", b"{}", [read, wrapped, verify, read, repaired, verify],
                       b'{"count":2}', check="sky-file-check json sample.txt count:integer")
    assert "Expected one JSON object" in json.dumps(replies), replies
    assert out["changed_file_count"] == 1
    for ending in ("\n", "\r\n"):
        for final in ("", ending):
            source = ending.join(["one", "two", "three"]) + final
            for tool in ("edit", "write"):
                if tool == "edit":
                    arguments = exact_edit
                    expected = "joined" + ending + "three" + final
                else:
                    def arguments(request):
                        return {"path": "sample.txt", "content": copied_source(request).replace("one", "NEW")}
                    expected = source.replace("one", "NEW")
                label = f"{tool} {ending!r} final={bool(final)}"
                out, _ = run(label, source.encode(), [read, (tool, arguments), verify],
                             expected.encode(), extra=("--create", "optional.txt"))
                assert out["changed_file_count"] == 1 and not (project / "optional.txt").exists()
    delete = ("edit", {"action": "delete", "path": "sample.txt", "new": ""})
    absent = 'python3 -I -B -c "from pathlib import Path; assert not Path(\'sample.txt\').exists() and Path(\'keep.txt\').exists()"'
    out, _ = run("delete", b"old\n", [read, delete, verify], check=absent)
    assert out["applied"] and out["changed_file_count"] == 1 and not sample.exists(), out

    request_search = ("code_tools", {"names": ["code_search"]})
    searches = [("code_search", {"path": scope, "query": "marker"}) for scope in ("sample.txt", ".")]
    text = "Please provide pricing.txt."
    for encoding in ("utf-8", "latin-1"):
        data = "marker\ncafé\n".encode(encoding)
        terminal = ("code_task", {"action": "request_context", "text": text})
        out, replies = run(encoding, data, [request_search, *searches, read, terminal])
        exact, directory_result, read_result = replies[1:4]
        assert "keep.txt:1:marker" in directory_result["text"]
        if encoding == "utf-8":
            assert "sample.txt:1:marker" in exact["text"] and read_result["ok"]
        else:
            assert exact["code"] == read_result["code"] == "INVALID_UTF8"
            assert directory_result["skipped_non_utf8"] == 1
        assert out["status"] == "NEEDS_CONTEXT" and out["handoff_text"] == text
        assert not out["submitted"] and out["candidate"] is None
    blocked, _ = run("blocked", b"old\n", [("code_task", {"action": "blocked", "text": text})])
    assert blocked["status"] == "BLOCKED" and blocked["handoff_text"] == text
    assert not blocked["applied"] and not blocked["submitted"] and blocked["candidate"] is None


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    with tempfile.TemporaryDirectory() as temporary, HTTPServer(("127.0.0.1", 0), ScriptedModel) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            exercise(binary, Path(temporary).resolve(), server)
        finally:
            server.shutdown()
            thread.join()
