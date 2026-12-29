"""Offline accounting regressions for Sky receipts and paired benchmarks."""
from copy import deepcopy
from decimal import Decimal as D
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from sky_costs import FIELDS, compare, markdown, native_pair

ROOT = Path(__file__).resolve().parents[1]
RATES = {"main": dict(input="8", cached="0.4", output="40"),
         "mini": dict(input="0.1", cached="0.01", output="0.5")}


def receipt():
    def usage(total, cached, output):
        return dict(state="complete", usage_evidence="reported", input_tokens=total,
                    cached_input_tokens=cached, output_tokens=output, reasoning_tokens=1)
    worker = usage(100, 50, 20)
    worker.update(observed_attempts=2, usage_counts=dict.fromkeys(FIELDS, 2))
    return dict(schema=1, task="value-assignment-exact-v1", codex_model_requested="main",
                worker_model_configured="mini",
                codex=dict(accepted=True, seconds=10, usage=usage(100, 40, 10)),
                codex_sky=dict(accepted=True, seconds=20, usage=usage(100, 80, 2),
                               worker_usage=worker, combined_tokens={"input_tokens": 200}))


def price(data, rates=RATES):
    return next(iter(compare(data, rates).values()))


class Prices(unittest.TestCase):
    def test_paired_estimate_markers_override_implicit_or_explicit_reported_usage(self):
        for label in (None, "reported"):
            for marker in (dict(estimated=True), dict(estimated_attempts=1)):
                with self.subTest(label=label, marker=marker):
                    pair = native_pair(receipt())
                    worker = pair["sky"]["usage"][1]
                    if label is None:
                        worker.pop("usage_evidence")
                    worker.update(estimated=False, estimated_attempts=0)
                    self.assertIsNotNone(price({"pairs": [pair]})["saved_usd"])
                    worker.update(marker)
                    result = price({"pairs": [pair]})
                    self.assertIsNone(result["saved_usd"])
                    self.assertIsNone(result["sky"]["estimated_usd"])
                    self.assertTrue(result["sky"]["missing"])

    def test_native_inclusive_input_and_reasoning(self):
        result = price(receipt())
        self.assertEqual(result["solo"]["estimated_usd"], D(".000896"))
        self.assertEqual(result["sky"]["estimated_usd"], D(".0002875"))
        self.assertEqual(result["saved_usd"], D(".0006085"))
        self.assertEqual(result["sky"]["by_model"][1]["cache_hit_pct"], 50)
        self.assertEqual(result["sky"]["by_model"][0]["estimated_usd"], D(".000272"))

    def test_failed_attempts_and_multiple_workers_count(self):
        first = native_pair(receipt())
        second = deepcopy(first)
        second["id"] = "repeat"
        second["sky"]["accepted"] = False
        second["sky"]["usage"].append(dict(second["sky"]["usage"][1]))
        result = price({"pairs": [first, second]})["sky"]
        self.assertEqual(result["estimated_usd"], D(".0005905"))
        self.assertEqual(result["usd_per_pass"], D(".0005905"))
        self.assertEqual((result["accepted"], result["attempts"], result["seconds"]), (1, 2, 40))

    def test_incomplete_worker_or_parent_blocks_percentage(self):
        for change in (dict(cached_input_tokens=None), dict(usage_evidence="mixed"),
                       dict(state="partial"), dict(usage_evidence="estimated"),
                       dict(cache_write_tokens=42), dict(unknown_usage_attempts=1),
                       dict(usage_counts=dict.fromkeys(FIELDS, 1))):
            data = receipt()
            data["codex_sky"]["worker_usage"].update(change)
            result = price(data)
            self.assertIsNone(result["savings_pct"])
            self.assertTrue(result["sky"]["missing"])
        data = receipt()
        data["codex_sky"]["worker_usage"] = None
        self.assertIsNone(price(data)["sky"]["estimated_usd"])
        data["codex"]["usage"].pop("usage_evidence")
        self.assertIsNone(price(data)["solo"]["estimated_usd"])

    def test_partial_cache_write_coverage_and_controls(self):
        fields = ("cache_write_tokens", "cache_write_30m_tokens", "cache_write_12h_tokens")
        for field in fields:
            for change in (
                {field: None, "known_tokens": {field: 1}},
                {field: 42, "known_tokens": {}},
            ):
                data = receipt()
                worker = data["codex_sky"]["worker_usage"]
                worker["usage_counts"][field] = 1
                worker.update(change)
                result = price(data)
                self.assertIsNone(result["sky"]["estimated_usd"])
                self.assertTrue(any("cache writes need a provider-specific rate" in problem
                                    for problem in result["sky"]["missing"]))
            for change in (
                {field: 0, "known_tokens": {}},
                {field: None, "known_tokens": {field: 0}},
                {field: None, "known_tokens": {}},
                {"known_tokens": None},
            ):
                data = receipt()
                worker = data["codex_sky"]["worker_usage"]
                worker.update(change)
                result = price(data)
                self.assertEqual(result["sky"]["estimated_usd"], D(".0002875"))
                self.assertEqual(result["sky"]["missing"], [])

    def test_missing_model_rate_or_zero_baseline(self):
        self.assertIsNone(price(receipt(), {"main": RATES["main"]})["savings_pct"])
        data = receipt()
        data["codex"]["accepted"] = False
        data["codex"]["usage"].update(dict.fromkeys(FIELDS, 0))
        result = price(data)
        self.assertIsNone(result["savings_pct"])
        self.assertIsNone(result["solo"]["usd_per_pass"])
        self.assertLess(result["saved_usd"], 0)

    def test_bad_counts_duplicate_pairs_and_missing_worker(self):
        for num in (101, -1, True, 1.5):
            data = receipt()
            data["codex"]["usage"]["cached_input_tokens"] = num
            with self.assertRaises(ValueError):
                price(data)
        pair = native_pair(receipt())
        with self.assertRaises(ValueError):
            price({"pairs": [pair, pair]})
        pair["sky"]["usage"].pop()
        self.assertIsNone(price({"pairs": [pair]})["savings_pct"])

    def test_cli_rates_are_explicit(self):
        with tempfile.TemporaryDirectory() as tmp:
            report = Path(tmp) / "BENCHMARK.json"
            rates = Path(tmp) / "rates.json"
            report.write_text(json.dumps(receipt()))
            rates.write_text(json.dumps(RATES))
            cmd = [sys.executable, "-B", ROOT / "scripts/sky_costs.py", report]
            no_prices = subprocess.run(cmd, capture_output=True, check=False)
            self.assertEqual(no_prices.returncode, 2)
            self.assertIsNone(json.loads(no_prices.stdout)[receipt()["task"]]["savings_pct"])
            priced = json.loads(subprocess.check_output([*cmd, "--rates", rates]))
            self.assertEqual(D(priced[receipt()["task"]]["saved_usd"]), D(".0006085"))
            output = subprocess.check_output([*cmd, "--rates", rates, "--markdown"], encoding="utf-8")
            self.assertIn("**Savings** 0.0006085 USD (67.9129%)", output)
            self.assertIn("| Sky | worker | mini | 50 / 100 | 50% | 20 | 0.1 / 0.01 / 0.5 | 0.0000155 |", output)
            missing = subprocess.run([*cmd, "--markdown"], capture_output=True, encoding="utf-8")
            self.assertEqual(missing.returncode, 2)
            self.assertIn("missing model rates", missing.stdout)
            self.assertIn("**Savings** — USD (—)", missing.stdout)

    def test_table_preserves_cost_increases_and_warns_on_mismatched_results(self):
        data = receipt()
        data["codex_sky"]["accepted"] = False
        data["codex_sky"]["usage"]["output_tokens"] = 20
        output = markdown(compare(data, RATES))
        self.assertIn("| Sky | 0/1 | 20 | 0.0010075 | — |", output)
        self.assertIn("**Savings** -0.0001115 USD (-12.4442%)", output)
        self.assertIn("Pass counts differ", output)

    def test_table_labels_cannot_add_links_rows_or_tags(self):
        data = receipt()
        name = "mini|new\n![image](https://example.org/a)"
        data["worker_model_configured"] = name
        pair = native_pair(data)
        pair["suite"] = "<img src=x>"
        output = markdown(compare({"pairs": [pair]}, {**RATES, name: RATES["mini"]}))
        self.assertNotIn("<img", output)
        self.assertNotIn("![image]", output)
        line, = [s for s in output.splitlines() if "| worker |" in s]
        self.assertEqual(line.count("|"), 9)
        self.assertIn("0.0000155", line)

    def test_rc4_totals_and_cache_sensitivity(self):
        data = json.loads((ROOT / "research/sky-5.0.8-rc4.json").read_text())
        result = compare(data)
        expected = {"main": (48, "1.83583720", ".46917732", "74.4434"),
                    "fast": (11, ".4718824", ".10801538", "77.1097"),
                    "click": (10, ".468274", ".45328156", "3.2016")}
        for suite, (n, solo, sky, saving) in expected.items():
            group = result[suite]
            for side, cost in (("solo", solo), ("sky", sky)):
                self.assertEqual(group[side]["estimated_usd"], D(cost))
                self.assertEqual(group[side]["accepted"], n)
                self.assertEqual(group[side]["attempts"], n)
            self.assertEqual(group["savings_pct"], D(saving))
        self.assertEqual(sum(r["observed_attempts"] for p in data["pairs"]
                             for a in ("solo", "sky") for r in p[a]["usage"]), 615)
        extras = [p for p in data["pairs"] if p["suite"] == "click" and "additional_accepted" in p["sky"]]
        self.assertEqual(len(extras), 2)
        self.assertEqual([sum(p[a]["additional_accepted"] for p in extras) for a in ("solo", "sky")], [2, 1])
        for pair in data["pairs"]:
            if pair["suite"] != "main":
                continue
            one = price({"pairs": [pair]}, data["rates_per_million"])
            self.assertGreaterEqual(one["savings_pct"], 50)
            hits = [pair[a]["first_cached_input_tokens"] for a in ("solo", "sky")]
            for a, first in zip(("solo", "sky"), hits):
                parent = pair[a]["usage"][0]
                self.assertEqual(parent["role"], "parent")
                parent["cached_input_tokens"] -= first - min(hits)
        self.assertEqual(compare(data)["main"]["savings_pct"], D("72.6827"))
        for rate in data["rates_per_million"].values():
            rate["cached"] = rate["input"]
        self.assertEqual(compare(data)["main"]["savings_pct"], D("54.4130"))


if __name__ == "__main__":
    unittest.main()
