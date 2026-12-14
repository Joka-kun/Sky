"""Reprice the published Skybench v5 totals without model or network access."""

import json
from decimal import Decimal
from pathlib import Path


def price(role, rate, *, no_cache=False):
    tokens = role["input"]
    cached = 0 if no_cache else role["cached"]
    written = 0 if no_cache else role["written"]
    fresh = tokens - cached - written
    if min(fresh, cached, written, role["output"]) < 0:
        raise ValueError("Invalid input or output token counts")
    return (
        fresh * rate["fresh"]
        + cached * rate["cached"]
        + written * rate["cache_write_30m"]
        + role["output"] * rate["output"]
    ) / Decimal(1_000_000)


def verify(data):
    rates = data["usd_per_million"]
    rows = data["series"]
    n = data["graded_per_series"]
    for name, row in rows.items():
        roles = row["roles"]
        if not (0 < row["accepted"] <= n <= row["attempts"]):
            raise ValueError(f"{name} has inconsistent run counts")
        if sum(role["calls"] for role in roles.values()) != row["calls"]:
            raise ValueError(f"{name} has inconsistent call counts")
        if not 0 <= row["missing"] < row["calls"]:
            raise ValueError(f"{name} has inconsistent usage coverage")
        for key, role in roles.items():
            if price(role, rates[key]) != role["usd"]:
                raise ValueError(f"{name} {key} cost mismatch")
        for field in ("usd", "no_cache"):
            total = sum(price(v, rates[k], no_cache=field == "no_cache") for k, v in roles.items())
            if total != row[field]:
                raise ValueError(f"{name} {field} cost mismatch")
        coverage = f'{row["calls"] - row["missing"]}/{row["calls"]}'
        note = " (known usage only)" if row["missing"] else ""
        print(f'{name}: {row["accepted"]}/{n} accepted, {coverage} calls metered, '
              f'${row["usd"]:.8f} total, ${row["usd"] / row["accepted"]:.6f} per pass{note}')

    repeat = rows["v5_repeat"]
    for field in ("usd", "no_cache"):
        for name in ("v4_9_2", "codex_clean", "codex_bloated", "v5_withdrawn"):
            ref = rows[name]
            if repeat["missing"] or ref["missing"]:
                raise ValueError("Incomplete usage in the repeat comparison")
            saving = 1 - (repeat[field] / repeat["accepted"]) / (ref[field] / ref["accepted"])
            print(f"Repeat vs {name}, {field} savings per pass: {saving:.2%}")


if __name__ == "__main__":
    path = Path(__file__).with_name("skybench-v5.json")
    verify(json.loads(path.read_text(encoding="utf-8"), parse_float=Decimal))
