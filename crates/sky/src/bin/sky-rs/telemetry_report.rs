// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Offline rollup. Automatic reports require a per-run ticket. Local reports do not.
use super::util::{get_str, n, obj, reject_symlink_components, s};
use super::{Opts, live_log, valid_run_id};
use sky::json::{JsonValue as Value, parse_control};
use sky::native_fs::Root;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const DAY_MS: u64 = 86_400_000;
const LIMIT: u64 = 1_000_000;
const LOG_LIMIT: usize = 100;
pub(super) const MAX_UPLOAD_BYTES: usize = 32_768;
const ERRORS: &[&str] = &[
    "CANDIDATE_INVALIDATED",
    "CHECK_BACKEND_FAILED",
    "CHECK_EXECUTABLE_MISSING",
    "CHECK_TIMEOUT",
    "CONTEXT_LIMIT",
    "DEADLINE_EXCEEDED",
    "INCOMPLETE_SUBMISSION",
    "INTEGRITY_ERROR",
    "MODEL_HTTP_ERROR",
    "MODEL_AUTH_ERROR",
    "MODEL_RATE_LIMITED",
    "MODEL_PROVIDER_UNAVAILABLE",
    "HTTP_400",
    "HTTP_401",
    "HTTP_403",
    "HTTP_404",
    "HTTP_408",
    "HTTP_413",
    "HTTP_422",
    "HTTP_429",
    "HTTP_500",
    "HTTP_502",
    "HTTP_503",
    "HTTP_504",
    "NO_READ_PROGRESS",
    "OUTPUT_LIMIT",
    "PATCH_NOT_UNIQUE",
    "PROTOCOL_ERROR",
    "SOURCE_CHANGED",
    "TIMEOUT",
    "TOOL_BUDGET_EXCEEDED",
    "TOOL_FAILED",
    "TURN_BUDGET_EXCEEDED",
];
const SOURCES: &[&str] = &["mcp_client", "server_shutdown"];

type Counts = BTreeMap<&'static str, u64>;

fn failure_code<'a>(result: &'a Value, status: &str) -> Option<&'a str> {
    if status == "INCOMPLETE_SUBMISSION" {
        return Some("INCOMPLETE_SUBMISSION");
    }
    let code = get_str(result, "error_code")?;
    // The local receipt keeps the precise code. The v1 relay accepts
    // a closed set of aggregate error categories.
    if code == sky::model_loop::NATIVE_SUBPROCESS_DENIED {
        return Some("CHECK_BACKEND_FAILED");
    }
    if code == sky::model_loop::NO_VERIFY_PROGRESS {
        return Some("TOOL_FAILED");
    }
    if matches!(
        code,
        "MODEL_HTTP_ERROR"
            | "MODEL_AUTH_ERROR"
            | "MODEL_RATE_LIMITED"
            | "MODEL_PROVIDER_UNAVAILABLE"
    ) {
        let http = result
            .get("worker_telemetry")
            .and_then(|v| v.get("diagnostic"))
            .and_then(|v| number(v, "http_status"));
        if let Some(http) = http {
            let key = format!("HTTP_{http}");
            if let Some(found) = ERRORS.iter().find(|candidate| **candidate == key) {
                return Some(found);
            }
        }
    }
    Some(code)
}

fn increment(
    map: &mut Counts,
    raw: Option<&str>,
    codes: &'static [&'static str],
    fallback: &'static str,
) -> &'static str {
    let key = codes
        .iter()
        .copied()
        .find(|code| Some(*code) == raw)
        .unwrap_or(fallback);
    *map.entry(key).or_default() += 1;
    key
}

fn counts(map: Counts) -> Value {
    Value::Object(
        map.into_iter()
            .map(|(key, value)| (key.to_owned(), n(value)))
            .collect(),
    )
}

fn version(result: &Value) -> &str {
    get_str(result, "version")
        .and_then(|v| v.strip_prefix("0.1.0-beta."))
        .filter(|v| {
            v.split('.').count() == 3
                && v.split('.').all(|part| {
                    (1..=3).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_digit())
                })
        })
        .unwrap_or("other")
}

#[derive(Clone, Default)]
struct Daily {
    done: u64,
    failed: u64,
    timeout: u64,
    cancelled: u64,
    handoff: u64,
    handoff_reasons: Counts,
    errors: Counts,
    failure_stats: Option<Value>,
    cancel_sources: Counts,
    timed: u64,
    elapsed_ms: u64,
    attempts_known: u64,
    attempts: u64,
    metered: u64,
    input: u64,
    output: u64,
    cache_known: u64,
    cache_input: u64,
    cached: u64,
    cache_requests: u64,
    cache_hits: u64,
    logs: Vec<Value>,
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key)?.as_u64()
}

impl Daily {
    fn usage(&mut self, usage: &Value) {
        let Some(attempts) = number(usage, "observed_attempts").filter(|n| *n <= LIMIT) else {
            return;
        };
        self.attempts_known += 1;
        self.attempts += attempts;
        // A complete input/output pair does not imply cache coverage. Never add
        // partial known_tokens to the same run's totals or price absent counters.
        let Some(coverage) = usage.get("usage_counts") else {
            return;
        };
        let covered = |key| number(coverage, key) == Some(attempts);
        if attempts == 0
            || get_str(usage, "state") != Some("complete")
            || get_str(usage, "usage_evidence") != Some("reported")
            || number(usage, "reported_attempts") != Some(attempts)
            || number(usage, "estimated_attempts") != Some(0)
            || number(usage, "unknown_usage_attempts") != Some(0)
            || !covered("input_tokens")
            || !covered("output_tokens")
        {
            return;
        }
        let (Some(input), Some(output)) = (
            number(usage, "input_tokens"),
            number(usage, "output_tokens"),
        ) else {
            return;
        };
        if input > 1_000_000_000 || output > 1_000_000_000 {
            return;
        }
        self.metered += 1;
        self.input += input;
        self.output += output;
        if let Some(cached) = number(usage, "cached_input_tokens")
            && cached <= input
            && covered("cached_input_tokens")
            && number(usage, "inconsistent_cache_attempts").unwrap_or(0) == 0
        {
            self.cache_known += 1;
            self.cache_input += input;
            self.cached += cached;
        }
    }

    fn record(&mut self, result: &Value, status: &str) -> (&'static str, Option<u64>) {
        let code = match status {
            "DONE" => {
                self.done += 1;
                "OK"
            }
            "FAILED" | "INCOMPLETE_SUBMISSION" | "TIMEOUT" => {
                if status != "TIMEOUT" {
                    self.failed += 1
                } else {
                    self.timeout += 1
                }
                increment(
                    &mut self.errors,
                    failure_code(result, status),
                    ERRORS,
                    "OTHER",
                )
            }
            "CANCELLED" => {
                self.cancelled += 1;
                increment(
                    &mut self.cancel_sources,
                    get_str(result, "cancel_source"),
                    SOURCES,
                    "unknown",
                )
            }
            "NEEDS_CONTEXT" | "BLOCKED" => {
                self.handoff += 1;
                let reason = if status == "BLOCKED" {
                    "BLOCKED"
                } else {
                    "NEEDS_CONTEXT"
                };
                *self.handoff_reasons.entry(reason).or_default() += 1;
                reason
            }
            _ => unreachable!(),
        };
        let elapsed = result
            .get("seconds")
            .and_then(Value::as_f64)
            .filter(|seconds| (0.0..=2_592_000.0).contains(seconds))
            .map(|seconds| (seconds * 1000.0).round() as u64);
        if let Some(ms) = elapsed {
            self.timed += 1;
            self.elapsed_ms += ms;
        }
        if let Some(usage) = result.get("usage") {
            self.usage(usage);
        }
        (code, elapsed)
    }

    fn json(self, day: u64, release: String) -> Value {
        let mut fields = vec![
            ("day", n(day)),
            ("version", s(release)),
            ("done", n(self.done)),
            ("failed", n(self.failed)),
            ("timeout", n(self.timeout)),
            ("cancelled", n(self.cancelled)),
            ("handoff", n(self.handoff)),
            ("handoff_reasons", counts(self.handoff_reasons)),
            ("errors", counts(self.errors)),
            ("cancel_sources", counts(self.cancel_sources)),
            ("timed", n(self.timed)),
            ("elapsed_ms", n(self.elapsed_ms)),
            ("attempts_known", n(self.attempts_known)),
            ("attempts", n(self.attempts)),
            ("metered", n(self.metered)),
            ("input", n(self.input)),
            ("output", n(self.output)),
            ("cache_known", n(self.cache_known)),
            ("cache_input", n(self.cache_input)),
            ("cached", n(self.cached)),
            ("cache_requests", n(self.cache_requests)),
            ("cache_hits", n(self.cache_hits)),
            ("logs", Value::Array(self.logs)),
        ];
        if let Some(stats) = self.failure_stats {
            fields.push(("failure_stats", stats));
        }
        obj(fields)
    }
}

// Request hit rate cannot be reconstructed from total cached tokens. Reconcile
// the event sequence against the receipt before including this run's attempts.
fn request_hits(root: &Root, id: &str, usage: &Value, start: u64) -> Option<(u64, u64)> {
    let data = root.read(&format!("{id}/events.jsonl"), 1_048_576).ok()??;
    if !data.bytes.ends_with(b"\n") {
        return None;
    }
    let mut totals = [0u64; 3];
    let mut hits = 0;
    let mut requests = 0;
    for (index, line) in std::str::from_utf8(&data.bytes).ok()?.lines().enumerate() {
        let row = parse_control(line).ok()?;
        if index == 0
            && (get_str(&row, "event") != Some("run_start") || number(&row, "ts_ms") != Some(start))
        {
            return None;
        }
        if get_str(&row, "event") != Some("model_response") {
            continue;
        }
        let info = sky::usage::Counts::from_provider(row.get("usage")?);
        if info.evidence() != "reported" {
            return None;
        }
        let cached = info.cached?;
        for (sum, count) in totals.iter_mut().zip([info.input?, info.output?, cached]) {
            *sum = sum.checked_add(count)?;
        }
        requests += 1;
        hits += u64::from(cached > 0);
    }
    let matched = requests == number(usage, "observed_attempts")?
        && totals
            == [
                number(usage, "input_tokens")?,
                number(usage, "output_tokens")?,
                number(usage, "cached_input_tokens")?,
            ];
    matched.then_some((requests, hits))
}

fn start_ms(path: &Path, secret: Option<&str>, id: &str) -> Option<u64> {
    reject_symlink_components(&path.join("events.jsonl")).ok()?;
    let (row, _) = live_log::first_event(path)?;
    if get_str(&row, "event") != Some("run_start") {
        return None;
    }
    if let Some(secret) = secret
        && get_str(&row, "usage_ticket") != Some(super::telemetry::ticket(secret, id).as_str())
    {
        return None;
    }
    number(&row, "ts_ms")
}

// Some 4.9.2 success receipts lack "status". Only a complete, matching
// journal can disambiguate them. Never infer eligibility for an upload.
fn legacy_success(root: &Root, id: &str, start: u64) -> Option<()> {
    let data = root.read(&format!("{id}/events.jsonl"), 1_048_576).ok()??;
    if !data.bytes.ends_with(b"\n") {
        return None;
    }
    let mut lines = std::str::from_utf8(&data.bytes).ok()?.lines();
    let first = parse_control(lines.next()?).ok()?;
    if number(&first, "schema") != Some(1)
        || get_str(&first, "event") != Some("run_start")
        || number(&first, "ts_ms") != Some(start)
    {
        return None;
    }
    let last = parse_control(lines.next_back()?).ok()?;
    if number(&last, "schema") != Some(1)
        || get_str(&last, "event") != Some("run_done")
        || number(&last, "ts_ms")? < start
        || get_str(&last, "status") != Some("DONE")
        || !last.get("ok")?.as_bool()?
        || !last.get("submitted")?.as_bool()?
        || !matches!(last.get("error_code"), None | Some(Value::Null))
    {
        return None;
    }
    for line in lines {
        let row = parse_control(line).ok()?;
        if number(&row, "schema") != Some(1)
            || matches!(get_str(&row, "event")?, "run_start" | "run_done")
        {
            return None;
        }
    }
    Some(())
}

fn load(root: &Root, id: &str, local_start: Option<u64>) -> Option<(Value, &'static str)> {
    let data = root.read(&format!("{id}/RESULT.json"), 1_048_576).ok()??;
    let result = parse_control(std::str::from_utf8(&data.bytes).ok()?).ok()?;
    if get_str(&result, "run_id") != Some(id) {
        return None;
    }
    if result.get("status").is_none()
        && get_str(&result, "version") == Some("0.1.0-beta.4.9.2")
        && result.get("ok")?.as_bool()?
        && result.get("submitted")?.as_bool()?
        && matches!(result.get("error_code"), None | Some(Value::Null))
        && matches!(result.get("error"), None | Some(Value::Null))
    {
        legacy_success(root, id, local_start?)?;
        return Some((result, "DONE"));
    }
    let status = match (get_str(&result, "status")?, result.get("ok")?.as_bool()?) {
        ("DONE", true) => "DONE",
        ("FAILED", false) => "FAILED",
        ("TIMEOUT", false) => "TIMEOUT",
        ("CANCELLED", false) => "CANCELLED",
        ("BLOCKED", false) => "BLOCKED",
        ("NEEDS_CONTEXT", false) => "NEEDS_CONTEXT",
        ("INCOMPLETE_SUBMISSION", false) => "INCOMPLETE_SUBMISSION",
        _ => return None,
    };
    Some((result, status))
}

// A missing observation is distinct from an explicit zero.
#[derive(Default)]
struct Attempts {
    zero: u64,
    positive: u64,
    unknown: u64,
}

impl Attempts {
    fn add(&mut self, result: &Value) {
        match result
            .get("usage")
            .and_then(|u| number(u, "observed_attempts"))
        {
            Some(0) => self.zero += 1,
            Some(1..=LIMIT) => self.positive += 1,
            _ => self.unknown += 1,
        }
    }

    fn json(self) -> Value {
        obj(vec![
            ("runs", n(self.zero + self.positive + self.unknown)),
            ("zero_attempts", n(self.zero)),
            ("with_attempts", n(self.positive)),
            ("unknown_attempts", n(self.unknown)),
        ])
    }
}

#[derive(Default)]
struct Diagnostics {
    all: Attempts,
    errors: BTreeMap<&'static str, Attempts>,
    details: Counts,
}

impl Diagnostics {
    fn record(&mut self, result: &Value, status: &str, code: &'static str) {
        self.all.add(result);
        if !matches!(status, "FAILED" | "INCOMPLETE_SUBMISSION" | "TIMEOUT") {
            return;
        }
        self.errors.entry(code).or_default().add(result);
        // A detail is a subset of its category. Never copy backend strings.
        let detail = match (
            code,
            get_str(result, "error_code"),
            get_str(result, "error"),
        ) {
            ("CHECK_BACKEND_FAILED", Some(sky::model_loop::NATIVE_SUBPROCESS_DENIED), _) => {
                "NATIVE_SUBPROCESS_DENIED"
            }
            ("TOOL_FAILED", Some(sky::model_loop::NO_VERIFY_PROGRESS), _) => "NO_VERIFY_PROGRESS",
            (
                "CHECK_BACKEND_FAILED",
                _,
                Some("Cannot connect to the configured OCI engine" | "OCI socket unavailable"),
            ) => "OCI_UNAVAILABLE",
            ("CHECK_BACKEND_FAILED", _, Some("Image not installed")) => "CHECK_IMAGE_MISSING",
            _ => return,
        };
        *self.details.entry(detail).or_default() += 1;
    }

    fn failure_stats(self) -> Value {
        let phase = |count: fn(&Attempts) -> u64| {
            counts(
                self.errors
                    .iter()
                    .filter_map(|(&code, attempts)| {
                        let value = count(attempts);
                        (value > 0).then_some((code, value))
                    })
                    .collect(),
            )
        };
        obj(vec![
            ("zero", phase(|a| a.zero)),
            ("positive", phase(|a| a.positive)),
            ("unknown", phase(|a| a.unknown)),
            ("details", counts(self.details)),
        ])
    }

    fn json(self, days: u64, today: u64, groups: impl Iterator<Item = Daily>) -> Value {
        let mut totals = Daily::default();
        for row in groups {
            totals.done += row.done;
            totals.failed += row.failed;
            totals.timeout += row.timeout;
            totals.cancelled += row.cancelled;
            totals.handoff += row.handoff;
            totals.metered += row.metered;
            totals.cache_known += row.cache_known;
        }
        obj(vec![
            ("local_only", Value::Bool(true)),
            ("days", n(days)),
            ("through_day", n(today)),
            ("all", self.all.json()),
            ("done", n(totals.done)),
            ("failed", n(totals.failed)),
            ("timeout", n(totals.timeout)),
            ("cancelled", n(totals.cancelled)),
            ("handoff", n(totals.handoff)),
            ("metered_runs", n(totals.metered)),
            ("cache_known_runs", n(totals.cache_known)),
            ("details", counts(self.details)),
            (
                "errors",
                Value::Object(
                    self.errors
                        .into_iter()
                        .map(|(code, count)| (code.to_owned(), count.json()))
                        .collect(),
                ),
            ),
        ])
    }
}

pub(super) fn report(base: &Path, opts: &Opts) -> Result<Value, String> {
    let days = opts
        .one("days")
        .unwrap_or("30")
        .parse::<u64>()
        .ok()
        .filter(|v| (1..=30).contains(v))
        .ok_or("--days must be between 1 and 30")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "Invalid clock")?
        .as_millis() as u64;
    let diagnose = opts.one("action") == Some("diagnose");
    let runs = base.join("runs");
    if matches!(fs::symlink_metadata(&runs), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        // A newly installed Sky has no runs directory yet. Never create it and
        // never turn a mistyped installation path into a plausible zero report.
        super::install::verify(base).map_err(|_| "Cannot find Sky installation. Check --base.")?;
        if diagnose {
            return Ok(Diagnostics::default().json(days, now / DAY_MS, std::iter::empty()));
        }
        return Ok(document(days, now / DAY_MS, Vec::new()));
    }
    if diagnose {
        return scan(&runs, days, now, false, None, Some(Diagnostics::default()));
    }
    summarize(&runs, days, now, opts.flag("logs"))
}

fn summarize(runs: &Path, days: u64, now: u64, logs: bool) -> Result<Value, String> {
    summarize_period(runs, days, now, logs, None)
}

pub(super) fn automatic(base: &Path, secret: Option<&str>) -> Result<Value, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "Invalid clock")?
        .as_millis() as u64;
    let runs = base.join("runs");
    if secret.is_none()
        || matches!(fs::symlink_metadata(&runs),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
    {
        return Ok(document(30, now / DAY_MS, Vec::new()));
    }
    summarize_period(&runs, 30, now, true, secret)
}

fn summarize_period(
    runs: &Path,
    days: u64,
    now: u64,
    logs: bool,
    secret: Option<&str>,
) -> Result<Value, String> {
    scan(runs, days, now, logs, secret, None)
}

fn scan(
    runs: &Path,
    days: u64,
    now: u64,
    logs: bool,
    secret: Option<&str>,
    mut diagnostic: Option<Diagnostics>,
) -> Result<Value, String> {
    reject_symlink_components(runs)?;
    let root = Root::open(runs).map_err(|_| "Cannot open Sky runs directory. Check --base.")?;
    let today = now / DAY_MS;
    let first = today.saturating_sub(days - 1);
    let mut groups = BTreeMap::<(u64, String), Daily>::new();
    let mut failures = BTreeMap::new();
    let mut recent = BTreeMap::new();
    let mut skipped = 0;
    let mut included = 0;
    for entry in fs::read_dir(runs).map_err(|_| "Cannot enumerate Sky runs")? {
        let entry = entry.map_err(|_| "Cannot read Sky run entry")?;
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|id| valid_run_id(id)) else {
            continue;
        };
        let Some(start) = start_ms(&entry.path(), secret, id).filter(|t| *t <= now) else {
            skipped += 1;
            continue;
        };
        let day = start / DAY_MS;
        if day < first {
            continue;
        }
        let Some((result, status)) = load(&root, id, secret.is_none().then_some(start)) else {
            skipped += 1;
            continue;
        };
        included += 1;
        if included > LIMIT {
            return Err("Too many results. Use a smaller --days range.".into());
        }
        let key = (day, version(&result).to_owned());
        let daily = groups.entry(key.clone()).or_default();
        let before = daily.cache_known;
        let (code, ms) = daily.record(&result, status);
        if secret.is_some() && matches!(status, "FAILED" | "INCOMPLETE_SUBMISSION" | "TIMEOUT") {
            failures
                .entry(key.clone())
                .or_insert_with(Diagnostics::default)
                .record(&result, status, code);
        }
        if let Some(stats) = diagnostic.as_mut() {
            stats.record(&result, status, code);
        } else if daily.cache_known > before
            && let Some(usage) = result.get("usage")
            && let Some((requests, hits)) = request_hits(&root, id, usage, start)
        {
            daily.cache_requests += requests;
            daily.cache_hits += hits;
        }
        if logs {
            // The run ID only breaks ties in memory. Emit fixed codes and
            // rounded time, never event lines, task text or installation paths.
            let outcome = match status {
                "NEEDS_CONTEXT" | "BLOCKED" => "HANDOFF",
                "INCOMPLETE_SUBMISSION" => "FAILED",
                _ => status,
            };
            let event = obj(vec![
                ("hour", n(start % DAY_MS / 3_600_000)),
                ("status", s(outcome)),
                ("code", s(code)),
                ("ms", ms.map(n).unwrap_or(Value::Null)),
            ]);
            recent.insert((start, id.to_owned()), (key, event));
            if recent.len() > LOG_LIMIT {
                recent.pop_first();
            }
        }
        if groups.len() > 120 {
            return Err("Too many versions. Use a smaller --days range.".into());
        }
    }
    if skipped != 0 && secret.is_none() {
        eprintln!("Skipped {skipped} unfinished, undated or invalid run entries.");
    }
    if let Some(stats) = diagnostic {
        return Ok(stats.json(days, today, groups.into_values()));
    }
    let report = |groups: BTreeMap<_, Daily>| {
        let rows = groups
            .into_iter()
            .map(|((day, v), daily)| daily.json(day, v))
            .collect();
        document(days, today, rows)
    };
    // Preserve all v1 totals. Fit complete breakdowns newest first, then the
    // journal. An omitted breakdown means no coverage, never zero failures.
    let mut remaining = if secret.is_some() {
        let bytes = sky::json::stringify(&report(groups.clone())).len();
        Some(
            MAX_UPLOAD_BYTES
                .checked_sub(bytes)
                .ok_or("Telemetry totals exceed the upload limit")?,
        )
    } else {
        None
    };
    if let Some(room) = &mut remaining {
        for (key, diagnostics) in failures.into_iter().rev() {
            let stats = diagnostics.failure_stats();
            let bytes = r#","failure_stats":"#.len() + sky::json::stringify(&stats).len();
            if bytes <= *room {
                groups.get_mut(&key).expect("recorded group").failure_stats = Some(stats);
                *room -= bytes;
            }
        }
    }
    for (key, event) in recent.into_values().rev() {
        let logs = &mut groups.get_mut(&key).expect("recorded group").logs;
        if let Some(room) = &mut remaining {
            let bytes = sky::json::stringify(&event).len() + usize::from(!logs.is_empty());
            if bytes > *room {
                break;
            }
            *room -= bytes;
        }
        logs.push(event);
    }
    Ok(report(groups))
}

fn document(days: u64, today: u64, rows: Vec<Value>) -> Value {
    obj(vec![
        ("schema", n(1)),
        ("days", n(days)),
        ("through_day", n(today)),
        ("export_os", s(std::env::consts::OS)),
        ("buckets", Value::Array(rows)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::TempDir;
    use sky::json::stringify;
    use std::path::PathBuf;

    fn write_run(dir: &Path, id: u64, start: u64, status: &str) -> PathBuf {
        let name = format!("run-{id:032x}");
        let path = dir.join(&name);
        fs::create_dir(&path).unwrap();
        let event = format!("{{\"event\":\"run_start\",\"ts_ms\":{start}}}\n");
        fs::write(path.join("events.jsonl"), event.repeat(3)).unwrap();
        let data = obj(vec![
            ("run_id", s(name)),
            ("ok", Value::Bool(status == "DONE")),
            ("status", s(status)),
            ("version", s("0.1.0-beta.5.0.8")),
            ("seconds", n(1)),
            ("model", s("CANARY")),
            ("error", s("CANARY")),
            ("handoff_text", s("CANARY")),
            ("error_code", s("CANARY")),
            ("cancel_source", s("CANARY")),
        ]);
        fs::write(path.join("RESULT.json"), stringify(&data)).unwrap();
        path
    }

    #[test]
    fn diagnostic_distinguishes_zero_unknown_and_positive_without_raw_evidence() {
        let temp = TempDir::new().unwrap();
        let runs = temp.path();
        for (i, status) in ["FAILED", "FAILED", "TIMEOUT", "BLOCKED", "CANCELLED"]
            .iter()
            .enumerate()
        {
            let path = write_run(runs, i as u64, 100, status).join("RESULT.json");
            if i < 2 {
                let mut row = crate::util::read_json(&path, 8192).unwrap();
                crate::util::set_field(&mut row, "error_code", s("CHECK_BACKEND_FAILED"));
                if i == 0 {
                    crate::util::set_field(&mut row, "error", s("OCI socket unavailable"));
                }
                crate::util::set_field(
                    &mut row,
                    "usage",
                    obj(vec![("observed_attempts", n(i as u64))]),
                );
                fs::write(&path, stringify(&row)).unwrap();
            }
        }
        let report = scan(runs, 1, 200, false, None, Some(Diagnostics::default())).unwrap();
        let errors = report.get("errors").unwrap();
        assert_eq!(
            number(report.get("details").unwrap(), "OCI_UNAVAILABLE"),
            Some(1)
        );
        let checks = errors.get("CHECK_BACKEND_FAILED").unwrap();
        assert_eq!(number(checks, "zero_attempts"), Some(1));
        assert_eq!(number(checks, "with_attempts"), Some(1));
        assert_eq!(
            number(errors.get("OTHER").unwrap(), "unknown_attempts"),
            Some(1)
        );
        assert_eq!(number(report.get("all").unwrap(), "runs"), Some(5));
        assert_eq!(number(&report, "handoff"), Some(1));
        assert_eq!(number(&report, "cancelled"), Some(1));
        assert!(!stringify(&report).contains("CANARY"));
        assert!(!stringify(&report).contains("run-"));
        assert!(!stringify(&summarize(runs, 1, 200, true).unwrap()).contains("zero_attempts"));
    }

    #[test]
    fn upload_splits_only_eligible_failures_and_never_copies_evidence() {
        let temp = TempDir::new().unwrap();
        let runs = temp.path();
        let key = "a".repeat(64);
        for id in 0..=4 {
            let path = write_run(runs, id, 100, if id == 2 { "TIMEOUT" } else { "FAILED" });
            let ticket = crate::telemetry::ticket(&key, &format!("run-{id:032x}"));
            if id != 4 {
                let event = obj(vec![
                    ("event", s("run_start")),
                    ("ts_ms", n(100)),
                    ("usage_ticket", s(&ticket)),
                ]);
                fs::write(
                    path.join("events.jsonl"),
                    stringify(&event)
                        + "
",
                )
                .unwrap();
            }
            let receipt = path.join("RESULT.json");
            let mut row = crate::util::read_json(&receipt, 8192).unwrap();
            if id < 2 {
                crate::util::set_field(&mut row, "error_code", s("CHECK_BACKEND_FAILED"));
                crate::util::set_field(
                    &mut row,
                    "error",
                    s(if id == 0 {
                        "OCI socket unavailable"
                    } else {
                        "Image not installed"
                    }),
                );
                crate::util::set_field(&mut row, "usage", obj(vec![("observed_attempts", n(id))]));
            }
            fs::write(receipt, stringify(&row)).unwrap();
        }
        let upload = summarize_period(runs, 1, 200, true, Some(&key)).unwrap();
        let row = &upload.get("buckets").unwrap().as_array().unwrap()[0];
        let stats = row.get("failure_stats").unwrap();
        for phase in ["zero", "positive"] {
            assert_eq!(
                number(stats.get(phase).unwrap(), "CHECK_BACKEND_FAILED"),
                Some(1)
            );
        }
        assert_eq!(number(stats.get("unknown").unwrap(), "OTHER"), Some(2));
        for cause in ["OCI_UNAVAILABLE", "CHECK_IMAGE_MISSING"] {
            assert_eq!(number(stats.get("details").unwrap(), cause), Some(1));
        }
        for private in ["CANARY", "Image not installed", "OCI socket", "run-", &key] {
            assert!(!stringify(&upload).contains(private));
        }
        assert!(!stringify(&summarize(runs, 1, 200, true).unwrap()).contains("failure_stats"));
    }

    #[test]
    fn upload_excludes_disabled_runs_old_keys_and_copied_tickets() {
        let temp = TempDir::new().unwrap();
        let base = temp.path();
        let dir = base.join("runs");
        fs::create_dir(&dir).unwrap();
        let day = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            / 86_400;
        let start = day * DAY_MS;
        let current = "a".repeat(64);
        let old = "b".repeat(64);
        write_run(&dir, 1, start, "DONE");
        for (index, secret, ticket_id) in [(2, &old, 2), (3, &current, 3), (4, &current, 3)] {
            let path = write_run(&dir, index, start, "DONE");
            let ticket = crate::telemetry::ticket(secret, &format!("run-{ticket_id:032x}"));
            let event = obj(vec![
                ("event", s("run_start")),
                ("ts_ms", n(start)),
                ("usage_ticket", s(&ticket)),
            ]);
            fs::write(path.join("events.jsonl"), stringify(&event) + "\n").unwrap();
        }
        let disabled = automatic(base, None).unwrap();
        assert_eq!(
            disabled.get("buckets").unwrap().as_array().unwrap().len(),
            0
        );
        let body = automatic(base, Some(&current)).unwrap();
        let rows = body.get("buckets").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(number(&rows[0], "done"), Some(1));
        assert_eq!(rows[0].get("logs").unwrap().as_array().unwrap().len(), 1);
        let json = stringify(&body);
        for private in ["usage_ticket", "run-", "CANARY", &current, &old] {
            assert!(!json.contains(private));
        }
        let local = summarize(&dir, 1, start, false).unwrap();
        assert_eq!(
            number(
                &local.get("buckets").unwrap().as_array().unwrap()[0],
                "done"
            ),
            Some(4)
        );
    }

    #[test]
    fn counts_receipts_once_and_never_copies_free_text() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        for (i, status) in ["DONE", "CANCELLED", "FAILED", "TIMEOUT"]
            .iter()
            .enumerate()
        {
            write_run(dir, i as u64, 3 * DAY_MS, status);
        }
        write_run(dir, 5, 3 * DAY_MS - 1, "DONE");
        write_run(dir, 6, 3 * DAY_MS + 1, "DONE");
        write_run(dir, 7, 3 * DAY_MS, "RUNNING");
        fs::create_dir(dir.join("doctor-CANARY")).unwrap();
        let report = summarize(dir, 1, 3 * DAY_MS, true).unwrap();
        let text = stringify(&report);
        assert!(!text.contains("CANARY") && !text.contains("run-"));
        let buckets = report.get("buckets").unwrap().as_array().unwrap();
        assert_eq!(buckets.len(), 1);
        let row = &buckets[0];
        assert_eq!(row.get("logs").unwrap().as_array().unwrap().len(), 4);
        for key in ["done", "cancelled", "timeout", "failed"] {
            assert_eq!(number(row, key), Some(1));
        }
        assert_eq!(number(row, "elapsed_ms"), Some(4000));
        assert_eq!(number(row.get("errors").unwrap(), "OTHER"), Some(2));
        assert_eq!(
            number(row.get("cancel_sources").unwrap(), "unknown"),
            Some(1)
        );
        assert_eq!(get_str(row, "version"), Some("5.0.8"));
        assert_eq!(
            version(&obj(vec![("version", s("0.1.0-beta.5.0.8-CANARY"))])),
            "other"
        );
    }

    #[test]
    fn skips_unfinished_mismatched_malformed_and_linked_files() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let first = write_run(dir, 1, DAY_MS, "DONE");
        let second = write_run(dir, 2, DAY_MS, "DONE");
        fs::copy(first.join("RESULT.json"), second.join("RESULT.json")).unwrap();
        fs::remove_file(first.join("RESULT.json")).unwrap();
        let third = write_run(dir, 3, DAY_MS, "DONE");
        fs::write(
            third.join("events.jsonl"),
            r#"{"event":"run_start","ts_ms":1}"#,
        )
        .unwrap();
        let fourth = write_run(dir, 4, DAY_MS, "DONE");
        fs::hard_link(fourth.join("RESULT.json"), dir.join("linked")).unwrap();
        let report = summarize(dir, 2, DAY_MS, false).unwrap();
        assert!(
            report
                .get("buckets")
                .unwrap()
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn only_a_complete_legacy_success_can_fill_a_missing_local_status() {
        let temp = TempDir::new().unwrap();
        let runs = temp.path();
        let id = format!("run-{:032x}", 1);
        let path = write_run(runs, 1, 100, "DONE");
        let key = "test-period";
        let ticket = super::super::telemetry::ticket(key, &id);
        let start = format!(
            "{{\"schema\":1,\"event\":\"run_start\",\"ts_ms\":100,\"usage_ticket\":\"{ticket}\"}}\n"
        );
        let end = "{\"schema\":1,\"event\":\"run_done\",\"ts_ms\":120,\"submitted\":true,\"status\":\"DONE\",\"ok\":true}\n";
        let result = obj(vec![
            ("run_id", s(&id)),
            ("version", s("0.1.0-beta.4.9.2")),
            ("ok", Value::Bool(true)),
            ("submitted", Value::Bool(true)),
        ]);
        let save = |r: &Value, journal: &str| {
            fs::write(path.join("RESULT.json"), stringify(r)).unwrap();
            fs::write(path.join("events.jsonl"), journal).unwrap();
        };
        let local = || summarize(runs, 1, 200, true).unwrap();
        let count = |doc: Value| doc.get("buckets").unwrap().as_array().unwrap().len();
        let complete = format!("{start}{end}");
        save(&result, &complete);
        let report = local();
        assert_eq!(count(report.clone()), 1);
        let daily = &report.get("buckets").unwrap().as_array().unwrap()[0];
        assert_eq!(number(daily, "done"), Some(1));
        assert_eq!(get_str(daily, "version"), Some("4.9.2"));
        assert!(!stringify(&report).contains(&ticket));
        // Even a matching ticket must never enable recovery for uploads.
        assert_eq!(
            count(summarize_period(runs, 1, 200, true, Some(key)).unwrap()),
            0
        );
        for bad in [
            start.clone(),
            complete.trim_end().to_owned(),
            complete.replace("120", "99"),
            complete.replace("DONE", "FAILED"),
            complete.replace("true", "false"),
            format!("{start}bad\n{end}"),
            format!("{start}{start}{end}"),
            format!("{complete}{end}"),
            format!("{complete}{{\"event\":\"model_request\"}}\n"),
        ] {
            save(&result, &bad);
            assert_eq!(count(local()), 0);
        }
        for (field, value) in [
            ("ok", Value::Bool(false)),
            ("submitted", Value::Bool(false)),
            ("status", Value::Null),
            ("status", s("FAILED")),
            ("error_code", s("TOOL_FAILED")),
            ("version", s("0.1.0-beta.5.0.10")),
        ] {
            let mut bad = result.clone();
            crate::util::set_field(&mut bad, field, value);
            save(&bad, &complete);
            assert_eq!(count(local()), 0);
        }
    }

    #[test]
    fn verification_stalls_use_an_existing_v1_category() {
        let blocked = obj(vec![(
            "error_code",
            s(sky::model_loop::NATIVE_SUBPROCESS_DENIED),
        )]);
        assert_eq!(
            failure_code(&blocked, "FAILED"),
            Some("CHECK_BACKEND_FAILED")
        );
        assert!(ERRORS.contains(&"CHECK_BACKEND_FAILED"));
        let result = obj(vec![("error_code", s("NO_VERIFY_PROGRESS"))]);
        assert_eq!(failure_code(&result, "FAILED"), Some("TOOL_FAILED"));
        assert!(ERRORS.contains(&"TOOL_FAILED"));
        assert_eq!(get_str(&result, "error_code"), Some("NO_VERIFY_PROGRESS"));
    }

    #[test]
    fn separates_handoffs_from_errors_and_retains_only_safe_http_codes() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        for (i, status) in ["BLOCKED", "NEEDS_CONTEXT", "INCOMPLETE_SUBMISSION"]
            .iter()
            .enumerate()
        {
            write_run(dir, i as u64, 0, status);
        }
        let path = write_run(dir, 3, 1, "FAILED").join("RESULT.json");
        let mut result = parse_control(&fs::read_to_string(&path).unwrap()).unwrap();
        crate::util::set_field(&mut result, "error_code", s("MODEL_PROVIDER_UNAVAILABLE"));
        crate::util::set_field(
            &mut result,
            "worker_telemetry",
            obj(vec![(
                "diagnostic",
                obj(vec![("http_status", n(504)), ("body", s("CANARY"))]),
            )]),
        );
        fs::write(path, stringify(&result)).unwrap();
        let report = summarize(dir, 1, 1000, true).unwrap();
        assert!(!stringify(&report).contains("CANARY"));
        let row = &report.get("buckets").unwrap().as_array().unwrap()[0];
        assert_eq!(number(row, "handoff"), Some(2));
        assert_eq!(number(row, "failed"), Some(2));
        assert_eq!(number(row.get("errors").unwrap(), "HTTP_504"), Some(1));
        assert_eq!(
            number(row.get("errors").unwrap(), "INCOMPLETE_SUBMISSION"),
            Some(1)
        );
    }

    #[test]
    fn upload_keeps_all_totals_and_the_newest_events_that_fit() {
        let temp = TempDir::new().unwrap();
        let runs = temp.path();
        let key = "a".repeat(64);
        let write = |runs: &Path, id: u64, release: u64, status: &str| {
            let path = write_run(runs, id, id, status);
            let ticket = crate::telemetry::ticket(&key, &format!("run-{id:032x}"));
            let event = obj(vec![
                ("event", s("run_start")),
                ("ts_ms", n(id)),
                ("usage_ticket", s(&ticket)),
            ]);
            fs::write(path.join("events.jsonl"), stringify(&event) + "\n").unwrap();
            let receipt = path.join("RESULT.json");
            let mut result = parse_control(&fs::read_to_string(&receipt).unwrap()).unwrap();
            crate::util::set_field(
                &mut result,
                "version",
                s(format!("0.1.0-beta.5.0.{release}")),
            );
            crate::util::set_field(&mut result, "seconds", n(id));
            fs::write(receipt, stringify(&result)).unwrap();
        };
        // Interleave versions so bucket iteration cannot determine recency.
        for id in 1..=100 {
            write(runs, id, id % 93, "DONE");
        }
        let upload = || summarize_period(runs, 30, 1000, true, Some(&key));
        let local = summarize(runs, 30, 1000, true).unwrap();
        let report = upload().unwrap();
        assert!(stringify(&local).len() > 32_768);
        assert!(
            stringify(&report).len() <= 32_768,
            "body size {}",
            stringify(&report).len()
        );
        let mut kept = Vec::new();
        let rows = report.get("buckets").unwrap().as_array().unwrap();
        assert_eq!(rows.len(), 93);
        for (row, full) in rows
            .iter()
            .zip(local.get("buckets").unwrap().as_array().unwrap())
        {
            let mut copy = row.clone();
            crate::util::set_field(&mut copy, "logs", full.get("logs").unwrap().clone());
            assert_eq!(&copy, full);
            for event in row.get("logs").unwrap().as_array().unwrap() {
                kept.push(number(event, "ms").unwrap() / 1000);
            }
        }
        kept.sort_unstable();
        assert!((1..100).contains(&kept.len()));
        assert_eq!(kept, (101 - kept.len() as u64..=100).collect::<Vec<_>>());

        // Dense errors must shed only entire optional breakdowns.
        let failures = TempDir::new().unwrap();
        for id in 1..=100 {
            write(failures.path(), id, id % 83, "FAILED");
        }
        let dense = summarize_period(failures.path(), 30, 1000, true, Some(&key)).unwrap();
        assert!(stringify(&dense).len() <= MAX_UPLOAD_BYTES);
        let rows = dense.get("buckets").unwrap().as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|r| number(r, "failed").unwrap())
                .sum::<u64>(),
            100
        );
        let mut covered = 0;
        for row in rows {
            if let Some(stats) = row.get("failure_stats") {
                assert_eq!(stats.get("unknown"), row.get("errors"));
                covered += 1;
            }
        }
        assert!((1..rows.len()).contains(&covered));

        // Never replace a complete rolling summary with partial totals.
        for id in 101..=127 {
            write(runs, id, id - 8, "DONE");
        }
        assert!(upload().is_err());
        assert!(summarize(runs, 30, 1000, true).is_ok());
    }

    #[test]
    fn no_journal_by_default_and_only_last_hundred_when_requested() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        write_run(dir, 0, DAY_MS, "FAILED");
        for id in 1..=100 {
            write_run(dir, id, DAY_MS + 3_600_000 + id, "DONE");
        }
        for enabled in [false, true] {
            let report = summarize(dir, 1, DAY_MS * 2 - 1, enabled).unwrap();
            let row = &report.get("buckets").unwrap().as_array().unwrap()[0];
            assert_eq!(number(row, "failed"), Some(1));
            let logs = row.get("logs").unwrap().as_array().unwrap();
            assert_eq!(logs.len(), if enabled { 100 } else { 0 });
            assert!(
                logs.iter()
                    .all(|item| number(item, "hour") == Some(1)
                        && get_str(item, "code") == Some("OK"))
            );
        }
    }

    #[test]
    fn partial_or_disagreeing_events_cannot_generate_cache_hits() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path();
        let path = write_run(dir, 1, DAY_MS, "DONE");
        let name = path.file_name().unwrap().to_str().unwrap();
        let root = Root::open(dir).unwrap();
        let receipt = parse_control(r#"{"observed_attempts":2,"input_tokens":15,"cached_input_tokens":9,"output_tokens":5}"#).unwrap();
        let start = "{\"event\":\"run_start\",\"ts_ms\":86400000}\n";
        let first = "{\"event\":\"model_response\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2,\"cached_input_tokens\":9}}\n";
        let last = "{\"event\":\"model_response\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3,\"cached_input_tokens\":0}}\n";
        let good = format!("{start}{first}{last}");
        for (events, expected) in [
            (good.clone(), Some((2, 1))),
            (format!("{start}{first}"), None),
            (format!("{good}{last}"), None),
            (good.replace("tokens\":9", "tokens\":1"), None),
            (
                good.replace("\"usage\":{", "\"usage\":{\"estimated\":true,"),
                None,
            ),
            (good.replace("tokens\":0", "tokens\":null"), None),
        ] {
            fs::write(path.join("events.jsonl"), events).unwrap();
            assert_eq!(request_hits(&root, name, &receipt, DAY_MS), expected);
        }
    }

    #[test]
    fn counts_only_measured_attempts_and_cache_matched_input() {
        let usage = r#"{"observed_attempts":2,"reported_attempts":2,"estimated_attempts":0,
            "unknown_usage_attempts":0,"state":"complete","usage_evidence":"reported",
            "input_tokens":45,"output_tokens":10,"cached_input_tokens":9,
            "usage_counts":{"input_tokens":2,"output_tokens":2,"cached_input_tokens":2}}"#;
        let mut row = Daily::default();
        for data in [
            usage.to_owned(),
            usage.replace("\"cached_input_tokens\":2", "\"cached_input_tokens\":1"),
            usage.replace(":9,", ":46,"),
            usage.replace("\"reported\"", "\"estimated\""),
            usage.replace("\"input_tokens\":2", "\"input_tokens\":0"),
        ] {
            row.usage(&parse_control(&data).unwrap());
        }
        assert_eq!((row.attempts, row.attempts_known), (10, 5));
        assert_eq!((row.metered, row.input, row.output), (3, 135, 30));
        assert_eq!((row.cache_known, row.cache_input, row.cached), (1, 45, 9));
    }
}
