// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::budget::PROTOCOL_ERROR;
use super::diagnostics::{DIAGNOSTIC_TOTAL_BYTES, project_check_diagnostic};
use super::fields::{pr_bool, pr_field};
use super::validation::{rv_ui_kind, validate};

use crate::json::JsonValue;
fn pp_obj_fields(v: &JsonValue) -> Result<&[(String, JsonValue)], &'static str> {
    match v {
        JsonValue::Object(fields) => Ok(fields.as_slice()),
        _ => Err(PROTOCOL_ERROR),
    }
}

pub(super) fn trusted_error_hint(
    call: &crate::stream_turn::ToolCall,
    code: &str,
    message: Option<&str>,
) -> Option<String> {
    #[cfg(feature = "study-atomic-edits")]
    if call.name == "code_change"
        && code == "PATCH_NOT_UNIQUE"
        && let Some(hint) = crate::atomic_edits::trusted_failure_message(&call.arguments, message)
    {
        return Some(hint);
    }
    if call.name == "code_change"
        && code == "INVALID_ARGUMENTS"
        && call.arguments.get("action").and_then(JsonValue::as_str) == Some("gltf_track")
    {
        return Some(crate::gltf_track::FORM.into());
    }
    if call.name == "code_compute" && code == "INVALID_ARGUMENTS" {
        return crate::model_compute::trusted_hint(message).map(str::to_string);
    }
    if call.name == "code_read" && code == "INVALID_ARGUMENTS" {
        if call.arguments.get("cursor").is_some() {
            return (call.arguments.get("start").is_some() || call.arguments.get("end").is_some())
                .then(|| crate::tool_text::CURSOR_RANGE_MESSAGE.to_owned());
        }
        let start = call.arguments.get("start")?.as_u64()?;
        return crate::tool_text::trusted_eof_message(message?, start);
    }
    match (call.name.as_str(), code) {
        ("code_read" | "code_search", "INVALID_UTF8") => Some(crate::tool_text::INVALID_UTF8_MESSAGE),
        ("code_read", "STALE_READ") => Some(crate::tool_text::STALE_CURSOR_MESSAGE),
        ("code_write", "STALE_READ") => Some("No bytes were written. Read the current file first. If the intended replacement still fits its contents, retry the same content. Reconcile any intervening changes before writing."),
        ("code_read" | "code_search", "DENIED") => Some(crate::tool_text::DENIED_READ_MESSAGE),
        ("code_write", "INVALID_ARGUMENTS")
            if call.arguments.get("content").and_then(JsonValue::as_str) == Some("")
                && message == Some(crate::session_change::EMPTY_WRITE_MESSAGE) =>
            Some(crate::session_change::EMPTY_WRITE_MESSAGE),
        ("code_write", "INVALID_ARGUMENTS") => Some(crate::session_change::WRITE_ARGUMENTS_MESSAGE),
        ("code_change", "INVALID_ARGUMENTS")
            if call.arguments.get("action").and_then(JsonValue::as_str) == Some("replace")
                && call.arguments.get("old").and_then(JsonValue::as_str).is_some()
                && call.arguments.get("path").and_then(JsonValue::as_str).is_some()
                && call.arguments.get("new").is_none()
                && message == Some(crate::session_change::MISSING_REPLACEMENT_MESSAGE) =>
            Some(crate::session_change::MISSING_REPLACEMENT_MESSAGE),
        #[cfg(feature = "study-atomic-edits")]
        ("code_change", "INVALID_ARGUMENTS") => Some(crate::session_change::EDIT_ARGUMENTS_MESSAGE),
        ("code_change", "PATCH_NOT_UNIQUE") => [
            crate::patch_text::REPLACE_EMPTY,
            crate::patch_text::REPLACE_NOT_FOUND,
            crate::patch_text::REPLACE_AMBIGUOUS,
        ].into_iter().find(|hint| Some(*hint) == message),
        _ => None,
    }.map(str::to_string)
}

pub fn project(
    call: &crate::stream_turn::ToolCall,
    result: &JsonValue,
    public_checks: &[String],
    max_bytes: usize,
) -> Result<JsonValue, &'static str> {
    validate(call, result, public_checks, max_bytes)?;
    if let Some(kind) = rv_ui_kind(&call.name)
        && crate::ui_guard::validate_tool_result(&call.id, kind, result).is_ok()
    {
        return Ok(result.clone());
    }
    let fields = pp_obj_fields(result)?;
    let ok_val = pr_field(fields, "ok")?;
    let is_ok = match ok_val {
        JsonValue::Bool(b) => *b,
        _ => return Err(PROTOCOL_ERROR),
    };
    if !is_ok {
        let id_val = pr_field(fields, "id")?.clone();
        let ok_ret = ok_val.clone();
        let code_val = pr_field(fields, "code")?.clone();
        if call.name == "code_run" && fields.len() == 7 {
            let command_val = pr_field(fields, "command")?.clone();
            let revision_val = pr_field(fields, "revision")?.clone();
            let capability_val = pr_field(fields, "capability")?.clone();
            let out = vec![
                ("id".to_string(), id_val),
                ("ok".to_string(), ok_ret),
                ("code".to_string(), code_val),
                ("command".to_string(), command_val),
                ("revision".to_string(), revision_val),
                ("capability".to_string(), capability_val),
            ];
            return Ok(JsonValue::Object(out));
        }
        let hint = trusted_error_hint(
            call,
            code_val.as_str().ok_or(PROTOCOL_ERROR)?,
            result.get("message").and_then(JsonValue::as_str),
        );
        let mut out = Vec::with_capacity(if hint.is_some() { 4 } else { 3 });
        out.push(("id".to_string(), id_val));
        out.push(("ok".to_string(), ok_ret));
        out.push(("code".to_string(), code_val));
        if let Some(hint) = hint {
            out.push(("message".to_string(), JsonValue::String(hint.to_string())));
        }
        return Ok(JsonValue::Object(out));
    }
    if call.name == "code_verify" {
        let id_val = pr_field(fields, "id")?.clone();
        let ok_ret = ok_val.clone();
        let checks_val = pr_field(fields, "checks")?;
        let receipts = match checks_val {
            JsonValue::Array(items) => items.as_slice(),
            _ => return Err(PROTOCOL_ERROR),
        };
        let mut pub_receipts = Vec::with_capacity(receipts.len());
        let mut diagnostic_budget = DIAGNOSTIC_TOTAL_BYTES;
        for rc in receipts {
            let rc_fields = pp_obj_fields(rc)?;
            let rc_id = pr_field(rc_fields, "id")?.clone();
            let rc_passed = pr_field(rc_fields, "passed")?.clone();
            let rc_cmd = pr_field(rc_fields, "command")?;
            let rc_cmd_fields = pp_obj_fields(rc_cmd)?;
            let rc_exit_code = pr_field(rc_cmd_fields, "exit_code")?.clone();
            let mut summary = Vec::with_capacity(3);
            summary.push(("id".to_string(), rc_id));
            summary.push(("passed".to_string(), rc_passed));
            summary.push(("exit_code".to_string(), rc_exit_code));
            if !pr_bool(pr_field(rc_fields, "passed")?)? {
                summary.push((
                    "diagnostic".to_string(),
                    project_check_diagnostic(rc_cmd, &mut diagnostic_budget)?,
                ));
            }
            pub_receipts.push(JsonValue::Object(summary));
        }
        let out = vec![
            ("id".to_string(), id_val),
            ("ok".to_string(), ok_ret),
            ("checks".to_string(), JsonValue::Array(pub_receipts)),
        ];
        return Ok(JsonValue::Object(out));
    }
    Ok(result.clone())
}
