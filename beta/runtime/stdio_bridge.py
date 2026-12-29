"""Versioned, bounded stdio RPC; credentials never cross the SSH boundary.

Only an ephemeral IPv4 loopback HTTP listener exists on the remote machine.
stdout is reserved for RPC frames even when the agent prints to stdout.
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import queue
import secrets
import select
import sys
import threading
import time

VERSION = 1
MAX_BODY = 256000
MAX_CHUNK = 8192
MAX_LINE = 8 * 1024 * 1024
MAX_REQUESTS = 32
SAFE_HEADERS = {"content-type", "x-request-id", "x-omniroute-request-id"}
FIXED_BASE = 'C:\\SkyStudy\\v359\\runtime'
THREADED_STDIO = os.name == "nt"


class ProtocolError(RuntimeError):
    pass


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def write_new(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    raw = value if isinstance(value, bytes) else (json.dumps(value, ensure_ascii=False) + "\n").encode()
    with path.open("xb") as out:
        os.chmod(path, 0o600)
        out.write(raw)
        out.flush()
        os.fsync(out.fileno())


def frame(stream, value: dict, *, deadline=None) -> None:
    raw = json.dumps({"v": VERSION, **value}, separators=(",", ":")).encode() + b"\n"
    if len(raw) > MAX_LINE:
        raise ProtocolError("RPC frame too large")
    if THREADED_STDIO:
        if getattr(stream, "_sky_rpc_failed", False):
            raise ProtocolError("RPC stream previously failed")
        outcome = queue.Queue(maxsize=1)
        def write():
            try:
                try:
                    descriptor = stream.fileno()
                except (AttributeError, OSError):
                    stream.write(raw)
                    stream.flush()
                else:
                    sent = 0
                    while sent < len(raw):
                        sent += os.write(descriptor, raw[sent:])
                outcome.put(None)
            except BaseException as exc:
                outcome.put(exc)
        threading.Thread(target=write, daemon=True).start()
        try:
            error = outcome.get(timeout=max(.001, (deadline or time.monotonic() + 10) - time.monotonic()))
        except queue.Empty as exc:
            stream._sky_rpc_failed = True
            raise TimeoutError("Windows stdio write deadline") from exc
        if error:
            stream._sky_rpc_failed = True
            raise error
        return
    if deadline is None:
        stream.write(raw)
        stream.flush()
        return
    descriptor = stream.fileno()
    was_blocking = os.get_blocking(descriptor)
    stream.flush()
    os.set_blocking(descriptor, False)
    try:
        sent = 0
        while sent < len(raw):
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("RPC write deadline")
            if not select.select([], [descriptor], [], min(1, remaining))[1]:
                continue
            try:
                sent += os.write(descriptor, raw[sent:])
            except BlockingIOError:
                continue
    finally:
        os.set_blocking(descriptor, was_blocking)


class DeadlinePipe:
    """One-reader stdio buffer, preserving over-read frames without blocking past a root."""
    def __init__(self, stream, deadline):
        self.stream, self.deadline, self.pending = stream, deadline, b""
        try:
            self.descriptor = stream.fileno()
        except (AttributeError, OSError):
            self.descriptor = None
        self.frames = None
        if THREADED_STDIO:
            self.frames = queue.Queue(maxsize=4)
            def read():
                try:
                    buffered = b""
                    while True:
                        if self.descriptor is None:
                            value = stream.readline(MAX_LINE + 1)
                        else:
                            while b"\n" not in buffered and len(buffered) < MAX_LINE + 1:
                                part = os.read(self.descriptor, min(65536, MAX_LINE + 1 - len(buffered)))
                                if not part:
                                    break
                                buffered += part
                            end = buffered.find(b"\n")
                            count = end + 1 if end >= 0 else len(buffered)
                            value, buffered = buffered[:count], buffered[count:]
                        self.frames.put((True, value))
                        if not value:
                            break
                except BaseException as exc:
                    self.frames.put((False, exc))
            threading.Thread(target=read, daemon=True).start()

    def readline(self, limit):
        if self.frames is not None:
            try:
                ok, value = self.frames.get(timeout=max(.001, self.deadline - time.monotonic()))
            except queue.Empty as exc:
                raise TimeoutError("Windows stdio read deadline") from exc
            if not ok:
                raise value
            return value
        if self.descriptor is None:
            return self.stream.readline(limit)  # In-memory offline protocol fixtures.
        while True:
            end = self.pending.find(b"\n")
            if end >= 0 or len(self.pending) >= limit:
                count = min(limit, end + 1 if end >= 0 else len(self.pending))
                value, self.pending = self.pending[:count], self.pending[count:]
                return value
            remaining = self.deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("RPC read deadline")
            if not select.select([self.descriptor], [], [], min(1, remaining))[0]:
                continue
            data = os.read(self.descriptor, min(65536, limit - len(self.pending)))
            if not data:
                value, self.pending = self.pending, b""
                return value
            self.pending += data


def read_frame(stream) -> dict:
    raw = stream.readline(MAX_LINE + 1)
    if not raw or len(raw) > MAX_LINE or not raw.endswith(b"\n"):
        raise ProtocolError("RPC EOF or line limit")
    try:
        doc = json.loads(raw)
    except ValueError as exc:
        raise ProtocolError("Invalid RPC JSON") from exc
    if not isinstance(doc, dict) or doc.get("v") != VERSION or not isinstance(doc.get("type"), str):
        raise ProtocolError("Invalid RPC envelope")
    return doc


def decode(data, limit: int) -> bytes:
    if not isinstance(data, str) or len(data) > ((limit + 2) // 3) * 4:
        raise ProtocolError("RPC base64 limit")
    try:
        value = base64.b64decode(data, validate=True)
    except (ValueError, TypeError) as exc:
        raise ProtocolError("Invalid RPC base64") from exc
    if len(value) > limit:
        raise ProtocolError("Decoded RPC limit")
    return value


def load_job(path: Path, *, allowed_root: Path | None = None) -> tuple[dict, str]:
    root = (allowed_root or Path(FIXED_BASE)).resolve(strict=True)
    path = Path(path)
    if path.is_symlink() or not path.is_absolute() or path.resolve(strict=True) != path:
        raise ProtocolError("Job path must be canonical")
    if not path.is_relative_to(root / "jobs") or path.suffix != ".json":
        raise ProtocolError("Job must be inside registered jobs directory")
    raw = path.read_bytes()
    if len(raw) > MAX_BODY:
        raise ProtocolError("Job byte limit")
    doc = json.loads(raw)
    if (not isinstance(doc, dict) or doc.get("schema") != 1
            or doc.get("experiment") != "sky-diverse-v359"
            or doc.get("base") != str(root)):
        raise ProtocolError("Invalid remote job")
    return doc, sha(raw)


class Bridge:
    def __init__(self, job: dict, incoming, outgoing, ledger: Path):
        self.job, self.incoming, self.outgoing = job, incoming, outgoing
        self.ledger = ledger
        self.ledger.mkdir(parents=True, exist_ok=False, mode=0o700)
        self.token = secrets.token_urlsafe(32)
        self.lock = threading.Lock()
        self.output_lock = threading.Lock()
        self.failed = False
        self.calls = 0
        self.deadline = time.monotonic() + 600
        self.incoming = DeadlinePipe(incoming, self.deadline)
        self.server = self.thread = None

    def emit(self, value):
        with self.output_lock:
            if hasattr(self.outgoing, "fileno"):
                try:
                    self.outgoing.fileno()
                except OSError:
                    frame(self.outgoing, value)
                else:
                    frame(self.outgoing, value, deadline=self.deadline)
            else:
                frame(self.outgoing, value)

    def start(self):
        owner = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_):
                pass

            def do_POST(self):
                owner.handle(self)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.endpoint = f"http://127.0.0.1:{self.server.server_port}/v1/chat/completions"
        return self

    def reject(self, handler, code):
        handler.send_response(code)
        handler.send_header("Content-Length", "0")
        handler.send_header("Connection", "close")
        handler.end_headers()
        handler.close_connection = True

    def handle(self, handler):
        if not hmac.compare_digest(handler.headers.get("Authorization", ""), "Bearer " + self.token):
            return self.reject(handler, 401)
        if (handler.path != "/v1/chat/completions" or handler.headers.get("Transfer-Encoding")
                or handler.headers.get("Content-Encoding")):
            return self.reject(handler, 400)
        try:
            length = int(handler.headers.get("Content-Length", "-1"))
        except ValueError:
            return self.reject(handler, 400)
        if not 0 < length <= MAX_BODY:
            return self.reject(handler, 413)
        if not self.lock.acquire(blocking=False):
            return self.reject(handler, 409)
        n = None
        try:
            if self.failed or self.calls >= MAX_REQUESTS or time.monotonic() >= self.deadline:
                return self.reject(handler, 409)
            handler.connection.settimeout(max(1, self.deadline - time.monotonic()))
            body = handler.rfile.read(length)
            if len(body) != length:
                raise ProtocolError("Short HTTP request")
            doc = json.loads(body)
            if (not isinstance(doc, dict) or doc.get("model") != self.job["model"]
                    or doc.get("stream") is not True):
                raise ProtocolError("Unregistered remote model or nonstream request")
            self.calls += 1
            n = self.calls
            stem = self.ledger / f"{n:04d}"
            write_new(stem.with_suffix(".request.json"), body)
            write_new(stem.with_suffix(".intent.json"), {"n": n, "request_sha256": sha(body),
                      "request_bytes": len(body), "retry": False, "credential_scope": "none_in_rpc"})
            self.emit({"type": "request", "n": n, "body_b64": base64.b64encode(body).decode(),
                       "sha256": sha(body)})
            response = read_frame(self.incoming)
            if set(response) != {"v", "type", "n", "status", "headers"} or response["type"] != "headers" or response["n"] != n:
                raise ProtocolError("Expected matching headers")
            status, headers = response["status"], response["headers"]
            if (type(status) is not int or not 200 <= status <= 599 or not isinstance(headers, dict)
                    or any(k not in SAFE_HEADERS or not isinstance(v, str) or len(v) > 1024 or "\n" in v or "\r" in v for k, v in headers.items())):
                raise ProtocolError("Invalid RPC response headers")
            handler.send_response(status)
            for key, value in headers.items():
                handler.send_header(key, value)
            handler.send_header("Connection", "close")
            handler.end_headers()
            count, total, digest = 0, 0, hashlib.sha256()
            with stem.with_suffix(".sse").open("xb") as raw:
                os.chmod(stem.with_suffix(".sse"), 0o600)
                while True:
                    part = read_frame(self.incoming)
                    if part.get("n") != n:
                        raise ProtocolError("Mismatched stream request number")
                    if part["type"] == "end":
                        if (set(part) != {"v", "type", "n", "bytes", "sha256"}
                                or part["bytes"] != total or part["sha256"] != digest.hexdigest()):
                            raise ProtocolError("RPC response integrity mismatch")
                        break
                    if set(part) != {"v", "type", "n", "seq", "data_b64"} or part["type"] != "chunk" or part["seq"] != count:
                        raise ProtocolError("Invalid RPC chunk order")
                    block = decode(part["data_b64"], MAX_CHUNK)
                    total += len(block)
                    if total > 16 * 1024 * 1024:
                        raise ProtocolError("RPC response size limit")
                    digest.update(block)
                    raw.write(block)
                    handler.wfile.write(block)
                    handler.wfile.flush()
                    count += 1
                raw.flush()
                os.fsync(raw.fileno())
            write_new(stem.with_suffix(".receipt.json"), {"n": n, "http_status": status,
                      "response_bytes": total, "response_sha256": digest.hexdigest(), "chunks": count,
                      "rpc_complete": True, "authoritative_usage": False})
        except BaseException as exc:
            self.failed = True
            if n is not None:
                path = self.ledger / f"{n:04d}.failure.json"
                if not path.exists():
                    write_new(path, {"n": n, "error_type": type(exc).__name__, "rpc_complete": False})
            handler.close_connection = True
        finally:
            handler.close_connection = True
            self.lock.release()

    def close(self):
        if self.server:
            self.server.shutdown()
            self.server.server_close()
        if self.thread:
            self.thread.join(timeout=2)


def serve_job(path: Path, *, incoming=None, outgoing=None, runner=None, allowed_root=None) -> int:
    incoming = incoming or sys.stdin.buffer
    outgoing = outgoing or sys.stdout.buffer
    bridge = None
    try:
        job, job_sha = load_job(path, allowed_root=allowed_root)
        artifact = Path(job["artifact"])
        root = Path(job["base"])
        if not artifact.is_absolute() or not artifact.is_relative_to(root / "roots") or artifact.resolve() != artifact:
            raise ProtocolError("Invalid artifact path")
        artifact.mkdir(parents=True, exist_ok=False)
        write_new(artifact / "JOB.json", job)
        bridge = Bridge(job, incoming, outgoing, artifact / "rpc-ledger").start()
        bridge.emit({"type": "hello", "root_id": job["root_id"], "job_sha256": job_sha, "pid": os.getpid()})
        if runner is None:
            from remote_runner import run_job
            runner = run_job
        result = runner(job, bridge.endpoint, bridge.token)
        if bridge.failed:
            result = {**result, "transport_failed": True, "rpc_failed": True}
        bridge.close()
        bridge = None
        frame(outgoing, {"type": "result", "root_id": job["root_id"], "job_sha256": job_sha, "result": result})
        return 0
    except BaseException as exc:
        try:
            frame(outgoing, {"type": "fatal", "error_type": type(exc).__name__}, deadline=time.monotonic() + 2)
        except BaseException:
            pass
        return 1
    finally:
        if bridge is not None:
            bridge.close()


def main():
    if os.name == "nt":
        import msvcrt
        msvcrt.setmode(sys.stdin.fileno(), os.O_BINARY)
        msvcrt.setmode(sys.stdout.fileno(), os.O_BINARY)
    # Isolated Python (-I) omits the script directory; only this fixed runtime
    # sibling directory is added, never project/model-controlled paths.
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    parser = argparse.ArgumentParser()
    parser.add_argument("--job", type=Path, required=True)
    args = parser.parse_args()
    return serve_job(args.job)


if __name__ == "__main__":
    raise SystemExit(main())
