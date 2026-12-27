// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::input::{prepare_native, split_profile};
use super::output::model_cli_encode_delivery;
use super::run::model_cli_run_backend;
use sky::json::JsonValue;

pub(super) fn model_cli_run_delivery_backend(args: &[String]) -> i32 {
    let mut deliver_count = 0;
    let mut profile_count = 0;
    let mut filtered_args = Vec::with_capacity(args.len());
    let mut i = 0;

    while i < args.len() {
        if args[i] == "--deliver-native" {
            deliver_count += 1;
            i += 1;
        } else if args[i] == "--native-profile" {
            profile_count += 1;
            filtered_args.push(args[i].clone());
            if i + 1 < args.len() {
                filtered_args.push(args[i + 1].clone());
                i += 2;
            } else {
                i += 1;
            }
        } else {
            filtered_args.push(args[i].clone());
            i += 1;
        }
    }

    if deliver_count == 0 {
        return model_cli_run_backend(args);
    }

    let Ok(Some((profile, args))) = split_profile(&filtered_args) else {
        return invalid_arguments();
    };
    if deliver_count > 1 || profile_count != 1 {
        return invalid_arguments();
    }
    let req = match prepare_native(profile, &args) {
        Ok(request) => request,
        Err(err) => return startup_failure(err),
    };
    let run_res = sky::model_cli_runtime::run_native_delivery(
        &req.project,
        &req.sealed,
        &req.policy,
        req.inputs,
        req.state,
        &req.profile,
    );
    let (outcome, tools_used, terminal, delivery, delivery_error, exit_code) = match run_res {
        Ok(deliv_outcome) => {
            let model_ok = deliv_outcome.runtime.outcome.error.is_none();
            let delivery_ok = deliv_outcome.delivery_error.is_none()
                && deliv_outcome
                    .delivery
                    .as_ref()
                    .and_then(|d| match d {
                        JsonValue::Object(fields) => {
                            let mut status_applied = false;
                            let mut err_null = false;
                            for (k, v) in fields {
                                if k == "status" && v == &JsonValue::String("applied".to_string()) {
                                    status_applied = true;
                                }
                                if k == "error" && v == &JsonValue::Null {
                                    err_null = true;
                                }
                            }
                            Some(status_applied && err_null)
                        }
                        _ => None,
                    })
                    .unwrap_or(false);

            let code = if model_ok && delivery_ok { 0 } else { 1 };
            (
                deliv_outcome.runtime.outcome,
                deliv_outcome.runtime.tools_used,
                deliv_outcome.runtime.terminal,
                deliv_outcome.delivery,
                deliv_outcome.delivery_error,
                code,
            )
        }
        Err(err) => {
            let outcome = sky::model_loop::Outcome {
                messages: JsonValue::Null,
                turns: Vec::new(),
                error: Some(err.to_string()),
            };
            (
                outcome,
                0,
                false,
                None,
                Some("NATIVE_DELIVERY_NOT_ELIGIBLE".to_string()),
                2,
            )
        }
    };

    let (json, code) = render_delivery(
        outcome,
        tools_used,
        terminal,
        delivery,
        delivery_error,
        exit_code,
    );
    println!("{json}");
    code
}

const MAX_OUTPUT: usize = 4_194_304;

fn render_delivery(
    outcome: sky::model_loop::Outcome,
    tools_used: u64,
    terminal: bool,
    delivery: Option<JsonValue>,
    delivery_error: Option<String>,
    exit_code: i32,
) -> (String, i32) {
    let model_ok = outcome.error.is_none();
    if let Ok(json) = model_cli_encode_delivery(
        outcome,
        tools_used,
        terminal,
        delivery.as_ref(),
        delivery_error.as_deref(),
        MAX_OUTPUT,
    ) {
        return (json, exit_code);
    }

    // Publication may have completed. Dropping turn history must not
    // change the reported delivery outcome or hide a rollback warning.
    let mut report = JsonValue::Object(vec![
        ("ok".into(), JsonValue::Bool(false)),
        ("model_ok".into(), JsonValue::Bool(model_ok)),
        ("error".into(), JsonValue::String("OUTPUT_LIMIT".into())),
        (
            "delivery_error".into(),
            delivery_error
                .map(|code| {
                    if code.len() <= 128 {
                        code
                    } else {
                        "OUTPUT_LIMIT".into()
                    }
                })
                .map(JsonValue::String)
                .unwrap_or(JsonValue::Null),
        ),
        ("turns".into(), JsonValue::Array(Vec::new())),
        (
            "tools_used".into(),
            JsonValue::Number(tools_used.to_string()),
        ),
        ("terminal".into(), JsonValue::Bool(terminal)),
        ("delivery".into(), delivery.unwrap_or(JsonValue::Null)),
    ]);
    if sky::json::encoded_len(&report, MAX_OUTPUT, 64).is_none() {
        // The receipt alone can exceed the remaining budget. Copy only
        // bounded fields from the apply record and flag the partial receipt.
        let mut summary = vec![("truncated".into(), JsonValue::Bool(true))];
        if let Some(receipt) = report.get("delivery") {
            for key in ["status", "rollback", "revision"] {
                if let Some(value) = receipt.get(key).and_then(JsonValue::as_str)
                    && value.len() <= 128
                {
                    summary.push((key.into(), JsonValue::String(value.into())));
                }
            }
        }
        if let JsonValue::Object(fields) = &mut report
            && let Some((_, receipt)) = fields.iter_mut().find(|(key, _)| key == "delivery")
        {
            *receipt = JsonValue::Object(summary);
        }
    }
    (sky::json::stringify(&report), 1)
}

fn invalid_arguments() -> i32 {
    let outcome = sky::model_loop::Outcome {
        messages: JsonValue::Null,
        turns: Vec::new(),
        error: Some("INVALID_ARGUMENT".to_string()),
    };
    match model_cli_encode_delivery(
        outcome,
        0,
        false,
        None,
        Some("INVALID_ARGUMENT"),
        MAX_OUTPUT,
    ) {
        Ok(json) => {
            println!("{}", json);
            2
        }
        Err(_) => {
            println!(
                "{{\"ok\":false,\"model_ok\":false,\"error\":\"OUTPUT_LIMIT\",\"delivery\":null,\"delivery_error\":\"INVALID_ARGUMENT\",\"turns\":[],\"tools_used\":0,\"terminal\":false}}"
            );
            1
        }
    }
}
fn startup_failure(err_msg: &str) -> i32 {
    let outcome = sky::model_loop::Outcome {
        messages: JsonValue::Null,
        turns: Vec::new(),
        error: Some(err_msg.to_string()),
    };
    match model_cli_encode_delivery(
        outcome,
        0,
        false,
        None,
        Some("NATIVE_DELIVERY_NOT_ELIGIBLE"),
        MAX_OUTPUT,
    ) {
        Ok(json) => {
            println!("{}", json);
            2
        }
        Err(_) => {
            println!(
                "{{\"ok\":false,\"model_ok\":false,\"error\":\"OUTPUT_LIMIT\",\"delivery\":null,\"delivery_error\":\"NATIVE_DELIVERY_NOT_ELIGIBLE\",\"turns\":[],\"tools_used\":0,\"terminal\":false}}"
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sky::json::parse;

    fn transcript(turns: usize) -> sky::model_loop::Outcome {
        sky::model_loop::Outcome {
            messages: JsonValue::Null,
            turns: (0..turns)
                .map(|_| sky::one_turn::Outcome {
                    rejected_tool_turn: None,
                    content: None,
                    reasoning_content: None,
                    finish_reason: Some("tool_calls".into()),
                    usage: None,
                    tool_calls: vec![],
                    tool_results: vec![JsonValue::String("x".repeat(128 * 1024))],
                    error: None,
                })
                .collect(),
            error: None,
        }
    }

    #[test]
    fn oversized_transcript_keeps_actual_delivery_and_tool_count() {
        let receipt = parse(r#"{"applied_paths":["a.txt"],"error":null,"rollback":"not-needed","status":"applied"}"#).unwrap();
        let (json, code) =
            render_delivery(transcript(36), 36, false, Some(receipt.clone()), None, 0);
        assert_eq!(code, 1);
        assert!(json.len() <= MAX_OUTPUT);
        let report = parse(&json).unwrap();
        assert_eq!(report.get("error").unwrap().as_str(), Some("OUTPUT_LIMIT"));
        assert_eq!(report.get("delivery"), Some(&receipt), "{json}");
        assert_eq!(report.get("delivery_error"), Some(&JsonValue::Null));
        assert_eq!(report.get("ok"), Some(&JsonValue::Bool(false)));
        assert_eq!(report.get("model_ok"), Some(&JsonValue::Bool(true)));
        assert_eq!(
            report.get("tools_used"),
            Some(&JsonValue::Number("36".into()))
        );
        assert_eq!(report.get("turns").unwrap().as_array().unwrap().len(), 0);
    }

    #[test]
    fn oversized_receipt_retains_rollback_warning() {
        let mut receipt =
            parse(r#"{"status":"failed","rollback":"indeterminate","revision":"r1"}"#).unwrap();
        if let JsonValue::Object(fields) = &mut receipt {
            fields.push((
                "acceptance".into(),
                JsonValue::String("x".repeat(MAX_OUTPUT)),
            ));
        }
        let failure = "NATIVE_DELIVERY_APPLY_FAILED";
        let (json, code) = render_delivery(
            transcript(0),
            1,
            true,
            Some(receipt),
            Some(failure.into()),
            1,
        );
        assert_eq!(code, 1);
        assert!(json.len() <= MAX_OUTPUT);
        let report = parse(&json).unwrap();
        assert_eq!(
            report.get("delivery_error").unwrap().as_str(),
            Some(failure)
        );
        let compact = report.get("delivery").unwrap();
        assert_eq!(
            compact.get("rollback").unwrap().as_str(),
            Some("indeterminate")
        );
        assert_eq!(compact.get("status").unwrap().as_str(), Some("failed"));
        assert_eq!(compact.get("truncated"), Some(&JsonValue::Bool(true)));
        assert_eq!(report.get("terminal"), Some(&JsonValue::Bool(true)));
    }

    #[test]
    fn oversized_transcript_preserves_a_stop_before_delivery() {
        let reason = "NATIVE_DELIVERY_CANCELLED";
        let (json, code) = render_delivery(transcript(36), 36, false, None, Some(reason.into()), 1);
        assert_eq!(code, 1);
        let report = parse(&json).unwrap();
        assert_eq!(report.get("delivery"), Some(&JsonValue::Null));
        assert_eq!(report.get("delivery_error").unwrap().as_str(), Some(reason));
    }

    #[test]
    fn ordinary_delivery_retains_success_and_transcript() {
        let receipt = parse(r#"{"error":null,"status":"applied"}"#).unwrap();
        let (json, code) = render_delivery(transcript(1), 1, false, Some(receipt.clone()), None, 0);
        assert_eq!(code, 0);
        let report = parse(&json).unwrap();
        assert_eq!(report.get("ok"), Some(&JsonValue::Bool(true)));
        assert_eq!(report.get("delivery"), Some(&receipt));
        assert_eq!(report.get("turns").unwrap().as_array().unwrap().len(), 1);
    }
}
