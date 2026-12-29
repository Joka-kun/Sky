// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::json::JsonValue;

// Accepts only the rejected `code_change` call that failed because the
// edit was submitted without its replacement text, so the model can add it.
fn is_missing_replacement_correction(arguments: &JsonValue, result: &JsonValue) -> bool {
    let fields = match arguments.as_object() {
        Some(fields) => fields,
        None => return false,
    };
    if fields.len() != 3 {
        return false;
    }
    if arguments.get("action").and_then(JsonValue::as_str) != Some("replace") {
        return false;
    }
    if arguments.get("path").and_then(JsonValue::as_str).is_none() {
        return false;
    }
    if arguments.get("old").and_then(JsonValue::as_str).is_none() {
        return false;
    }
    result.get("message").and_then(JsonValue::as_str)
        == Some(crate::session_change::MISSING_REPLACEMENT_MESSAGE)
}

// A mixed range and cursor is still rejected at dispatch. Keep its failure
// in history only if both parts are valid separately and match our hint.
fn cursor_range_rejection(arguments: &JsonValue, result: &JsonValue, max_bytes: usize) -> bool {
    if result.get("message").and_then(JsonValue::as_str)
        != Some(crate::tool_text::CURSOR_RANGE_MESSAGE)
        || (arguments.get("start").is_none() && arguments.get("end").is_none())
        || !arguments
            .get("cursor")
            .and_then(JsonValue::as_str)
            .is_some_and(|s| crate::tool_text::ReadCursor::parse(s).is_ok())
    {
        return false;
    }
    let JsonValue::Object(mut range) = arguments.clone() else {
        return false;
    };
    range.retain(|(k, _)| k != "cursor");
    super::validate_resume_arguments(
        "code_read",
        &crate::json::stringify(&JsonValue::Object(range)),
        max_bytes,
    )
    .is_ok()
}

// A rejected call stays in history so the model can correct it.
pub(super) fn rejected_call_kept(
    fn_name: &str,
    fn_args: &str,
    tc_id: &str,
    call_idx: usize,
    result: Option<&JsonValue>,
    max_bytes: usize,
) -> bool {
    match fn_name {
        "code_write" | "code_compute" | "code_change" | "code_read" => {}
        _ => return false,
    }

    let res_msg = match result {
        Some(msg) => msg,
        None => return false,
    };
    if res_msg.get("role").and_then(JsonValue::as_str) != Some("tool") {
        return false;
    }
    if res_msg.get("tool_call_id").and_then(JsonValue::as_str) != Some(tc_id) {
        return false;
    }
    let content = match res_msg.get("content").and_then(JsonValue::as_str) {
        Some(content) => content,
        None => return false,
    };
    let arguments = match crate::json::parse(fn_args) {
        Ok(arguments) => arguments,
        Err(_) => return false,
    };
    let result = match crate::json::parse(content) {
        Ok(result) => result,
        Err(_) => return false,
    };
    if crate::json::stringify(&result) != content {
        return false;
    }
    if result.get("ok") != Some(&JsonValue::Bool(false))
        || result.get("code").and_then(JsonValue::as_str) != Some("INVALID_ARGUMENTS")
    {
        return false;
    }
    let sorted = match arguments.as_object() {
        Some(fields) => fields.windows(2).all(|pair| pair[0].0 < pair[1].0),
        None => return false,
    };
    if !sorted {
        return false;
    }

    let call = crate::stream_turn::ToolCall {
        index: call_idx as u64,
        id: tc_id.to_string(),
        name: fn_name.to_string(),
        arguments,
    };

    if crate::json::stringify(&call.arguments) != fn_args {
        return false;
    }
    if fn_name == "code_read"
        && (fn_args.len() > max_bytes
            || !cursor_range_rejection(&call.arguments, &result, max_bytes))
    {
        return false;
    }
    if !cfg!(feature = "study-atomic-edits")
        && fn_name == "code_change"
        && !is_missing_replacement_correction(&call.arguments, &result)
    {
        return false;
    }
    crate::model_tool_result::ph_public_result(&call, &result, &[], max_bytes).is_ok()
}

#[cfg(all(test, not(feature = "study-atomic-edits")))]
mod tests {
    use super::*;

    #[test]
    fn correction_is_bound_to_the_failed_call_and_exact_fields() {
        let args = r#"{"action":"replace","old":"before","path":"x"}"#;
        let result = crate::tool_protocol::error_response_with_message(
            Some("edit"),
            "INVALID_ARGUMENTS",
            Some(crate::session_change::MISSING_REPLACEMENT_MESSAGE),
        );
        let msg = JsonValue::Object(vec![
            ("role".into(), JsonValue::String("tool".into())),
            ("tool_call_id".into(), JsonValue::String("edit".into())),
            (
                "content".into(),
                JsonValue::String(crate::json::stringify(&result)),
            ),
        ]);
        let kept = |raw, id| rejected_call_kept("code_change", raw, id, 0, Some(&msg), 128000);
        assert!(kept(args, "edit"));
        assert!(!kept(args, "other"));
        assert!(!kept(
            r#"{"action":"replace","extra":0,"old":"before","path":"x"}"#,
            "edit"
        ));
        assert!(!kept(
            r#"{"action":"replace","new":"","old":"before","path":"x"}"#,
            "edit"
        ));
        assert!(!kept(r#"{"action":"replace","old":1,"path":"x"}"#, "edit"));
        assert!(!kept(
            r#"{"path":"x","action":"replace","old":"before"}"#,
            "edit"
        ));
    }
}
