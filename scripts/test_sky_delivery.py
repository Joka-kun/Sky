# Sky by NEXCORE · Created by Teo
# Copyright (c) 2026 Teo
# SPDX-License-Identifier: MPL-2.0
import concurrent.futures
import json
import unittest

from sky_delivery import PreparedDelivery, sky_run_tool


class DeliveryTests(unittest.TestCase):
    def setUp(self):
        digest = "f" * 64
        self.files = {"out.txt": "b" * 64}
        self.receipts = {
            "sky_run": {"state": "SUCCEEDED", "request_id": "job1", "source_changed_without_apply": False,
                        "candidate_revision": "a" * 64, "candidate_receipt_sha256": digest,
                        "checks": [{"passed": True}], "changed_file_count": 1},
            "deliver_candidate": {"receipt": digest, "changed_files": self.files},
            "public_check": {"exit": 0, "output": "untrusted"},
        }
        self.calls, self.audit = [], []

    def call(self, server, name, args):
        self.calls.append((server, name, args))
        value = self.receipts[name]
        text = value if isinstance(value, str) else json.dumps(value)
        return {"content": [{"type": "text", "text": text}], "isError": False}

    def tool(self, **kwargs):
        params = dict(request_id="job1", allowed=["out.txt"], call=self.call,
                      bind=lambda digest: self.files, audit=lambda key, value: self.audit.append(key))
        return PreparedDelivery(**(params | kwargs))

    def test_only_one_verified_delivery_under_concurrent_replay(self):
        client = self.tool()
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            results = list(pool.map(lambda _: client.call_tool("sky_run", {}), range(12)))
        self.assertFalse(any(x["isError"] for x in results))
        self.assertNotIn("untrusted", str(results))
        self.assertEqual(self.calls, [("sky", "sky_run", {}), ("project", "deliver_candidate", {}),
                                      ("project", "public_check", {})])
        self.assertEqual(self.audit, ["sky_run", "bind", "deliver_candidate", "public_check"])
        results[0]["content"].clear()
        self.assertEqual(client.call_tool("sky_run", {}), results[1])

    def test_denied_before_any_dispatch(self):
        client = self.tool()
        self.assertFalse(sky_run_tool()["inputSchema"]["additionalProperties"])
        for name, args in [("sky_status", {}), ("sky_run", {"task": "override"}), ("sky_run", None)]:
            self.assertTrue(client.call_tool(name, args)["isError"])
        for path in ["", "/tmp/file", "../file", "a/../b", "C:\\file", "a//b"]:
            with self.assertRaises(ValueError):
                self.tool(allowed=[path])
        self.assertFalse(self.calls)

    def test_no_delivery_of_an_unverified_or_unbound_candidate(self):
        base = self.receipts["sky_run"]
        for changes in [{"request_id": "wrong"}, {"candidate_receipt_sha256": "bad"}, {"applied": True},
                        {"source_changed_without_apply": True}, {"checks": []}, {"checks": [{"passed": 1}]},
                        {"state": "FAILED"}, {"candidate_revision": ""}, {"changed_file_count": True}]:
            self.receipts["sky_run"] = base | changes
            self.assertTrue(self.tool().call_tool("sky_run", {})["isError"])
        self.receipts["sky_run"] = base
        self.assertTrue(self.tool(bind=lambda _: {"other": "b"*64}).call_tool("sky_run", {})["isError"])
        self.assertTrue(self.tool(audit=lambda *_: 1/0).call_tool("sky_run", {})["isError"])
        self.assertTrue(all(call[0] == "sky" for call in self.calls))

    def assert_rejected_once(self, step, failures):
        original = self.receipts[step]
        for failure in failures:
            with self.subTest(step=step, failure=failure):
                self.receipts[step] = original | failure
                self.calls.clear()
                self.audit.clear()
                client = self.tool()
                first = client.call_tool("sky_run", {})
                self.assertTrue(first["isError"], first)
                self.assertEqual(json.loads(first["content"][0]["text"]), {"state": "FAILED", "step": step})
                self.assertEqual(self.calls[-1][1], step)
                self.assertEqual(self.audit[-1], step)
                calls, audit = self.calls.copy(), self.audit.copy()
                self.assertEqual(first, client.call_tool("sky_run", {}))
                self.assertEqual((self.calls, self.audit), (calls, audit))
        self.receipts[step] = original

    def test_failed_import_with_matching_receipt_stops_before_public_check(self):
        self.assert_rejected_once("deliver_candidate", [
            {"ok": False}, {"state": "FAILED"}, {"state": "CANCELLED"},
            {"success": False}, {"timed_out": True}, {"exit": 1}, {"ok": 1},
        ])

    def test_zero_exit_cannot_override_a_failed_or_interrupted_public_check(self):
        self.assert_rejected_once("public_check", [
            {"passed": False}, {"ok": False}, {"state": "FAILED"}, {"state": "TIMEOUT"},
            {"cancelled": True}, {"timed_out": True}, {"passed": 1}, {"state": "STAGED"},
        ])

    def test_explicit_success_is_compatible_with_minimal_receipts(self):
        self.receipts["deliver_candidate"].update(ok=True, state="STAGED", exit=0)
        self.receipts["public_check"].update(passed=True, state="PASSED", timed_out=False)
        self.assertFalse(self.tool().call_tool("sky_run", {})["isError"])

    def test_stop_on_mismatched_import_or_failed_check_and_never_repeat(self):
        for step, value in [("public_check", {}), ("public_check", {"exit": 3}), ("public_check", {"exit": False}),
                            ("public_check", '{"exit":2,"exit":0}'), ("deliver_candidate", {"receipt": ""}),
                            ("deliver_candidate", {"receipt": "f"*64, "changed_files": {}})]:
            self.receipts[step] = value
            client = self.tool()
            result = client.call_tool("sky_run", {})
            self.assertTrue(result["isError"])
            count = len(self.calls)
            self.assertEqual(self.calls[-1][1], step)
            self.assertEqual(result, client.call_tool("sky_run", {}))
            self.assertEqual(len(self.calls), count)


if __name__ == "__main__":
    unittest.main()
