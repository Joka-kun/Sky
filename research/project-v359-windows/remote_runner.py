"""One fresh remote root, using identical public files and self-directed reads.

No private graders, gateway credentials, SSH tunnels, retry or fallback.
The parent performs functional/private grading and authoritative accounting.
"""
from __future__ import annotations

import base64
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import time
from urllib.parse import urlsplit

from stdio_bridge import FIXED_BASE, MAX_BODY, ProtocolError, sha, write_new

ROUTES = {"codex/gpt-6-luna", "commandcode/deepseek/deepseek-v4.1-flash"}
FILES = {"TASK.md", "solution.py", "acceptance.py"}
BUDGETS = {"model_requests": 32, "tool_calls": 96, "seconds": 600, "context_utf8_bytes": 192000}
POLICY = {"reasoning_effort": "high", "max_tokens": 12000, "service_tier": "default"}
MINI_COMMIT = "04d809ceab9df28f9adaed044884180159172930"
PYTHON_EXE = r"C:\Program Files\Python313\python.exe"
RUNTIME_MODE = "windows_native_agent_linux_oci_executor"
NO_WINDOW = 0x08000000
INSTRUCTION = ("Implement every requirement in TASK.md. Read the supplied files yourself. "
               "Only solution.py may change. Preserve TASK.md, acceptance.py, all file modes "
               "and the project file set. Run the public check: python3 -B acceptance.py .")
CHECK_CODE = "import runpy,sys; sys.argv=['acceptance.py','.']; runpy.run_path('acceptance.py',run_name='__main__')"


class BudgetError(RuntimeError):
    pass


from general_project import wire_inventory as inventory, writable_paths, relative, snapshot


def canonical(path, base, *, existing=True):
    p = Path(path)
    if not p.is_absolute() or p.resolve(strict=existing) != p or not p.is_relative_to(base):
        raise ValueError("Path must be canonical inside the v351 root")
    return p


def validate_job(job):
    fields = {"schema", "experiment", "root_id", "base", "arm", "model", "project", "artifact",
              "sky_binary", "oci_profile", "mini_vendor", "mini_commit", "python_paths", "code_pins",
              "fixture_pins", "budgets", "request_policy", "writable_paths", "runtime_version", "runtime_mode", "python_executable"}
    if set(job) != fields or job["schema"] != 1 or job["experiment"] != "sky-diverse-v359":
        raise ValueError("Exact v351 root job schema required")
    if (job["arm"] not in {"sky", "mini"} or job["model"] not in ROUTES
            or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,159}", job["root_id"])
            or job["budgets"] != BUDGETS or job["request_policy"] != POLICY or job["mini_commit"] != MINI_COMMIT
            or job["runtime_mode"] != RUNTIME_MODE or job["python_executable"] != PYTHON_EXE):
        raise ValueError("Unregistered root/model/arm/budgets/revision")
    base = Path(job["base"])
    if os.name != "nt" or base != Path(FIXED_BASE).resolve(strict=True) or sys.version_info[:2] != (3, 13):
        raise ValueError("Windows-native Python 3.13 and the fixed dedicated workspace are required")
    project = canonical(job["project"], base)
    artifact = canonical(job["artifact"], base)
    if not project.is_relative_to(base / "roots") or not artifact.is_relative_to(base / "roots"):
        raise ValueError("Project and artifacts must be inside the dedicated research workspace")
    if project.is_relative_to(artifact) or artifact.is_relative_to(project):
        raise ValueError("Project and artifacts must be disjoint")
    if inventory(project) != job["fixture_pins"] or job["runtime_version"] != "general-project-v359.1":
        raise ValueError("Public fixture pin mismatch")
    writable_paths(job["writable_paths"], job["fixture_pins"])
    pins = job["code_pins"]
    if not isinstance(pins, dict):
        raise ValueError("Code pins required")
    for path, digest in pins.items():
        p = Path(path)
        if not p.is_absolute() or p.resolve(strict=True) != p:raise ValueError("Code pin canonical path required")
        if not p.is_file() or p.stat().st_nlink != 1 or sha(p.read_bytes()) != digest:
            raise ValueError("Remote code pin drift")
    binary, profile = canonical(job["sky_binary"], base), canonical(job["oci_profile"], base)
    if profile != base / "profile.json":
        raise ValueError("Sky helper and mini must use the same fixed image profile")
    vendor = Path(job["mini_vendor"])
    if not vendor.is_absolute() or vendor.resolve(strict=True) != vendor:raise ValueError("Vendor canonical path required")
    required = [Path(__file__).resolve(), Path(__file__).with_name("stdio_bridge.py"),
                Path(__file__).with_name("oci_environment.py"), Path(__file__).with_name("general_project.py"), binary, profile,
                base / "sky_oci_command.py",
                vendor / "src/minisweagent/config/mini.yaml",
                vendor / "src/minisweagent/agents/default.py",
                vendor / "src/minisweagent/models/openrouter_model.py",
                vendor / "src/minisweagent/models/utils/actions_toolcall.py"]
    if any(str(p) not in pins for p in required):
        raise ValueError("All remote runtime, binary, image-profile and mini core files must be pinned")
    if not isinstance(job["python_paths"], list):
        raise ValueError("Explicit dependency paths required")
    for path in job["python_paths"]:
        p = Path(path)
        if not p.is_absolute() or p.resolve(strict=True) != p:raise ValueError("Dependency canonical path required")
    return base, project, artifact


def instruction(job):
    return ("Implement every requirement in TASK.md. Read the supplied files yourself. "
            "Only these existing files may change: " + ", ".join(job["writable_paths"]) +
            ". Preserve every other file, all modes and the project file set. "
            "Run the public check: python3 -B acceptance.py .")

def plan_inputs(job):
    checks=[{"id":"acceptance","argv":["python3","-I","-B","-c",CHECK_CODE],"cwd":".","timeout":40}]
    budget={"model_calls":32,"tool_calls":96,"seconds":600,"context_chars":192000}
    selected=sorted(job["fixture_pins"])
    draft={"schema_version":2,"task_id":"diverse-v359","goal":instruction(job),"inputs":selected,
      "scope":{"write":job["writable_paths"]},"commands":["run_acceptance"],"checks":["acceptance"],
      "context":{"summary":"Read selected public files yourself and satisfy TASK.md."},"budgets":budget,
      "requirements":[{"text":"Fulfill every requirement in TASK.md and referenced public specifications.","source":"TASK.md","checks":["acceptance"]}]}
    operator={"read":selected,"write":job["writable_paths"],"checks":checks,"commands":[checks[0]|{"id":"run_acceptance"}],"budgets":budget}
    return draft,operator


def verified_submission(response):
    turns = response.get("turns") or []
    if response.get("error") or not turns:
        return False
    last = turns[-1]
    calls, results = last.get("tool_calls") or [], last.get("tool_results") or []
    return (last.get("error") is None and len(calls) == len(results) and bool(calls)
            and all(r.get("ok") is True for r in results)
            and calls[-1].get("name") == "code_verify"
            and calls[-1].get("arguments", {}).get("complete") is True
            and results[-1].get("id") == calls[-1].get("id")
            and {r.get("id") for r in results[-1].get("checks", [])} == {"acceptance"}
            and all(r.get("passed") is True for r in results[-1]["checks"]))


def request_cancel(state):
    deadline = time.monotonic() + 1
    while True:
        try:
            return _request_cancel_once(state)
        except OSError as exc:
            if getattr(exc, "winerror", None) not in {32, 33} or time.monotonic() >= deadline:
                raise
            time.sleep(.02)  # Native reader's brief share lock; never replace the file.


def _request_cancel_once(state):
    path = Path(state) / "cancel"
    if not path.exists():
        return False
    info = path.lstat()
    if path.is_symlink() or not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or path.read_bytes() not in {b"0", b"1"}:
        raise ValueError("Invalid owned cancellation marker")
    with path.open("r+b") as marker:
        marker.write(b"1")
        marker.flush()
        os.fsync(marker.fileno())
    if path.stat().st_ino != info.st_ino:
        raise ValueError("Cancellation marker identity changed")
    return True


def run_sky(job, endpoint, token, artifact, deadline):
    project, binary = Path(job["project"]), Path(job["sky_binary"])
    before = inventory(project)
    draft, operator = plan_inputs(job)
    write_new(artifact / "draft.json", draft)
    write_new(artifact / "operator.json", operator)
    sealed = subprocess.run([str(binary), "contract", "seal", "--contract", str(artifact / "draft.json"),
                            "--project", str(project), "--operator", str(artifact / "operator.json")],
                            capture_output=True, timeout=min(30, max(1, deadline - time.monotonic())), creationflags=NO_WINDOW)
    write_new(artifact / "seal.stdout", sealed.stdout)
    write_new(artifact / "seal.stderr", sealed.stderr)
    value = json.loads(sealed.stdout)
    if sealed.returncode or not value.get("ok"):
        raise RuntimeError("Sky contract seal failed")
    write_new(artifact / "task.contract", value["contract"])
    write_new(artifact / "request.json", {"messages": [{"role": "user", "content": instruction(job)}],
              "limits": {"max_turns": 32, "max_tool_calls": 96, "max_context_bytes": 192000},
              "timeout_ms": 600000, "cancelled": False})
    write_new(artifact / "config.json", {"base_url": endpoint.removesuffix("/chat/completions"),
              "model": job["model"], "api_key_env": "SKY_MINI_RELAY_KEY", "max_output_tokens": 12000,
              "reasoning_effort": "high", "economy": {"selective_inputs": True, "prefill_sources": False,
              "prefill_references": False}})
    for name in ["home", "tmp"]:
        (artifact / name).mkdir()
    argv = [str(binary), "model", "--contract", str(artifact / "task.contract"), "--project", str(project),
            "--operator", str(artifact / "operator.json"), "--state", str(artifact / "state"),
            "--config", str(artifact / "config.json"), "--request", str(artifact / "request.json")]
    write_new(artifact / "COMMAND.json", {"argv": argv, "host_model_execution": True,
              "checks_in_networkless_oci": True, "gateway_key_remote": False,
              "runtime_mode": RUNTIME_MODE, "native_windows_isolation": False, "wsl": False})
    system_root = os.environ.get("SystemRoot", r"C:\Windows")
    env = {"PATH": str(Path(PYTHON_EXE).parent) + ";" + system_root + r"\System32",
           "SystemRoot": system_root, "WINDIR": system_root,
           "HOME": str(artifact / "home"), "USERPROFILE": str(artifact / "home"),
           "TMPDIR": str(artifact / "tmp"), "TEMP": str(artifact / "tmp"), "TMP": str(artifact / "tmp"),
           "LANG": "C", "SKY_MINI_RELAY_KEY": token, "PYTHONDONTWRITEBYTECODE": "1"}
    timed, cancellation_requested, cancellation_error = False, False, None
    with (artifact / "stdout.json").open("xb") as out, (artifact / "stderr.log").open("xb") as err:
        proc = subprocess.Popen(argv, env=env, stdout=out, stderr=err, creationflags=NO_WINDOW)
        try:
            code = proc.wait(timeout=max(1, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            timed = True
            try:
                cancellation_requested = request_cancel(artifact / "state")
            except BaseException as exc:
                cancellation_error = type(exc).__name__
            try:
                code = proc.wait(timeout=25)
            except subprocess.TimeoutExpired:
                proc.terminate()  # Only the child created by this root.
                try:
                    code = proc.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    code = proc.wait(timeout=5)
    try:
        response = json.loads((artifact / "stdout.json").read_bytes())
    except ValueError:
        response = {"error": "SKY_NO_RESULT"}
    workspace = artifact / "state/prepared/workspace"
    scope, delivered = False, False
    if workspace.is_dir():
        after = inventory(workspace)
        scope = (before.keys() == after.keys() and all(after[n]["mode_family"] == row["mode_family"] for n, row in before.items())
                 and all(after[n] == row for n, row in before.items() if n not in job["writable_paths"]))
        if scope:
            for name in job["writable_paths"]:
                shutil.copyfile(workspace / name, project / name)
            delivered = True
    error = str(response.get("error") or "")
    return {"arm": "sky", "submitted": verified_submission(response) and code == 0,
            "scope": scope, "scope_valid": scope, "delivered": delivered, "timeout": timed,
            "cancellation_requested": cancellation_requested, "cancellation_error_type": cancellation_error,
            "exit_code": code, "response": response, "tool_calls": response.get("tools_used", 0),
            "budget_failed": error in {"BUDGET_EXHAUSTED", "CONTEXT_LIMIT", "TURN_LIMIT", "TOOL_LIMIT", "TURN_BUDGET_EXCEEDED"},
            "transport_failed": error.startswith("MODEL_")}


class Collector:
    def __init__(self):
        self.pending, self.done, self.error, self.usage, self.finish = b"", False, False, None, None
        self.content, self.calls, self.model = [], {}, None

    def feed(self, block):
        self.pending += block
        if len(self.pending) > 8 * 1024 * 1024:
            raise ProtocolError("SSE line limit")
        while b"\n" in self.pending:
            line, self.pending = self.pending.split(b"\n", 1)
            if not line.startswith(b"data:"):
                continue
            value = line[5:].strip()
            if value == b"[DONE]":
                self.done = True
                continue
            item = json.loads(value)
            self.error |= bool(item.get("error") or item.get("type") in {"response.failed", "response.incomplete", "error"})
            self.usage = item.get("usage") or self.usage
            self.model = item.get("model") or self.model
            for choice in item.get("choices", []):
                if choice.get("index", 0) != 0:
                    raise ProtocolError("Multiple choices not admitted")
                self.finish = choice.get("finish_reason") or self.finish
                delta = choice.get("delta") or {}
                if delta.get("content"):
                    self.content.append(delta["content"])
                for call in delta.get("tool_calls") or []:
                    slot = self.calls.setdefault(call["index"], {"id": "", "type": "function", "function": {"name": "", "arguments": ""}})
                    slot["id"] += call.get("id", "")
                    for key in ("name", "arguments"):
                        slot["function"][key] += (call.get("function") or {}).get(key, "")

    def result(self):
        usage = self.usage or {}
        if (self.error or not self.done or not self.finish or self.pending.strip()
                or any(type(usage.get(k)) is not int or usage[k] < 0 for k in ("prompt_tokens", "completion_tokens"))):
            raise ProtocolError("Failed or unaccounted SSE completion")
        if "total_tokens" in usage and usage["total_tokens"] != usage["prompt_tokens"] + usage["completion_tokens"]:
            raise ProtocolError("SSE usage mismatch")
        calls = [self.calls[i] for i in sorted(self.calls)]
        if any(not c["id"] or not c["function"]["name"] for c in calls):
            raise ProtocolError("Incomplete SSE tool call")
        return {"choices": [{"index": 0, "message": {"role": "assistant", "content": "".join(self.content) or None,
                "tool_calls": calls}, "finish_reason": self.finish}], "usage": self.usage, "model": self.model}


def run_mini(job, endpoint, token, artifact, deadline):
    os.environ.update(MSWEA_GLOBAL_CONFIG_DIR=str(artifact / "mini-config"), MSWEA_SILENT_STARTUP="1",
                      MSWEA_MODEL_RETRY_STOP_AFTER_ATTEMPT="1")
    for path in [*job["python_paths"], str(Path(job["mini_vendor"]) / "src")]:
        if path not in sys.path:
            sys.path.insert(0, path)
    import yaml
    from minisweagent.agents.default import DefaultAgent
    from minisweagent.models.openrouter_model import OpenRouterModel
    from minisweagent.models.utils.actions_toolcall import BASH_TOOL
    from minisweagent.environments.local import LocalEnvironment
    from oci_environment import OCIEnvironment

    class Model(OpenRouterModel):
        abort_exceptions = [Exception, KeyboardInterrupt]

        def __init__(self, **kwargs):
            super().__init__(model_name=job["model"], cost_tracking="ignore_errors", **kwargs)
            self._api_key = ""
            self.calls, self.failed, self.budget_failed = 0, False, False

        def _query(self, messages, **kwargs):
            if kwargs or self.failed:
                raise ProtocolError("Mini query configuration or previous transport failure")
            if self.calls >= 32 or time.monotonic() >= deadline or len(json.dumps(messages, ensure_ascii=False).encode()) > 192000:
                self.budget_failed = True
                raise BudgetError("Mini model/time/request/context budget exhausted")
            payload = {"model": job["model"], "messages": messages, "tools": [BASH_TOOL], "stream": True,
                       "stream_options": {"include_usage": True}, **POLICY}
            body = json.dumps(payload, ensure_ascii=False).encode()
            if len(body) > MAX_BODY:
                self.budget_failed = True
                raise BudgetError("Mini request body limit")
            self.calls += 1
            stem = artifact / "client-ledger" / f"{self.calls:04d}"
            write_new(stem.with_suffix(".request.json"), body)
            write_new(stem.with_suffix(".intent.json"), {"n": self.calls, "request_sha256": sha(body),
                      "retry": False, "authoritative_usage": False})
            collector, conn = Collector(), http.client.HTTPConnection("127.0.0.1", urlsplit(endpoint).port,
                        timeout=max(1, deadline - time.monotonic()))
            row = {"n": self.calls, "authoritative_usage": False, "usage": None, "done": False}
            try:
                conn.request("POST", "/v1/chat/completions", body, {"Content-Type": "application/json", "Authorization": "Bearer " + token})
                response = conn.getresponse()
                row["http_status"] = response.status
                with stem.with_suffix(".sse").open("xb") as raw:
                    while True:
                        if response.fp is None:
                            break
                        remaining = deadline - time.monotonic()
                        if remaining <= 0:
                            raise TimeoutError("Mini root HTTP read deadline")
                        sock = conn.sock or getattr(getattr(response.fp, "raw", None), "_sock", None)
                        if sock is None:
                            raise ProtocolError("Mini HTTP response socket missing")
                        sock.settimeout(remaining)
                        block = response.read1(8192)
                        if not block:
                            break
                        raw.write(block)
                        collector.feed(block)
                    raw.flush()
                    os.fsync(raw.fileno())
                if response.status != 200:
                    raise ProtocolError("Remote loopback relay rejected request")
                value = collector.result()
                row.update(usage=collector.usage, done=True)
                return value
            except BaseException as exc:
                self.failed = True
                row.update(error_type=type(exc).__name__, usage=collector.usage)
                raise
            finally:
                row["unknown_usage_attempts"] = int(row["usage"] is None)
                write_new(stem.with_suffix(".receipt.json"), row)
                conn.close()

    class Budgeted:
        def __init__(self, env):
            self.env, self.steps = env, 0
            self.tool_budget_failed = False

        def execute(self, *args, **kwargs):
            if self.steps >= 96 or time.monotonic() >= deadline:
                self.tool_budget_failed = True
                raise TimeoutError("Mini tool/time budget exhausted")
            self.steps += 1
            return self.env.execute(*args, **kwargs)

        def get_template_vars(self, **kwargs):
            return self.env.get_template_vars(**kwargs)

        def serialize(self):
            return self.env.serialize()

    cfg_path = Path(job["mini_vendor"]) / "src/minisweagent/config/mini.yaml"
    cfg = yaml.safe_load(cfg_path.read_text())
    client, env, bounded, agent = None, None, None, None
    errors, exit_info = [], {}
    try:
        env = OCIEnvironment(Path(job["project"]), artifact / "environment", profile=Path(job["oci_profile"]),
                             timeout=40, root_seconds=600, readonly=False,
                             submission_checker=LocalEnvironment._check_finished, writable=job["writable_paths"])
        env.deadline = min(env.deadline, deadline)
        bounded = Budgeted(env)
        client = Model(observation_template=cfg["model"]["observation_template"],
                       format_error_template=cfg["model"]["format_error_template"])
        agent = DefaultAgent(client, bounded, system_template=cfg["agent"]["system_template"],
                   instance_template=cfg["agent"]["instance_template"], step_limit=32, cost_limit=0,
                   wall_time_limit_seconds=600, output_path=artifact / "trajectory.json")
        exit_info = agent.run(instruction(job))
    except BaseException as exc:
        errors.append({"error_type": type(exc).__name__})
        if agent and agent.messages:
            exit_info = agent.messages[-1].get("extra", {})
    finally:
        if env:
            try:
                env.close()
            except BaseException as exc:
                errors.append({"stage": "cleanup", "error_type": type(exc).__name__})
        if agent:
            try:
                agent.save(artifact / "trajectory.json")
            except BaseException as exc:
                errors.append({"stage": "trajectory", "error_type": type(exc).__name__})
    status = exit_info.get("exit_status", errors[-1]["error_type"] if errors else "Unknown")
    timed = time.monotonic() >= deadline or status == "TimeExceeded"
    return {"arm": "mini", "exit_status": status, "submitted": status == "Submitted",
            "scope": env.scope_valid if env else False, "scope_valid": env.scope_valid if env else False,
            "delivered": bool(env and env.scope_valid and all((Path(job["project"])/n).is_file() for n in job["writable_paths"])), "timeout": timed,
            "budget_failed": timed or status in {"LimitsExceeded", "TimeExceeded"} or bool(bounded and bounded.tool_budget_failed) or bool(client and client.budget_failed),
            "transport_failed": bool(client and client.failed), "errors": errors,
            "requests": client.calls if client else 0, "tool_calls": bounded.steps if bounded else 0}


def run_job(job, endpoint, token):
    started, deadline = time.monotonic(), time.monotonic() + 600
    base, project, artifact = validate_job(job)
    url = urlsplit(endpoint)
    if url.scheme != "http" or url.hostname != "127.0.0.1" or not url.port or url.port == 20128 or url.path != "/v1/chat/completions":
        raise ValueError("Only the remote private loopback bridge endpoint is admitted")
    claim = artifact / "ROOT-CLAIM.json"
    write_new(claim, {"root_id": job["root_id"], "arm": job["arm"], "model": job["model"],
              "fixture_pins": job["fixture_pins"], "budgets": BUDGETS, "request_policy": POLICY,
              "source_preload": False, "private_grader_remote": False, "model_parent_calls": 0})
    agent_artifact = artifact / "agent"
    agent_artifact.mkdir(mode=0o700)
    with (artifact / "runner.stdout.log").open("x") as log, contextlib.redirect_stdout(log):
        try:
            result = (run_sky if job["arm"] == "sky" else run_mini)(job, endpoint, token, agent_artifact, deadline)
        except BaseException as exc:
            result = {"arm": job["arm"], "submitted": False, "scope": False, "scope_valid": False,
                      "delivered": False, "errors": [{"error_type": type(exc).__name__}], "setup_failed": True}
    cleanup = []
    for path in artifact.rglob("CLEANUP.json"):
        row = json.loads(path.read_text())
        cleanup.append({"path": path.relative_to(artifact).as_posix(), "removed": row.get("removed")})
    result.update(root_id=job["root_id"], model=job["model"], seconds=time.monotonic() - started,
                  cleanup=cleanup, cleanup_ok=bool(cleanup) and all(row["removed"] is True for row in cleanup),
                  usage_scope="parent_metered_relay_authoritative_client_not_additive",
                  model_parent_calls=0, private_grader_remote=False)
    result.update(runtime_mode=RUNTIME_MODE, native_windows_isolation=False, wsl=False,
                  fixture_mode_semantics="windows_readonly_or_writable_per_root",
                  python_version=sys.version, python_executable=sys.executable)
    try:
        files=snapshot(project)
        result["candidate_files"]={n:{"body_b64":r["body"],"sha256":r["sha256"],"mode":r["mode"]} for n,r in files.items()}
        result["candidate_manifest"]={n:{"sha256":r["sha256"],"mode":r["mode"]} for n,r in files.items()}
    except BaseException as exc:
        result["candidate_error"]=type(exc).__name__;result["delivered"]=False
    attestations=[]
    for path in artifact.rglob("ATTESTATION.json"):
        row=json.loads(path.read_text());attestations.append({"path":path.relative_to(artifact).as_posix(),"sha256":sha(path.read_bytes()),"passed":row.get("passed"),"failed_checks":[k for k,v in row.get("checks",{}).items() if v is not True]})
    result["isolation_attestations"]=attestations
    result["isolation_ok"]=bool(attestations) and all(x["passed"] is True and not x["failed_checks"] for x in attestations)
    result.setdefault("errors",[{"error":str(result["response"]["error"])}] if (result.get("response") or {}).get("error") else [])
    result["runtime_version"]=job["runtime_version"]
    result["writable_paths"]=job["writable_paths"]
    result["delivered_fixture_inventory"] = inventory(project)
    write_new(artifact / "ROOT-RESULT.json", result)
    # Full Sky trajectory remains in ROOT-RESULT/stdout on the remote.  A bounded
    # verdict plus candidate is enough for independent grading on the parent.
    wire = {key: value for key, value in result.items() if key != "response"}
    wire["artifact"] = str(artifact)
    wire["root_result_sha256"] = sha((artifact / "ROOT-RESULT.json").read_bytes())
    return wire
