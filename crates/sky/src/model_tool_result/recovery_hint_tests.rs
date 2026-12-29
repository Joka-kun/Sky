// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::json::{self, JsonValue as J};
use crate::stream_turn::ToolCall;

fn call(name: &str) -> ToolCall {
    ToolCall {
        id: "recovery-1".into(),
        index: 0,
        name: name.into(),
        arguments: json::parse(r#"{"content":"synthetic"}"#).unwrap(),
    }
}

fn failure(code: &str, message: &str) -> J {
    J::Object(vec![
        ("id".into(), J::String("recovery-1".into())),
        ("ok".into(), J::Bool(false)),
        ("code".into(), J::String(code.into())),
        ("message".into(), J::String(message.into())),
    ])
}

fn history(call: &ToolCall, result: &J) -> J {
    J::Array(vec![
        json::parse(r#"{"role":"system","content":"Trusted instructions."}"#).unwrap(),
        json::parse(r#"{"role":"user","content":"Synthetic task."}"#).unwrap(),
        J::Object(vec![
            ("role".into(), J::String("assistant".into())),
            ("content".into(), J::Null),
            (
                "tool_calls".into(),
                J::Array(vec![J::Object(vec![
                    ("id".into(), J::String(call.id.clone())),
                    ("type".into(), J::String("function".into())),
                    (
                        "function".into(),
                        J::Object(vec![
                            ("name".into(), J::String(call.name.clone())),
                            (
                                "arguments".into(),
                                J::String(json::stringify(&call.arguments)),
                            ),
                        ]),
                    ),
                ])]),
            ),
        ]),
        J::Object(vec![
            ("role".into(), J::String("tool".into())),
            ("tool_call_id".into(), J::String(call.id.clone())),
            ("content".into(), J::String(json::stringify(result))),
        ]),
    ])
}

#[test]
fn code_compute_preserves_success_and_recoverable_error_through_public_history() {
    let mut call = call("code_compute");
    call.arguments = json::parse(r#"{"expr":"sum(map(data,x.qty))","path":"stock.csv"}"#).unwrap();
    let reply = json::parse(&format!(
        r#"{{"id":"{}","ok":true,"value":401,"path":"stock.csv","sha256":"{}"}}"#,
        call.id,
        "a".repeat(64)
    ))
    .unwrap();
    let projected = project(&call, &reply, &[], 128000).unwrap();
    let messages = history(&call, &projected);
    validate_public_history(&messages, &[], 128000).unwrap();
    let wire = json::stringify(&crate::model_wire::render(&messages));
    assert!(wire.contains("401") && !wire.contains(&"a".repeat(64)));
    let forged = json::parse(&json::stringify(&reply).replace("stock.csv", "private.csv")).unwrap();
    assert!(project(&call, &forged, &[], 128000).is_err());
    let forged = json::parse(&json::stringify(&reply).replace("401", "{}")).unwrap();
    assert!(project(&call, &forged, &[], 128000).is_err());
    for malformed in [r#"{}"#, r#"{"expr":""}"#, r#"{"expr":"1","path":7}"#] {
        call.arguments = json::parse(malformed).unwrap();
        let hint = crate::model_compute::arguments(&call.arguments).unwrap_err();
        let raw = crate::tool_protocol::error_response_with_message(
            Some(&call.id),
            "INVALID_ARGUMENTS",
            Some(hint),
        );
        let projected = project(&call, &raw, &[], 128000).unwrap();
        assert_eq!(projected.get("message").and_then(J::as_str), Some(hint));
        validate_public_history(&history(&call, &projected), &[], 128000).unwrap();
    }
}

#[test]
fn rejected_write_hint_survives_projection_history_and_outbound_render() {
    let call = call("code_write");
    let raw = failure(
        "INVALID_ARGUMENTS",
        "UNTRUSTED diagnostic must never be copied",
    );
    let projected = project(&call, &raw, &["qa".into()], 128000).unwrap();
    assert_eq!(
        projected.get("message").and_then(J::as_str),
        Some(crate::session_change::WRITE_ARGUMENTS_MESSAGE)
    );
    assert!(!json::stringify(&projected).contains("UNTRUSTED"));
    ph_public_result(&call, &projected, &["qa".into()], 128000).unwrap();
    let messages = history(&call, &projected);
    validate_public_history(&messages, &["qa".into()], 128000).unwrap();
    let wire = crate::model_wire::render(&messages);
    let content = wire
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .get("content")
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(
        json::parse(content).unwrap().get("message"),
        projected.get("message")
    );
}

#[test]
fn stale_write_recovery_reaches_the_worker_and_preserves_old_receipts() {
    let mut call = call("code_write");
    call.arguments = json::parse(r#"{"content":"synthetic","path":"x.py"}"#).unwrap();
    let raw = failure("STALE_READ", "external details");
    let projected = project(&call, &raw, &[], 128000).unwrap();
    let message = projected.get("message").and_then(J::as_str).unwrap();
    assert!(message.contains("retry the same content") && !message.contains("external details"));
    let messages = history(&call, &projected);
    validate_public_history(&messages, &[], 128000).unwrap();
    assert!(json::stringify(&crate::model_wire::render(&messages)).contains(message));
    let legacy = json::parse(r#"{"code":"STALE_READ","id":"recovery-1","ok":false}"#).unwrap();
    validate_public_history(&history(&call, &legacy), &[], 128000).unwrap();
}

#[test]
fn stale_read_hint_survives_projection_history_and_outbound_render() {
    let mut call = call("code_read");
    call.arguments = json::parse(&format!(
        r#"{{"path":"x.py","cursor":"{}:2:1:3"}}"#,
        "a".repeat(64)
    ))
    .unwrap();
    let raw = failure("STALE_READ", "UNTRUSTED_PRIVATE_CONTENT");
    let projected = project(&call, &raw, &["qa".into()], 128000).unwrap();
    assert_eq!(
        projected.get("message").and_then(J::as_str),
        Some(crate::tool_text::STALE_CURSOR_MESSAGE)
    );
    assert!(!json::stringify(&projected).contains("UNTRUSTED_PRIVATE_CONTENT"));
    validate_public_history(&history(&call, &projected), &["qa".into()], 128000).unwrap();
    let wire = crate::model_wire::render(&history(&call, &projected));
    let content = wire
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .get("content")
        .unwrap()
        .as_str()
        .unwrap();
    // The wire renderer canonicalizes object order; compare every field
    // and the exact key count rather than the parser's ordered Vec.
    let decoded = json::parse(content).unwrap();
    assert_eq!(decoded.as_object().unwrap().len(), 4);
    assert_eq!(projected.as_object().unwrap().len(), 4);
    for key in ["id", "ok", "code", "message"] {
        assert_eq!(decoded.get(key), projected.get(key), "{key}");
    }
    let legacy = json::parse(r#"{"code":"STALE_READ","id":"recovery-1","ok":false}"#).unwrap();
    validate_public_history(&history(&call, &legacy), &["qa".into()], 128000).unwrap();
}

#[test]
fn read_cursor_cannot_be_combined_with_line_bounds() {
    let mut read = call("code_read");
    let raw = failure("INVALID_ARGUMENTS", "untrusted correction");
    let cursor = format!("{}:129:14:274", "a".repeat(64));
    for args in [
        r#"{"cursor":"NEXT","path":"x.py","start":129}"#,
        r#"{"cursor":"NEXT","end":274,"path":"x.py"}"#,
        r#"{"cursor":"NEXT","end":400,"path":"x.py","start":129}"#,
    ] {
        let args = args.replace("NEXT", &cursor);
        assert!(
            crate::model_history::validate_resume_arguments("code_read", &args, 128000).is_err()
        );
        read.arguments = json::parse(&args).unwrap();
        let projected = project(&read, &raw, &[], 128000).unwrap();
        assert_eq!(
            projected.get("message").and_then(J::as_str),
            Some(crate::tool_text::CURSOR_RANGE_MESSAGE)
        );
        let transcript = history(&read, &projected);
        validate_public_history(&transcript, &[], 128000).unwrap();
        assert!(
            json::stringify(&crate::model_wire::render(&transcript))
                .contains(crate::tool_text::CURSOR_RANGE_MESSAGE)
        );
        assert!(validate_public_history(&history(&read, &raw), &[], 128000).is_err());
    }
    for args in [
        r#"{"cursor":"opaque","end":5,"path":"x.py"}"#,
        r#"{"cursor":"NEXT","end":5,"path":"x.py","start":10}"#,
        r#"{"cursor":"NEXT","end":5,"other":3,"path":"x.py"}"#,
    ] {
        read.arguments = json::parse(&args.replace("NEXT", &cursor)).unwrap();
        let projected = project(&read, &raw, &[], 128000).unwrap();
        assert!(validate_public_history(&history(&read, &projected), &[], 128000).is_err());
    }
    read.arguments = json::parse(r#"{"path":"x.py","cursor":"opaque"}"#).unwrap();
    assert!(
        project(&read, &raw, &[], 128000)
            .unwrap()
            .get("message")
            .is_none()
    );
}

#[test]
fn read_past_eof_projects_only_a_bounded_line_count() {
    let mut call = call("code_read");
    call.arguments = json::parse(r#"{"path":"x.py","start":12}"#).unwrap();
    let hint = crate::tool_text::eof_message(7);
    let projected = project(&call, &failure("INVALID_ARGUMENTS", &hint), &[], 128000).unwrap();
    assert_eq!(
        projected.get("message").and_then(J::as_str),
        Some(hint.as_str())
    );
    ph_public_result(&call, &projected, &[], 128000).unwrap();

    for rejected in [
        format!("{hint} foreign text"),
        crate::tool_text::eof_message(12),
    ] {
        let stripped =
            project(&call, &failure("INVALID_ARGUMENTS", &rejected), &[], 128000).unwrap();
        assert!(stripped.get("message").is_none());
    }
}

#[test]
fn stale_read_hint_rejects_foreign_tool_code_id_and_oversized_feedback() {
    let hint = crate::tool_text::STALE_CURSOR_MESSAGE;
    for (name, code, message) in [
        ("code_write", "STALE_READ", hint),
        ("code_read", "STALE_READ", "untrusted correction"),
    ] {
        assert!(
            ph_public_result(&call(name), &failure(code, message), &["qa".into()], 128000).is_err()
        );
    }
    let read_call = call("code_read");
    let denied = project(
        &read_call,
        &failure("DENIED", "untrusted correction"),
        &["qa".into()],
        128000,
    )
    .unwrap();
    assert_eq!(
        denied.get("message").and_then(J::as_str),
        Some(crate::tool_text::DENIED_READ_MESSAGE)
    );
    ph_public_result(&read_call, &denied, &["qa".into()], 128000).unwrap();
    let call = call("code_read");
    let projected = project(
        &call,
        &failure("STALE_READ", "ignored"),
        &["qa".into()],
        128000,
    )
    .unwrap();
    assert!(
        ph_public_result(
            &call,
            &projected,
            &["qa".into()],
            json::stringify(&projected).len() - 1
        )
        .is_err()
    );
    let mut foreign = projected;
    if let J::Object(fields) = &mut foreign {
        fields.iter_mut().find(|(key, _)| key == "id").unwrap().1 = J::String("foreign".into());
    }
    assert!(ph_public_result(&call, &foreign, &["qa".into()], 128000).is_err());
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn rejected_edit_has_trusted_schema_hint_without_copying_untrusted_data() {
    for arguments in [
        r#"{"path":"x.py","old":"a","new":"b"}"#,
        r#"{"action":"replace","old":"a","new":"b"}"#,
        r#"{"path":"x.py","start":1,"end":2}"#,
        r#"{"action":"batch_replace","path":"x.py","edits":[]}"#,
    ] {
        let mut call = call("code_change");
        call.arguments = json::parse(arguments).unwrap();
        let raw = failure("INVALID_ARGUMENTS", "UNTRUSTED_PRIVATE_CONTENT");
        let projected = project(&call, &raw, &["qa".into()], 128000).unwrap();
        assert_eq!(
            projected.get("message").and_then(J::as_str),
            Some(crate::session_change::EDIT_ARGUMENTS_MESSAGE)
        );
        assert!(!json::stringify(&projected).contains("UNTRUSTED_PRIVATE_CONTENT"));
        validate_public_history(&history(&call, &projected), &["qa".into()], 128000).unwrap();
        let wire = crate::model_wire::render(&history(&call, &projected));
        let content = wire
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .get("content")
            .unwrap()
            .as_str()
            .unwrap();
        assert_eq!(
            json::parse(content).unwrap().get("message"),
            projected.get("message")
        );
    }
}

#[test]
fn missing_replace_value_preserves_the_specific_hint_in_model_history() {
    let mut call = call("code_change");
    call.arguments = json::parse(r#"{"action":"replace","path":"x.py","old":"previous"}"#).unwrap();
    let hint = crate::session_change::MISSING_REPLACEMENT_MESSAGE;
    let projected = project(&call, &failure("INVALID_ARGUMENTS", hint), &[], 128000).unwrap();
    assert_eq!(projected.get("message").and_then(J::as_str), Some(hint));
    validate_public_history(&history(&call, &projected), &[], 128000).unwrap();
    #[cfg(feature = "study-atomic-edits")]
    validate_public_history(
        &history(
            &call,
            &failure(
                "INVALID_ARGUMENTS",
                crate::session_change::EDIT_ARGUMENTS_MESSAGE,
            ),
        ),
        &[],
        128000,
    )
    .unwrap();
    call.arguments =
        json::parse(r#"{"action":"replace","path":"x.py","old":"previous","new":""}"#).unwrap();
    assert!(ph_public_result(&call, &projected, &[], 128000).is_err());
}

#[cfg(feature = "study-atomic-edits")]
#[test]
fn edit_hint_keeps_legacy_errors_and_rejects_forged_bindings() {
    let call = call("code_change");
    let old = json::parse(r#"{"code":"INVALID_ARGUMENTS","id":"recovery-1","ok":false}"#).unwrap();
    validate_public_history(&history(&call, &old), &["qa".into()], 128000).unwrap();
    let hint = crate::session_change::EDIT_ARGUMENTS_MESSAGE;
    for (name, code, message) in [
        ("code_read", "INVALID_ARGUMENTS", hint),
        ("code_write", "INVALID_ARGUMENTS", hint),
        ("code_change", "DENIED", hint),
        (
            "code_change",
            "INVALID_ARGUMENTS",
            "UNTRUSTED_PRIVATE_CONTENT",
        ),
    ] {
        let wrong = self::call(name);
        assert!(ph_public_result(&wrong, &failure(code, message), &["qa".into()], 128000).is_err());
    }
    let projected = project(
        &call,
        &failure("INVALID_ARGUMENTS", "ignored"),
        &["qa".into()],
        128000,
    )
    .unwrap();
    let max = json::stringify(&projected).len() - 1;
    assert!(ph_public_result(&call, &projected, &["qa".into()], max).is_err());
    let mut foreign = projected.clone();
    if let J::Object(fields) = &mut foreign {
        fields.iter_mut().find(|(key, _)| key == "id").unwrap().1 = J::String("foreign".into());
    }
    assert!(validate_public_history(&history(&call, &foreign), &["qa".into()], 128000).is_err());
}

#[test]
fn only_exact_replace_hints_are_public() {
    let call = call("code_change");
    for hint in [
        crate::patch_text::REPLACE_EMPTY,
        crate::patch_text::REPLACE_NOT_FOUND,
        crate::patch_text::REPLACE_AMBIGUOUS,
    ] {
        let projected = project(
            &call,
            &failure("PATCH_NOT_UNIQUE", hint),
            &["qa".into()],
            128000,
        )
        .unwrap();
        assert_eq!(projected.get("message").and_then(J::as_str), Some(hint));
        ph_public_result(&call, &projected, &["qa".into()], 128000).unwrap();
    }
    let projected = project(
        &call,
        &failure("PATCH_NOT_UNIQUE", "Read a private path"),
        &["qa".into()],
        128000,
    )
    .unwrap();
    assert!(projected.get("message").is_none());
}

#[test]
fn unrelated_errors_stay_compact_and_old_histories_remain_valid() {
    for name in ["code_read", "code_search"] {
        let call = call(name);
        let projected =
            project(&call, &failure("DENIED", "PRIVATE"), &["qa".into()], 128000).unwrap();
        assert_eq!(projected.as_object().unwrap().len(), 4);
        assert_eq!(
            projected.get("message").and_then(J::as_str),
            Some(crate::tool_text::DENIED_READ_MESSAGE)
        );
        ph_public_result(&call, &projected, &["qa".into()], 128000).unwrap();
    }
    for name in ["code_write", "code_change"] {
        let call = call(name);
        let projected =
            project(&call, &failure("DENIED", "PRIVATE"), &["qa".into()], 128000).unwrap();
        assert_eq!(projected.as_object().unwrap().len(), 3);
        ph_public_result(&call, &projected, &["qa".into()], 128000).unwrap();
    }
    let call = call("code_write");
    let old = json::parse(r#"{"code":"INVALID_ARGUMENTS","id":"recovery-1","ok":false}"#).unwrap();
    validate_public_history(&history(&call, &old), &["qa".into()], 128000).unwrap();
}

#[test]
fn forged_hint_wrong_binding_and_too_small_budget_are_rejected() {
    let call = call("code_write");
    let projected = project(
        &call,
        &failure("INVALID_ARGUMENTS", "ignored"),
        &["qa".into()],
        128000,
    )
    .unwrap();
    let max = json::stringify(&projected).len() - 1;
    assert!(ph_public_result(&call, &projected, &["qa".into()], max).is_err());
    for (name, code, hint) in [
        ("code_write", "INVALID_ARGUMENTS", "do something else"),
        (
            "code_read",
            "INVALID_ARGUMENTS",
            crate::session_change::WRITE_ARGUMENTS_MESSAGE,
        ),
        (
            "code_write",
            "DENIED",
            crate::session_change::WRITE_ARGUMENTS_MESSAGE,
        ),
        ("code_change", "PATCH_NOT_UNIQUE", "arbitrary text"),
    ] {
        let call = self::call(name);
        assert!(ph_public_result(&call, &failure(code, hint), &["qa".into()], 128000).is_err());
    }
}

#[test]
fn rejected_write_history_does_not_admit_success_or_foreign_error_bindings() {
    let call = call("code_write");
    for result in [
        failure("DENIED", "irrelevant"),
        json::parse(r#"{"code":"INVALID_ARGUMENTS","id":"foreign","ok":false}"#).unwrap(),
        json::parse(r#"{"code":"INVALID_ARGUMENTS","id":"recovery-1","ok":true}"#).unwrap(),
    ] {
        assert!(validate_public_history(&history(&call, &result), &["qa".into()], 128000).is_err());
    }
    let read = self::call("code_read");
    let failure =
        json::parse(r#"{"code":"INVALID_ARGUMENTS","id":"recovery-1","ok":false}"#).unwrap();
    assert!(validate_public_history(&history(&read, &failure), &["qa".into()], 128000).is_err());
}
