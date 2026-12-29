#!/usr/bin/env python3
"""Price paired Sky runs offline using reported cache hits and explicit USD rates."""
import argparse
from collections import defaultdict
from decimal import Decimal, InvalidOperation
import json
from pathlib import Path
import sys

FIELDS = ("input_tokens", "cached_input_tokens", "output_tokens")
PRICES = ("input", "cached", "output")
MILLION = Decimal(1_000_000)


def decimal(value):
    number = Decimal(str(value))
    if not number.is_finite() or number < 0:
        raise ValueError("Rates and seconds must be finite and nonnegative")
    return number


def native_pair(report):
    """Use the two parents and the single worker. combined_tokens overlaps them."""
    if report["schema"] != 1 or report["task"] != "value-assignment-exact-v1":
        raise ValueError("Unknown BENCHMARK.json schema or task")
    parent = report["codex_model_requested"]
    worker = report["worker_model_configured"]

    def row(usage, model, role):
        item = dict(usage or {})
        item.update(role=role, model=model)
        item.setdefault("state", "unknown")
        item.setdefault("usage_evidence", "unknown")
        return item

    result = {"suite": report["task"], "id": "native"}
    for side, key in (("solo", "codex"), ("sky", "codex_sky")):
        arm = report[key]
        entries = [row(arm.get("usage"), parent, "parent")]
        if side == "sky":
            entries.append(row(arm.get("worker_usage"), worker, "worker"))
        result[side] = dict(accepted=arm["accepted"], seconds=arm["seconds"], usage=entries)
    return result


def charge(row, rate):
    """Return no price if any of the three billable categories is unknown."""
    counts = [row.get(k) for k in FIELDS]
    for count in counts:
        if count is not None and (type(count) is not int or count < 0):
            raise ValueError("Token counts must be nonnegative integers or null")
    total, cached, output = counts
    if total is not None and cached is not None and cached > total:
        raise ValueError("Cached input exceeds total input")
    if (row.get("state", "complete") != "complete" or row.get("usage_evidence", "reported") != "reported"
            or row.get("estimated") or row.get("estimated_attempts")):
        return None, "incomplete or estimated usage"
    missing = ("unmetered_calls", "unknown_usage_attempts", "inconsistent_cache_attempts", "unknown_cache")
    if any(row.get(k) for k in missing):
        return None, "unmetered requests or missing cache coverage"
    if None in counts:
        return None, "missing " + ", ".join(k for k in FIELDS if row.get(k) is None)
    if "usage_counts" in row:
        n = row["observed_attempts"]
        if type(n) is not int or n <= 0 or any(row["usage_counts"].get(k) != n for k in FIELDS):
            return None, "partial counter coverage"
    known = row.get("known_tokens")
    known = known if isinstance(known, dict) else {}
    writes = ("cache_write_tokens", "cache_write_30m_tokens", "cache_write_12h_tokens")
    if any(row.get(k) or known.get(k) for k in writes):
        return None, "cache writes need a provider-specific rate"
    if not rate or any(rate.get(k) is None for k in PRICES):
        return None, "missing model rates"
    ir, cr, out = (decimal(rate[k]) for k in PRICES)
    return ((total - cached) * ir + cached * cr + output * out) / MILLION, None


def sum_known(items):
    items = list(items)
    return None if None in items else sum(items)


def percent(numerator, denominator):
    if numerator is None or not denominator:
        return None
    return round(100 * Decimal(numerator) / denominator, 4)


def summarize(pairs, side, rates):
    groups = defaultdict(list)
    accepted = 0
    seconds = Decimal(0)
    problems = []
    for pair in pairs:
        attempt = pair[side]
        if type(attempt["accepted"]) is not bool:
            raise ValueError("accepted must be true or false")
        accepted += int(attempt["accepted"])
        seconds += decimal(attempt["seconds"])
        if attempt.get("unmetered_calls") or attempt.get("unknown_cache"):
            problems.append(f"{pair['id']}: requests without complete usage")
        roles = set()
        for row in attempt["usage"]:
            role, model = row["role"], row["model"]
            if role not in ("parent", "worker") or (side == "solo" and role == "worker"):
                raise ValueError("Expected a solo parent or a Sky parent/worker")
            roles.add(role)
            price, reason = charge(row, rates.get(model))
            if reason:
                problems.append(f"{pair['id']} {role} {model}: {reason}")
            groups[role, model].append((row, price))
        if "parent" not in roles or (side == "sky" and "worker" not in roles):
            problems.append(f"{pair['id']}: missing parent or worker record")
    by_model = []
    for (role, model), entries in sorted(groups.items()):
        counters = {field: sum_known(row.get(field) for row, _ in entries) for field in FIELDS}
        total, cached = counters["input_tokens"], counters["cached_input_tokens"]
        by_model.append(dict(role=role, model=model, **counters, cache_hit_pct=percent(cached, total),
                             usd_per_million=rates.get(model),
                             estimated_usd=sum_known(price for _, price in entries)))
    total = None if problems else sum(entry["estimated_usd"] for entry in by_model)
    per_pass = total / accepted if total is not None and accepted else None
    return dict(accepted=accepted, attempts=len(pairs), seconds=seconds, by_model=by_model,
                estimated_usd=total, usd_per_pass=per_pass, missing=problems)


def compare(data, rates=None):
    if "pairs" in data:
        pairs = data["pairs"]
        if rates is None:
            rates = data.get("rates_per_million")
    else:
        pairs = [native_pair(data)]
    if not pairs:
        raise ValueError("No paired runs")
    suites = defaultdict(dict)
    for pair in pairs:
        suite, key = pair["suite"], pair["id"]
        if key in suites[suite]:
            raise ValueError(f"Duplicate pair in {suite}: {key}")
        suites[suite][key] = pair
    result = {}
    for suite, rows in suites.items():
        solo, sky = (summarize(rows.values(), side, rates or {}) for side in ("solo", "sky"))
        baseline, team = solo["estimated_usd"], sky["estimated_usd"]
        delta = baseline - team if None not in (baseline, team) else None
        result[suite] = dict(solo=solo, sky=sky, saved_usd=delta, savings_pct=percent(delta, baseline))
    return result


def markdown(result):
    """Make a copyable table without treating report labels as Markdown."""
    def label(value):
        return "".join(c if c.isalnum() or c in " .-/_" else f"&#{ord(c)};"
                       for c in " ".join(str(value).split()))

    def number(value, suffix=""):
        if value is None:
            return "—"
        return (format(value.normalize(), "f") if isinstance(value, Decimal) else str(value)) + suffix

    lines = []
    for suite, group in result.items():
        lines += [f"### {label(suite)}", "",
                  "| Run | Passed | Seconds | Estimated API USD | USD per pass |",
                  "| --- | ---: | ---: | ---: | ---: |"]
        sides = (("Solo", group["solo"]), ("Sky", group["sky"]))
        for name, arm in sides:
            unit = arm["usd_per_pass"]
            lines.append(f"| {name} | {arm['accepted']}/{arm['attempts']} | {arm['seconds']} | "
                         f"{number(arm['estimated_usd'])} | {format(unit, '.9g') if unit is not None else '—'} |")
        lines += ["", f"**Savings** {number(group['saved_usd'])} USD ({number(group['savings_pct'], '%')})", "",
                  "| Run | Role | Model | Cached / input | Cache hit | Output | USD per 1M (input / cached / output) | Estimated API USD |",
                  "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |"]
        for name, arm in sides:
            for entry in arm["by_model"]:
                rates = entry["usd_per_million"] or {}
                prices = " / ".join(number(decimal(rates[k])) if rates.get(k) is not None else "—" for k in PRICES)
                lines.append(f"| {name} | {entry['role']} | {label(entry['model'])} | "
                             f"{number(entry['cached_input_tokens'])} / {number(entry['input_tokens'])} | "
                             f"{number(entry['cache_hit_pct'], '%')} | {number(entry['output_tokens'])} | "
                             f"{prices} | {number(entry['estimated_usd'])} |")
        lines.append("")
        for name, arm in sides:
            lines.extend(f"- {name} · {label(problem)}" for problem in arm["missing"])
        if group["solo"]["accepted"] != group["sky"]["accepted"]:
            lines.append("**Pass counts differ.** Check the failed cases before comparing quality.")
        lines.append("")
    return "\n".join(lines).rstrip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path, help="BENCHMARK.json or a document with paired measurements")
    parser.add_argument("--rates", type=Path, help="JSON model to input, cached and output USD per million")
    parser.add_argument("--markdown", action="store_true", help="Print comparison tables instead of JSON")
    args = parser.parse_args()
    try:
        def read(path):
            return json.loads(path.read_text(encoding="utf-8-sig"), parse_float=Decimal)
        result = compare(read(args.report), read(args.rates) if args.rates else None)
        output = markdown(result) if args.markdown else json.dumps(
            result, indent=2, ensure_ascii=False, default=lambda d: format(d, "f"))
    except (OSError, InvalidOperation, ValueError, KeyError, TypeError, AttributeError) as error:
        parser.error(str(error))
    print(output)
    if any(s[side]["missing"] for s in result.values() for side in ("solo", "sky")):
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
