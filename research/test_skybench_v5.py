"""Regression tests for the public cost comparison. No provider or grader access."""

import io
import json
import unittest
from contextlib import redirect_stdout
from decimal import Decimal
from pathlib import Path

from verify_skybench_v5 import verify


class SkybenchV5Tests(unittest.TestCase):
    def setUp(self):
        path = Path(__file__).with_name("skybench-v5.json")
        self.data = json.loads(path.read_text(encoding="utf-8"), parse_float=Decimal)
        self.repeat = self.data["series"]["v5_repeat"]

    def report(self):
        out = io.StringIO()
        with redirect_stdout(out):
            verify(self.data)
        return out.getvalue()

    def test_published_results_include_incomplete_series(self):
        result = self.report()
        self.assertIn("312/313 calls metered", result)
        self.assertIn("341/342 calls metered", result)
        self.assertEqual(result.count("known usage only"), 2)
        self.assertIn("44/49 accepted, 304/304 calls metered", result)
        self.assertIn("v4_9_2, usd savings per pass: 11.32%", result)
        self.assertIn("v4_9_2, no_cache savings per pass: -7.08%", result)
        self.assertIn("codex_clean, usd savings per pass: 63.11%", result)
        self.assertIn("codex_bloated, usd savings per pass: 66.54%", result)

    def test_changed_cache_count_invalidates_price(self):
        self.repeat["roles"]["parent"]["cached"] += 1
        with self.assertRaisesRegex(ValueError, "parent cost mismatch"):
            self.report()

    def test_unmetered_repeat_cannot_claim_savings(self):
        self.repeat["missing"] += 1
        with self.assertRaisesRegex(ValueError, "Incomplete usage"):
            self.report()

    def test_omitting_worker_invalidates_totals(self):
        del self.repeat["roles"]["worker"]
        with self.assertRaisesRegex(ValueError, "inconsistent call counts"):
            self.report()
