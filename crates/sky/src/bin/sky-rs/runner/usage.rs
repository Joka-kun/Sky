// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

fn valid_protocol_reason(reason: &str) -> bool {
    (1..=64).contains(&reason.len())
        && reason
            .bytes()
            .all(|byte| byte == b'_' || byte.is_ascii_uppercase())
}

pub(super) fn worker_observations(
    stderr: &Path,
    error: Option<&str>,
    mut observe: impl FnMut(&JsonValue),
) -> (u64, JsonValue) {
    let mut attempts = 0u64;
    let mut included_efforts = BTreeMap::<String, u64>::new();
    let mut omitted_efforts = 0u64;
    let mut unknown_efforts = 0u64;
    let mut measured = 0u64;
    let mut total = 0u64;
    let mut peak = 0u64;
    let mut diagnostic = None;
    if let Ok(file) = fs::File::open(stderr) {
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => break,
            }
            if !line.starts_with(b"{") || line.len() > 2048 {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            let Ok(event) = util::parse_json(text) else {
                continue;
            };
            let Some(kind) = event.get("event").and_then(JsonValue::as_str) else {
                continue;
            };
            observe(&event);
            let stage = event.get("stage").and_then(JsonValue::as_str);
            if kind == "reasoning_route" {
                attempts = attempts.saturating_add(1);
                // This receipt describes the serialized client request. A literal
                // "none" is distinct from an absent field and from a legacy receipt.
                match event.get("effective_effort") {
                    Some(JsonValue::Null) => omitted_efforts += 1,
                    Some(JsonValue::String(level))
                        if sky::reasoning_routing::LEVELS.contains(&level.as_str()) =>
                    {
                        *included_efforts.entry(level.clone()).or_default() += 1;
                    }
                    _ => unknown_efforts += 1,
                }
                if let Some(size) = event
                    .get("request_bytes")
                    .and_then(JsonValue::as_u64)
                    .filter(|size| {
                        (1..=sky::model_client::MAX_REQUEST_BODY_BYTES as u64).contains(size)
                    })
                {
                    measured = measured.saturating_add(1);
                    total = total.saturating_add(size);
                    peak = peak.max(size);
                }
            } else if kind == "model_http_status"
                && matches!(
                    error,
                    Some(
                        "MODEL_HTTP_ERROR"
                            | "MODEL_AUTH_ERROR"
                            | "MODEL_RATE_LIMITED"
                            | "MODEL_PROVIDER_UNAVAILABLE"
                    )
                )
            {
                if let Some(status) = event
                    .get("status")
                    .and_then(JsonValue::as_u64)
                    .filter(|status| (100..=599).contains(status))
                {
                    diagnostic = Some(obj(vec![("http_status", n(status))]));
                }
            } else if error == Some(sky::checks::CHECK_EXECUTABLE_MISSING)
                && kind == "check_executable_missing"
            {
                if let (Some(id), Some(tool)) = (
                    event.get("check_id").and_then(JsonValue::as_str),
                    event.get("executable").and_then(JsonValue::as_str),
                ) && sky::sealed::validate_id_syntax(id).is_ok()
                    && tool.len() <= 256
                    && !tool.is_empty()
                    && tool
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
                {
                    diagnostic = Some(obj(vec![("check_id", s(id)), ("executable", s(tool))]));
                }
            } else if error == Some("CONTEXT_LIMIT")
                && kind == "context_limit"
                && stage == Some("append_tool_history")
            {
                let limit = event.get("limit_bytes").and_then(JsonValue::as_u64);
                let history = event.get("history_bytes").and_then(JsonValue::as_u64);
                if let (Some(limit), Some(history)) = (limit, history)
                    && history <= limit
                    && limit <= sky::sealed::MAX_CONTEXT_BUDGET
                {
                    diagnostic = Some(obj(vec![
                        ("stage", s("append_tool_history")),
                        ("limit_bytes", n(limit)),
                        ("history_bytes", n(history)),
                    ]));
                }
            } else if error == Some("PROTOCOL_ERROR")
                && kind == "model_protocol_failure"
                && matches!(
                    stage,
                    Some("http_framing")
                        | Some("sse_decode")
                        | Some("sse_finish")
                        | Some("stream_event")
                        | Some("stream_finish")
                )
                && let Some(reason) = event
                    .get("reason")
                    .and_then(JsonValue::as_str)
                    .filter(|reason| valid_protocol_reason(reason))
            {
                diagnostic = Some(obj(vec![
                    ("stage", s(stage.unwrap_or_default())),
                    ("reason", s(reason)),
                ]));
            }
        }
    }
    let measured_requests = measured > 0;
    let mut telemetry = vec![
        (
            "request_bytes".to_string(),
            if measured_requests {
                n(total)
            } else {
                JsonValue::Null
            },
        ),
        (
            "peak_request_bytes".to_string(),
            if measured_requests {
                n(peak)
            } else {
                JsonValue::Null
            },
        ),
        ("measured_requests".to_string(), n(measured)),
    ];
    if attempts > 0 {
        telemetry.push((
            "reasoning_request_fields".into(),
            obj(vec![
                (
                    "included",
                    JsonValue::Object(
                        included_efforts
                            .into_iter()
                            .map(|(level, count)| (level, n(count)))
                            .collect(),
                    ),
                ),
                ("omitted", n(omitted_efforts)),
                ("unknown", n(unknown_efforts)),
            ]),
        ));
    }
    if let Some(diagnostic) = diagnostic {
        telemetry.push(("diagnostic".to_string(), diagnostic));
    }
    (attempts, JsonValue::Object(telemetry))
}

/// Recover paid attempts when the worker terminates before delivering its
/// final JSON. Transport and model events describe the same calls: never add
/// the two series. A missing receipt is an unknown counter, including on 5xx.
pub(super) fn run_usage(run: &Path, response: &JsonValue, attempts: u64) -> JsonValue {
    let primary = worker_usage(response, attempts);
    if primary.get("state").and_then(JsonValue::as_str) == Some("complete") {
        return primary;
    }
    let Ok(file) = fs::File::open(run.join("events.jsonl")) else {
        return primary;
    };
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut responses = BTreeMap::new();
    let mut worker = Vec::new();
    let mut dispatches = 0;
    loop {
        line.clear();
        // Ignore oversized, truncated and unrelated diagnostic rows.
        use std::io::Read;
        match reader.by_ref().take(8193).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if !line.ends_with(b"\n") => {
                if reader.skip_until(b'\n').is_err() {
                    break;
                }
                continue;
            }
            Ok(_) => {}
        }
        let Some(row) = std::str::from_utf8(&line)
            .ok()
            .and_then(|v| util::parse_json(v).ok())
        else {
            continue;
        };
        match row.get("event").and_then(JsonValue::as_str) {
            Some("model_response") => worker.push(obj(vec![(
                "usage",
                row.get("usage").cloned().unwrap_or(JsonValue::Null),
            )])),
            Some("responses_prefix" | "responses_usage") => {
                let Some(id) = row
                    .get("request")
                    .and_then(JsonValue::as_u64)
                    .filter(|id| *id > 0)
                else {
                    continue;
                };
                dispatches = dispatches.max(id);
                if row.get("event").and_then(JsonValue::as_str) == Some("responses_usage") {
                    responses.insert(id, obj(vec![("usage", row)]));
                }
            }
            _ => {}
        }
    }
    let observed = attempts.max(dispatches).max(worker.len() as u64).max(
        response
            .get("turns")
            .and_then(JsonValue::as_array)
            .map_or(0, |v| v.len() as u64),
    );
    let aggregate = |turns| worker_usage(&obj(vec![("turns", JsonValue::Array(turns))]), observed);
    let mut best = worker_usage(response, observed);
    // Compare independent receipts as whole series. This cannot double count
    // attempts or combine incompatible ordinals after a transport failure.
    let coverage = |v: &JsonValue| {
        let count = |k| {
            v.get("usage_counts")
                .and_then(|c| c.get(k))
                .and_then(JsonValue::as_u64)
                .unwrap_or(0)
        };
        (
            count("input_tokens").min(count("output_tokens")),
            count("input_tokens"),
            count("cached_input_tokens"),
        )
    };
    for fallback in [
        aggregate(worker),
        aggregate(responses.into_values().collect()),
    ] {
        if coverage(&fallback) > coverage(&best) {
            best = fallback;
        }
    }
    best
}

pub(super) fn worker_usage(response: &JsonValue, observed_attempts: u64) -> JsonValue {
    let turns = response.get("turns").and_then(JsonValue::as_array);
    let mut known = [0u128; 7];
    let mut counts = [0u64; 7];
    let mut estimated = 0u64;
    let mut reported = 0u64;
    let mut inconsistent_cache = 0u64;
    if let Some(turns) = turns {
        for turn in turns {
            let Some(usage) = turn.get("usage") else {
                continue;
            };
            let normalized = sky::usage::Counts::from_provider(usage);
            // The Responses event already omitted an invalid hit count.
            // Retain its reason when recovering a failed turn from the log.
            let invalid = normalized.inconsistent_cache
                || usage.get("inconsistent_cache").and_then(JsonValue::as_bool) == Some(true);
            inconsistent_cache += u64::from(invalid);
            match normalized.evidence() {
                "estimated" => estimated += 1,
                "reported" => reported += 1,
                _ => (),
            }
            let values = [
                normalized.input,
                normalized.output,
                normalized.cached,
                normalized.writes,
                normalized.writes_30m,
                normalized.writes_12h,
                normalized.reasoning,
            ];
            for (index, value) in values.into_iter().enumerate() {
                if let Some(value) = value {
                    known[index] += u128::from(value);
                    counts[index] = counts[index].saturating_add(1);
                }
            }
        }
    }
    let attempts = observed_attempts.max(turns.map(Vec::len).unwrap_or(0) as u64);
    let known = known.map(|sum| u64::try_from(sum).ok());
    let total = |i: usize| known[i].filter(|_| attempts > 0 && counts[i] == attempts);
    let complete = total(0).is_some() && total(1).is_some();
    let state = if complete {
        "complete"
    } else if counts.iter().any(|c| *c > 0) {
        "partial"
    } else {
        "unknown"
    };
    let names = [
        "input_tokens",
        "output_tokens",
        "cached_input_tokens",
        "cache_write_tokens",
        "cache_write_30m_tokens",
        "cache_write_12h_tokens",
        "reasoning_tokens",
    ];
    let mut known_rows = Vec::new();
    for index in 0..names.len() {
        if let Some(sum) = known[index].filter(|_| counts[index] > 0) {
            known_rows.push((names[index].to_string(), n(sum)));
        }
    }
    let mut result = obj(vec![
        ("state", s(state)),
        (
            "usage_evidence",
            s(match (estimated > 0, reported > 0) {
                (true, true) => "mixed",
                (true, false) => "estimated",
                (false, true) if reported == attempts => "reported",
                _ => "unknown",
            }),
        ),
        ("estimated_attempts", n(estimated)),
        ("reported_attempts", n(reported)),
        ("unknown_usage_attempts", n(attempts - estimated - reported)),
        ("observed_attempts", n(attempts)),
        ("known_tokens", JsonValue::Object(known_rows)),
        (
            "usage_counts",
            JsonValue::Object(
                names
                    .iter()
                    .zip(counts)
                    .map(|(key, value)| (key.to_string(), n(value)))
                    .collect(),
            ),
        ),
    ]);
    if inconsistent_cache > 0 {
        util::set_field(
            &mut result,
            "inconsistent_cache_attempts",
            n(inconsistent_cache),
        );
    }
    for (index, key) in names.iter().enumerate() {
        util::set_field(
            &mut result,
            key,
            total(index).map(n).unwrap_or(JsonValue::Null),
        );
    }
    result
}
