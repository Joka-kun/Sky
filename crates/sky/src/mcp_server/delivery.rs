// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Project a saved result into a status or a terminal reply after rechecking its candidate.
use super::{JobEntry, object, review};
use crate::json::{JsonValue, parse_control as parse_json, stringify};
use std::{borrow::Cow, fs, path::Path};

fn read_live_status(path: &Path) -> JsonValue {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| parse_json(&s).ok())
        .unwrap_or(JsonValue::Null)
}

fn delivered_final<'a>(entry: &'a JobEntry, installation: &str) -> Option<Cow<'a, JsonValue>> {
    checked_delivery(entry, installation, None).map(|(record, _)| record)
}

pub(super) fn checked_delivery<'a>(
    entry: &'a JobEntry,
    installation: &str,
    return_file: Option<&str>,
) -> Option<(Cow<'a, JsonValue>, Option<JsonValue>)> {
    let record = entry.final_receipt.as_ref()?;
    if record.get("state").and_then(JsonValue::as_str) != Some("SUCCEEDED") {
        return Some((Cow::Borrowed(record), None));
    }
    if let Some(details) = record.get("result")
        && let Ok(artifact) = crate::candidate_delivery::verify_delivery(
            Path::new(installation),
            details,
            return_file,
        )
    {
        return Some((Cow::Borrowed(record), artifact));
    }
    let mut failure = vec![
        ("ok".into(), JsonValue::Bool(false)),
        ("status".into(), JsonValue::String("FAILED".into())),
        (
            "error_code".into(),
            JsonValue::String("CANDIDATE_INVALIDATED".into()),
        ),
        (
            "error".into(),
            JsonValue::String(
                "CANDIDATE_INVALIDATED: verified candidate changed or is missing".into(),
            ),
        ),
    ];
    if let Some(result) = record.get("result") {
        // Retain the identity of the worker that spent the recorded usage,
        // but never carry the previous success or its artifact into a failure.
        for key in [
            "usage",
            "run_id",
            "model",
            "model_source",
            "worker_telemetry",
            "external_agent",
        ] {
            if let Some(value) = result.get(key) {
                failure.push((key.into(), value.clone()));
            }
        }
    }
    Some((
        Cow::Owned(JsonValue::Object(vec![
            ("state".into(), JsonValue::String("FAILED".into())),
            ("result".into(), JsonValue::Object(failure)),
        ])),
        None,
    ))
}

pub(super) fn job_status_json(entry: &JobEntry, installation: &str) -> JsonValue {
    status_fields(
        entry,
        installation,
        delivered_final(entry, installation).as_deref(),
    )
}

pub(super) fn status_fields(
    entry: &JobEntry,
    installation: &str,
    delivery: Option<&JsonValue>,
) -> JsonValue {
    let state = match delivery {
        Some(f) => f
            .get("state")
            .and_then(JsonValue::as_str)
            .unwrap_or("FAILED")
            .to_string(),
        None if review::awaiting(&entry.folder, installation) => "AWAITING_REVIEW".into(),
        None => "RUNNING".to_string(),
    };
    let cancel_requested = entry.folder.join("CANCEL").exists();
    let stderr = entry.folder.join("stderr.log");
    let runs = Path::new(installation).join("runs");
    let live_log = delivery
        .and_then(|r| r.get("result")?.get("run_id")?.as_str())
        .filter(|id| {
            id.strip_prefix("run-").is_some_and(|hex| {
                hex.len() == 32
                    && hex
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            })
        })
        .map(|id| runs.join(id).join("events.jsonl"))
        .filter(|p| p.is_file() && p.canonicalize().ok().as_ref() == Some(p))
        .or_else(|| {
            (stderr.is_file() && stderr.canonicalize().ok().as_ref() == Some(&stderr))
                .then_some(stderr)
        });
    let mut fields = vec![
        (
            "request_id".into(),
            JsonValue::String(entry.request_id.clone()),
        ),
        ("state".into(), JsonValue::String(state.clone())),
        ("cancel_requested".into(), JsonValue::Bool(cancel_requested)),
        ("retries".into(), JsonValue::Number("0".into())),
        (
            "live_log".into(),
            live_log
                .map(|p| JsonValue::String(p.display().to_string()))
                .unwrap_or(JsonValue::Null),
        ),
        (
            "job_stderr".into(),
            JsonValue::String(entry.folder.join("stderr.log").display().to_string()),
        ),
        ("live_status".into(), read_live_status(&entry.status_file)),
    ];
    if let Some(f) = delivery {
        let details = f.get("result").unwrap_or(f);
        for key in ["model", "model_source"] {
            if let Some(value) = details.get(key) {
                fields.push((key.into(), value.clone()));
            }
        }
        if state != "SUCCEEDED" {
            append_failure_summary(&mut fields, details);
        }
    }
    JsonValue::Object(fields)
}

/// Project only terminal diagnostics needed by the parent and guided client.
pub fn append_failure_summary(fields: &mut Vec<(String, JsonValue)>, details: &JsonValue) {
    for key in [
        "status",
        "error",
        "error_code",
        "next_step",
        "timed_out_checks",
        "cancel_source",
    ] {
        if let Some(value) = details.get(key) {
            fields.push((key.into(), value.clone()));
        }
    }
    if matches!(
        details.get("status").and_then(JsonValue::as_str),
        Some("NEEDS_CONTEXT" | "BLOCKED")
    ) && let Some(text) = details
        .get("handoff_text")
        .and_then(JsonValue::as_str)
        .filter(|text| {
            !text.is_empty() && text.chars().count() <= crate::session::MAX_HANDOFF_TEXT_CHARS
        })
    {
        fields.push(("handoff_text".into(), JsonValue::String(text.into())));
    }
    // Status replies omit the worker telemetry object. Expose only the
    // validated numeric status, never provider text or arbitrary diagnostics.
    if matches!(
        details.get("error_code").and_then(JsonValue::as_str),
        Some(
            "MODEL_AUTH_ERROR"
                | "MODEL_RATE_LIMITED"
                | "MODEL_PROVIDER_UNAVAILABLE"
                | "MODEL_HTTP_ERROR"
        )
    ) && let Some(status @ 400..=599) = details
        .get("worker_telemetry")
        .and_then(|v| v.get("diagnostic"))
        .and_then(|v| v.get("http_status"))
        .and_then(JsonValue::as_u64)
    {
        fields.push(("http_status".into(), JsonValue::Number(status.to_string())));
    }
    for key in ["check_id", "executable"] {
        if let Some(value) = details.get(key).and_then(JsonValue::as_str) {
            fields.push((key.into(), JsonValue::String(value.into())));
        }
    }
    let Some(check) = details.get("last_failed_check") else {
        return;
    };
    let Some(id) = check.get("id").and_then(JsonValue::as_str) else {
        return;
    };
    let Some(exit) = check
        .get("exit_code")
        .and_then(JsonValue::as_i64)
        .and_then(|code| i32::try_from(code).ok())
    else {
        return;
    };
    if crate::sealed::validate_id_syntax(id).is_ok() {
        fields.push((
            "last_failed_check".into(),
            object(vec![
                ("id", JsonValue::String(id.into())),
                ("exit_code", JsonValue::Number(exit.to_string())),
            ]),
        ));
    }
}

fn ascii_json_len(compact_unicode: &str) -> usize {
    let mut len = 0;
    for ch in compact_unicode.chars() {
        len += if ch.is_ascii() {
            1
        } else if (ch as u32) <= 0xffff {
            6
        } else {
            12
        };
    }
    len
}

pub(super) fn terminal_result(
    entry: &JobEntry,
    installation: &str,
    legacy_final: bool,
    return_file: Option<&str>,
) -> JsonValue {
    let (final_record, artifact) = checked_delivery(entry, installation, return_file)
        .unwrap_or((Cow::Owned(JsonValue::Null), None));
    let state = final_record
        .get("state")
        .and_then(JsonValue::as_str)
        .unwrap_or("FAILED")
        .to_string();
    let details = final_record.get("result").unwrap_or(&final_record);
    let mut fields = vec![
        (
            "request_id".to_string(),
            JsonValue::String(entry.request_id.clone()),
        ),
        ("state".to_string(), JsonValue::String(state.clone())),
        (
            "evidence_directory".to_string(),
            JsonValue::String(entry.folder.display().to_string()),
        ),
        (
            "usage".to_string(),
            details
                .get("usage")
                .cloned()
                .unwrap_or_else(|| object(vec![("state", JsonValue::String("unknown".into()))])),
        ),
    ];
    let names: &[&str] = if state == "SUCCEEDED" {
        &[
            "candidate",
            "candidate_revision",
            "candidate_receipt_sha256",
            "changed_file_count",
            "source_changed_without_apply",
            "checks",
        ]
    } else {
        append_failure_summary(&mut fields, details);
        &[]
    };
    for key in names.iter().chain(
        [
            "model",
            "model_source",
            "check_image",
            "run_id",
            "final",
            "worker_telemetry",
            "external_agent",
        ]
        .iter(),
    ) {
        if let Some(value) = details.get(key) {
            fields.push(((*key).to_string(), value.clone()));
        }
    }
    if let Some(artifact) = artifact {
        fields.push(("verified_artifact".into(), artifact));
    }
    let compact = stringify(&JsonValue::Object(fields.clone()));
    fields.push((
        "summary_json_bytes".to_string(),
        JsonValue::Number(ascii_json_len(&compact).to_string()),
    ));
    if legacy_final {
        // The first Rust standalone client consumed the receipt under `final`.
        // Keep that compatibility field outside the Python summary byte count.
        fields.push(("final".to_string(), final_record.into_owned()));
    }
    JsonValue::Object(fields)
}
