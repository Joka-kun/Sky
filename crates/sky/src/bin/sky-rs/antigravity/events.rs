// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Keep only bounded, non-content fields from the agent event stream.
use super::{JsonValue, Path, get_str, obj, s, util};
use util::{n, opt_s};
const INVALID: &str = "AGY_INVALID_STREAM";

#[derive(Default)]
pub(crate) struct Report {
    pub started: bool,
    pub success: bool,
    pub model: Option<String>,
    pub usage: Option<JsonValue>,
    pub patch: Option<String>,
}

impl Report {
    pub fn json(&self) -> JsonValue {
        obj(vec![
            ("provider", s("antigravity")),
            (
                "status",
                s(if self.success {
                    "SUCCEEDED"
                } else if self.started {
                    "FAILED"
                } else {
                    "NOT_STARTED"
                }),
            ),
            ("reported_model", opt_s(self.model.as_deref())),
            (
                "model_effort",
                opt_s(self.model.as_deref().and_then(super::effort)),
            ),
            ("usage", self.usage.clone().unwrap_or(JsonValue::Null)),
            (
                "patch",
                opt_s(self.patch.as_ref().map(|_| "AGENT-PATCH.json")),
            ),
            ("patch_sha256", opt_s(self.patch.as_deref())),
        ])
    }
    pub fn tokens(&self) -> JsonValue {
        let mut usage = Vec::new();
        let mut known = Vec::new();
        for (src, dst) in [
            ("input_tokens", "input_tokens"),
            ("output_tokens", "output_tokens"),
            ("cache_read_tokens", "cached_input_tokens"),
        ] {
            let count = self
                .usage
                .as_ref()
                .and_then(|u| u.get(src))
                .and_then(JsonValue::as_u64);
            if let Some(value) = count {
                known.push((dst.into(), n(value)));
            }
            usage.push((dst, count.map(n).unwrap_or(JsonValue::Null)));
        }
        let state = match known.len() {
            3 => "complete",
            0 => "unknown",
            _ => "partial",
        };
        usage.push(("state", s(state)));
        usage.push(("known_tokens", JsonValue::Object(known)));
        usage.push(("source", s("agy_result")));
        obj(usage)
    }
}

pub(super) fn quota(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    [
        "quota",
        "resource_exhausted",
        "rate limit",
        "rate_limit",
        "credits exhausted",
        "too many requests",
    ]
    .iter()
    .any(|k| text.contains(k))
}

pub(super) fn parse(
    bytes: &[u8],
    cwd: &Path,
    model: &str,
    report: &mut Report,
) -> Result<(), String> {
    let mut session = None;
    let mut done = false;
    for line in std::str::from_utf8(bytes)
        .map_err(|_| INVALID)?
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        if done {
            return Err(INVALID.into());
        }
        let value = util::parse_json(line).map_err(|_| INVALID)?;
        let event = get_str(&value, "event").ok_or(INVALID)?;
        let body = value.get(event).ok_or(INVALID)?;
        if event == "result"
            && let Some(usage) = body.get("usage")
        {
            let mut counts = Vec::new();
            for name in [
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "thinking_tokens",
                "total_tokens",
            ] {
                if let Some(count) = usage.get(name).and_then(JsonValue::as_u64) {
                    counts.push((name, n(count)));
                }
            }
            report.usage = Some(obj(counts));
        }
        if event == "error" || event == "result" && get_str(body, "status") != Some("SUCCESS") {
            return Err(if quota(line.as_bytes()) {
                "AGY_QUOTA_EXHAUSTED"
            } else if get_str(body, "error")
                .is_some_and(|s| s.to_ascii_lowercase().contains("invalid model selection"))
            {
                "AGY_MODEL_UNAVAILABLE"
            } else {
                "AGY_AGENT_FAILED"
            }
            .into());
        }
        if event == "init" {
            if session.is_some() || get_str(body, "cwd").map(Path::new) != Some(cwd) {
                return Err(INVALID.into());
            }
            let id = get_str(&value, "conversation_id")
                .or_else(|| get_str(body, "conversation_id"))
                .filter(|v| !v.is_empty())
                .ok_or(INVALID)?;
            session = Some(id.to_owned());
            let actual = get_str(body, "model").ok_or(INVALID)?;
            if super::validate_model(actual).is_ok() {
                report.model = Some(actual.into());
            }
            if actual != model {
                return Err("AGY_MODEL_MISMATCH".into());
            }
            continue;
        }
        if !matches!(event, "step_update" | "result") || body.as_object().is_none() {
            return Err(INVALID.into());
        }
        let id = session.as_deref().ok_or(INVALID)?;
        for source in [&value, body] {
            if get_str(source, "conversation_id").is_some_and(|v| v != id) {
                return Err(INVALID.into());
            }
            if get_str(source, "model").is_some_and(|v| v != model) {
                return Err("AGY_MODEL_MISMATCH".into());
            }
        }
        if event == "result" {
            if get_str(body, "conversation_id").or_else(|| get_str(&value, "conversation_id"))
                != Some(id)
            {
                return Err(INVALID.into());
            }
            done = true;
        }
    }
    if done { Ok(()) } else { Err(INVALID.into()) }
}
