# Sky by NEXCORE · Created by Teo
# Copyright (c) 2026 Teo
# SPDX-License-Identifier: MPL-2.0
"""Host-side MCP tool for one approved delivery into an isolated checkout.

The host owns the two MCP sessions and the exclusive workspace lease. It
selects the request and paths before exposing the tool. It must bind the
project importer to that exact receipt, verify the baseline and stage changes
outside the user's working copy. A failed stage must never be published.
"""
import copy
import json
import re
import threading


def _require(condition):
    if not condition:
        raise ValueError("Invalid delivery receipt")


def _digest(value):
    return isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value)


def _object(pairs):
    obj = dict(pairs)
    _require(len(obj) == len(pairs))
    return obj


def _reply(data, error=False):
    return {"isError": error, "content": [{"type": "text", "text": json.dumps(data, separators=(",", ":"))}]}


def _result(reply):
    _require(isinstance(reply, dict) and reply.get("isError") is False)
    blocks = reply.get("content")
    _require(isinstance(blocks, list) and len(blocks) == 1 and blocks[0].get("type") == "text")
    text = blocks[0]["text"]
    _require(isinstance(text, str) and len(text) <= 1_048_576)
    data = json.loads(text, object_pairs_hook=_object)
    _require(isinstance(data, dict))
    return data


def _project_success(data, *, checking=False):
    # MCP isError covers the tool call. A project can separately report
    # failure in its JSON payload, even when it echoes the requested files.
    for key in ("ok", "success", "passed"):
        _require(data.get(key, True) is True)
    for key in ("timed_out", "cancelled"):
        _require(data.get(key, False) is False)
    if "state" in data:
        states = ("SUCCEEDED", "DONE", "COMPLETED", "SUCCESS", "OK")
        states += ("PASSED",) if checking else ("STAGED", "DELIVERED")
        _require(data["state"] in states)
    if checking or "exit" in data:
        _require(type(data.get("exit")) is int and data["exit"] == 0)


def sky_run_tool():
    """Advertise this tool only on an explicitly enabled, prepared connection."""
    return {
        "name": "sky_run",
        "description": "Run the prepared task, deliver its verified candidate to the isolated project and run its public check, in that order. Call once with {}.",
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False, "required": []},
    }


class PreparedDelivery:
    """One explicit, idempotent invocation per exclusive MCP session.

    call(server, tool, {}) returns the MCP CallToolResult dictionary.
    bind(sha256) must verify and bind the sole eligible candidate to the
    importer and return its exact changed-path-to-SHA256 map. audit(step,
    result) persists receipts locally. These callbacks are trusted host code.
    No commands, credentials, paths or model-generated text are executed here.
    """
    def __init__(self, *, request_id, allowed, call, bind, audit):
        _require(isinstance(request_id, str) and re.fullmatch("[A-Za-z0-9_-]{1,64}", request_id))
        _require(isinstance(allowed, (tuple, list, set, frozenset)) and allowed)
        for path in allowed:
            _require(isinstance(path, str) and not any(s in path for s in ("\\", ":", "\0")))
            _require(all(part not in ("", ".", "..") for part in path.split("/")))
        _require(all(callable(cb) for cb in (call, bind, audit)))
        self._request_id = request_id
        self._allowed = frozenset(allowed)
        self._call, self._bind, self._audit = call, bind, audit
        self._lock = threading.Lock()
        self._reply = None

    def _invoke(self, server, name):
        self._step = name
        result = self._call(server, name, {})
        self._audit(name, copy.deepcopy(result))
        return _result(result)

    def _deliver(self):
        receipt = self._invoke("sky", "sky_run")
        _require(receipt.get("request_id") == self._request_id and receipt.get("state") == "SUCCEEDED")
        _require(receipt.get("source_changed_without_apply") is False and receipt.get("applied", False) is False)
        _require(_digest(receipt.get("candidate_revision")))
        digest = receipt.get("candidate_receipt_sha256")
        _require(_digest(digest))
        checks = receipt.get("checks")
        _require(isinstance(checks, list) and checks and all(c.get("passed") is True for c in checks))
        self._step = "bind"
        files = copy.deepcopy(self._bind(digest))
        _require(isinstance(files, dict) and files and files.keys() <= self._allowed)
        _require(all(_digest(v) for v in files.values()))
        _require(type(receipt.get("changed_file_count")) is int and receipt["changed_file_count"] == len(files))
        self._audit("bind", {"receipt": digest, "changed_files": dict(files)})
        transfer = self._invoke("project", "deliver_candidate")
        _project_success(transfer)
        _require(transfer.get("receipt") == digest and transfer.get("changed_files") == files)
        check = self._invoke("project", "public_check")
        _project_success(check, checking=True)
        return _reply({"state": "SUCCEEDED", "candidate_receipt_sha256": digest,
                       "delivered": len(files), "public_exit": 0})

    def call_tool(self, name, arguments):
        if name != "sky_run" or not isinstance(arguments, dict) or arguments:
            return _reply({"state": "REJECTED", "reason": "Expected sky_run with {}"}, True)
        with self._lock:
            if self._reply is None:
                # Set a terminal failure marker *before* any side effect. A
                # repeated call cannot trigger another worker or another import.
                self._step = "sky_run"
                self._reply = _reply({"state": "FAILED", "step": "interrupted"}, True)
                try:
                    self._reply = self._deliver()
                except Exception:
                    self._reply = _reply({"state": "FAILED", "step": self._step}, True)
            return copy.deepcopy(self._reply)
