#!/usr/bin/env python3
"""Fetch one pinned GitHub PR head and write a bounded review diff."""
import argparse
from concurrent.futures import Future, TimeoutError as ReadTimeout
import os
from pathlib import Path
import re
import signal
import subprocess
from threading import Thread
from time import monotonic
import uuid

HARD_MAX_BYTES = 10 * 1024 * 1024
DEFAULT_MAX_BYTES = 1024 * 1024
COMMAND_TIMEOUT = 30


def git(root, *args, check=True):
    try:
        result = subprocess.run(["git", *args], cwd=root, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, check=False, timeout=COMMAND_TIMEOUT)
    except (OSError, subprocess.TimeoutExpired):
        raise RuntimeError("git command failed or timed out") from None
    if check and result.returncode:
        raise RuntimeError("git command failed")
    return result


def diff_bytes(root, local_head, fetched_sha, limit):
    command = ["git", "diff", "--no-color", "--no-ext-diff", "--no-textconv", "--binary",
               "--src-prefix=a/", "--dst-prefix=b/",
               "--ignore-submodules=none", "--submodule=short",
               f"{local_head}...{fetched_sha}"]
    process = subprocess.Popen(command, cwd=root, stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL, start_new_session=os.name == "posix")
    # A quiet diff can block on the first read. Bound both the read and exit
    # with one deadline, without buffering an arbitrary diff via communicate().
    deadline = monotonic() + COMMAND_TIMEOUT
    output = Future()

    def read_diff():
        try:
            with process.stdout as stream:
                output.set_result(stream.read(limit + 1))
        except OSError as error:
            output.set_exception(error)

    try:
        Thread(target=read_diff, daemon=True).start()
        data = output.result(timeout=max(0, deadline - monotonic()))
        if len(data) > limit:
            raise ValueError(f"diff exceeds the {limit}-byte limit; no file was written")
        if process.wait(timeout=max(0, deadline - monotonic())):
            raise RuntimeError("git diff failed")
        return data
    except (ReadTimeout, subprocess.TimeoutExpired):
        raise RuntimeError("git diff failed or timed out") from None
    finally:
        if process.poll() is None:
            try:
                if os.name == "posix":
                    os.killpg(process.pid, signal.SIGKILL)
                else:
                    process.kill()
            except (PermissionError, ProcessLookupError):
                process.kill()
            process.wait()


def prepare(pr_number, expected_sha, output, max_bytes=DEFAULT_MAX_BYTES, root=None):
    if not isinstance(pr_number, int) or pr_number <= 0:
        raise ValueError("PR number must be a positive integer")
    if not re.fullmatch(r"(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})", expected_sha):
        raise ValueError("expected head SHA must be a full 40- or 64-character hexadecimal SHA")
    if not 1 <= max_bytes <= HARD_MAX_BYTES:
        raise ValueError(f"max bytes must be between 1 and {HARD_MAX_BYTES}")
    dest = Path(output)
    if dest.exists() or dest.is_symlink():
        raise ValueError("output already exists; choose a new file")
    root = Path.cwd() if root is None else Path(root)
    top = git(root, "rev-parse", "--show-toplevel")
    if top.returncode:
        raise ValueError("run this from a trusted Git checkout")
    root = Path(os.fsdecode(top.stdout.removesuffix(b"\n")))
    status = git(root, "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none")
    if status.returncode or status.stdout:
        raise ValueError("checkout must be clean, including untracked files")
    local_head = git(root, "rev-parse", "--verify", "HEAD").stdout.decode().strip()
    temp_ref = f"refs/sky/pr-review/{uuid.uuid4().hex}"
    pull_ref = f"+refs/pull/{pr_number}/head:{temp_ref}"
    try:
        git(root, "fetch", "--no-recurse-submodules", "--refmap=", "--no-write-fetch-head",
            "--no-tags", "origin", pull_ref)
        fetched_sha = git(root, "rev-parse", "--verify", temp_ref).stdout.decode().strip()
        if fetched_sha.lower() != expected_sha.lower():
            raise ValueError("fetched PR head does not match the pinned expected SHA")
        if git(root, "rev-parse", "--verify", "HEAD").stdout.decode().strip() != local_head:
            raise ValueError("local HEAD changed during fetch")
        status = git(root, "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none")
        if status.returncode or status.stdout:
            raise ValueError("checkout became dirty during fetch")
        if git(root, "merge-base", local_head, fetched_sha, check=False).returncode:
            raise ValueError("PR head has no merge base with local HEAD")
        data = diff_bytes(root, local_head, fetched_sha, max_bytes)
        if git(root, "rev-parse", "--verify", "HEAD").stdout.decode().strip() != local_head:
            raise ValueError("local HEAD changed during diff")
        status = git(root, "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=none")
        if status.returncode or status.stdout:
            raise ValueError("checkout became dirty during diff")
        # O_EXCL prevents replacement races; fchmod makes the intended mode independent of umask.
        fd = os.open(dest, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        try:
            os.fchmod(fd, 0o600)
            with os.fdopen(fd, "wb") as stream:
                fd = -1
                stream.write(data)
        finally:
            if fd >= 0:
                os.close(fd)
    finally:
        git(root, "update-ref", "-d", temp_ref, check=False)
    return len(data)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pr", required=True, type=int, help="positive GitHub PR number")
    parser.add_argument("--expected-head", required=True, help="full pinned PR head SHA")
    parser.add_argument("--max-bytes", type=int, default=DEFAULT_MAX_BYTES,
                        help=f"diff size limit (maximum {HARD_MAX_BYTES})")
    parser.add_argument("output", help="new, non-existing diff file for review")
    args = parser.parse_args(argv)
    try:
        size = prepare(args.pr, args.expected_head, args.output, args.max_bytes)
    except (OSError, ValueError, RuntimeError) as error:
        parser.error(str(error))
    print(f"Wrote {size} diff bytes to {args.output}")


if __name__ == "__main__":
    main()
