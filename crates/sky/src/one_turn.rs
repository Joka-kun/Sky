// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::{
    json::JsonValue,
    model_client::{Client, Deadline},
    turn_gate,
    worker_tools::Tools,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub struct Outcome {
    pub rejected_tool_turn: Option<crate::tool_json_recovery::RejectedTurn>,
    pub content: Option<String>,
    pub reasoning_content: Option<String>,
    pub finish_reason: Option<String>,
    pub usage: Option<JsonValue>,
    pub tool_calls: Vec<crate::stream_turn::ToolCall>,
    pub tool_results: Vec<JsonValue>,
    pub error: Option<String>,
}

fn check_failure(name: &str, result: &JsonValue) -> Option<&'static str> {
    (name == "code_verify"
        && result.get("ok").and_then(JsonValue::as_bool) == Some(false)
        && result.get("code").and_then(JsonValue::as_str)
            == Some(crate::checks::CHECK_EXECUTABLE_MISSING))
    .then_some(crate::checks::CHECK_EXECUTABLE_MISSING)
}

mod schema;
#[cfg(test)]
use crate::json;
use schema::{advertise_edit_actions, constrain_code_run_command_ids};
pub use schema::{tool_schema, tool_schema_with_ui};
pub fn run(
    client: &Client,
    messages: &JsonValue,
    tools: &mut Tools,
    deadline: impl Into<Deadline>,
    cancel: &AtomicBool,
) -> Outcome {
    run_with_tool_limit(client, messages, tools, deadline, cancel, usize::MAX)
}

pub fn run_with_tool_limit(
    client: &Client,
    messages: &JsonValue,
    tools: &mut Tools,
    deadline: impl Into<Deadline>,
    cancel: &AtomicBool,
    max_tool_calls: usize,
) -> Outcome {
    run_with_notices(
        client,
        messages,
        tools,
        deadline,
        cancel,
        max_tool_calls,
        crate::model_wire::Notices::default(),
    )
}

pub(crate) fn run_with_notices(
    client: &Client,
    messages: &JsonValue,
    tools: &mut Tools,
    deadline: impl Into<Deadline>,
    cancel: &AtomicBool,
    max_tool_calls: usize,
    notices: crate::model_wire::Notices<'_>,
) -> Outcome {
    let deadline: Deadline = deadline.into();
    let effective_deadline = deadline.min(tools.deadline());
    tools.set_request_deadline(deadline);

    if cancel.load(Ordering::Relaxed) {
        return Outcome {
            rejected_tool_turn: None,
            content: None,
            reasoning_content: None,
            finish_reason: None,
            usage: None,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some("CANCELLED".to_string()),
        };
    }

    if Instant::now() >= effective_deadline {
        return Outcome {
            rejected_tool_turn: None,
            content: None,
            reasoning_content: None,
            finish_reason: None,
            usage: None,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some("DEADLINE_EXCEEDED".to_string()),
        };
    }

    if tools.is_terminal() {
        return Outcome {
            rejected_tool_turn: None,
            content: None,
            reasoning_content: None,
            finish_reason: None,
            usage: None,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some("SESSION_TERMINAL".to_string()),
        };
    }

    let browser_enabled = tools.ui_enabled(crate::ui_guard::UiKind::Browser);
    let computer_enabled = tools.ui_enabled(crate::ui_guard::UiKind::Computer);
    let tools_arg = constrain_code_run_command_ids(
        tool_schema_with_ui(browser_enabled, computer_enabled),
        &tools.prepared().authority().draft.commands,
    );
    let mut tools_arg = tools_arg;
    crate::search_read::advertise(&mut tools_arg);
    if tools
        .prepared()
        .authority()
        .draft
        .write_scope
        .iter()
        .any(|p| p.ends_with(".gltf"))
    {
        advertise_edit_actions(&mut tools_arg, &["gltf_track"], "");
    }
    if tools
        .prepared()
        .authority()
        .draft
        .write_scope
        .iter()
        .any(|p| p.ends_with(".zip") || p.rsplit('/').next() == Some("SHA256SUMS"))
    {
        advertise_edit_actions(
            &mut tools_arg,
            &["zip", "sha256sums"],
            crate::archive_edit::FORM,
        );
    }
    if crate::model_interface::duplicate_run(
        &tools.prepared().authority().draft,
        tools.prepared().policy(),
    ) && let JsonValue::Array(items) = &mut tools_arg
    {
        items.retain(|tool| {
            tool.get("function")
                .and_then(|f| f.get("name"))
                .and_then(JsonValue::as_str)
                != Some("code_run")
        });
    }
    let draft = &tools.prepared().authority().draft;
    let mut protected_documents = draft.write_scope.clone();
    protected_documents.extend(
        draft
            .requirements
            .iter()
            .map(|requirement| requirement.source.clone()),
    );
    let policy = client.economy();
    let mut wire_messages = if policy.history_keep_turns.is_some() || !policy.documents.is_empty() {
        policy.project(messages, &protected_documents)
    } else {
        messages.clone()
    };
    if client.economy().lazy_tools {
        tools_arg = crate::model_economy::tools(
            &tools_arg,
            messages,
            crate::model_loop::broad_implementation(draft),
        );
    } else {
        crate::model_economy::order_eager_tools(&mut tools_arg);
    }
    notices.apply(&mut wire_messages);
    crate::model_wire::render_in_place(&mut wire_messages);
    #[cfg(feature = "study-source-prefill-core")]
    if !policy.prefill_sources
        && !policy.prefill_references
        && std::env::var("SKY_STUDY_PREFILL_CORE").as_deref() != Ok("1")
        && let Ok(path) = std::env::var("SKY_PREFIX_READ")
    {
        crate::model_loop::source_prefill::prefix_view(&mut wire_messages, &path);
    }
    crate::model_names::rename_messages(&mut wire_messages);
    let wire_tools = crate::model_names::tools(&tools_arg);
    let mut rejected = None;
    let model_started = std::time::Instant::now();
    let reply = client.complete_with_rejected_json(
        &wire_messages,
        &wire_tools,
        messages,
        effective_deadline,
        cancel,
        &mut rejected,
    );
    if crate::telemetry::enabled() {
        let (status, usage) = match &reply {
            Ok(turn) => ("received", turn.usage.as_ref()),
            Err(_) if rejected.is_some() => {
                ("rejected", rejected.as_ref().map(|record| &record.usage))
            }
            Err(_) => ("error", None),
        };
        crate::telemetry::emit(
            "model_response",
            &[
                ("status", JsonValue::String(status.into())),
                (
                    "elapsed_ms",
                    crate::telemetry::elapsed(model_started.elapsed()),
                ),
                ("usage", crate::telemetry::usage(usage)),
            ],
        );
    }
    let mut turn = match reply {
        Ok(t) => t,
        Err(err) => {
            if let Some(record) = rejected {
                let error = if record.call_count() > max_tool_calls {
                    "TOOL_BUDGET_EXCEEDED".to_string()
                } else {
                    err
                };
                return Outcome {
                    content: record
                        .assistant
                        .get("content")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string),
                    reasoning_content: record
                        .assistant
                        .get("reasoning_content")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string),
                    finish_reason: Some("tool_calls".into()),
                    usage: Some(record.usage.clone()),
                    tool_calls: Vec::new(),
                    tool_results: Vec::new(),
                    error: Some(error),
                    rejected_tool_turn: Some(record),
                };
            }
            return Outcome {
                rejected_tool_turn: None,
                content: None,
                reasoning_content: None,
                finish_reason: None,
                usage: None,
                tool_calls: Vec::new(),
                tool_results: Vec::new(),
                error: Some(err),
            };
        }
    };

    if cancel.load(Ordering::Relaxed) {
        return Outcome {
            rejected_tool_turn: None,
            content: Some(turn.content),
            reasoning_content: turn.reasoning_content,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some("CANCELLED".to_string()),
        };
    }

    if Instant::now() >= effective_deadline {
        return Outcome {
            rejected_tool_turn: None,
            content: Some(turn.content),
            reasoning_content: turn.reasoning_content,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some("DEADLINE_EXCEEDED".to_string()),
        };
    }

    if matches!(turn.finish_reason.as_str(), "content_filter" | "refusal") {
        let error = if turn.finish_reason == "refusal" {
            "MODEL_REFUSAL"
        } else {
            "CONTENT_FILTER"
        };
        return Outcome {
            rejected_tool_turn: None,
            content: None,
            reasoning_content: None,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some(error.into()),
        };
    }

    if turn.finish_reason == "length" {
        return Outcome {
            rejected_tool_turn: None,
            content: Some(turn.content),
            reasoning_content: turn.reasoning_content,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some("OUTPUT_LIMIT".to_string()),
        };
    }

    if crate::model_names::restore(&mut turn, &wire_tools).is_err() {
        return Outcome {
            rejected_tool_turn: None,
            content: Some(turn.content),
            reasoning_content: turn.reasoning_content,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some("INVALID_TURN".to_string()),
        };
    }

    if let Err(e) = turn_gate::validate(&turn) {
        return Outcome {
            rejected_tool_turn: None,
            content: Some(turn.content),
            reasoning_content: turn.reasoning_content,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some(e.to_string()),
        };
    }

    if turn.tool_calls.len() > max_tool_calls {
        return Outcome {
            rejected_tool_turn: None,
            content: Some(turn.content),
            reasoning_content: turn.reasoning_content,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some("TOOL_BUDGET_EXCEEDED".to_string()),
        };
    }

    if turn.tool_calls.is_empty() {
        return Outcome {
            rejected_tool_turn: None,
            content: Some(turn.content),
            reasoning_content: turn.reasoning_content,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: None,
        };
    }

    match turn_gate::dispatch(&turn, tools, cancel) {
        Ok(mut results) => {
            if let Err(e) =
                crate::search_read::extend(&mut turn, &mut results, tools, cancel, max_tool_calls)
            {
                return Outcome {
                    rejected_tool_turn: None,
                    content: Some(turn.content),
                    reasoning_content: turn.reasoning_content,
                    finish_reason: Some(turn.finish_reason),
                    usage: turn.usage,
                    tool_calls: Vec::new(),
                    tool_results: Vec::new(),
                    error: Some(e.into()),
                };
            }
            for (call, result) in turn.tool_calls.iter().zip(&results) {
                crate::telemetry::tool(call, result);
            }
            let error = turn
                .tool_calls
                .iter()
                .zip(&results)
                .find_map(|(call, result)| check_failure(&call.name, result))
                .map(|code| {
                    if cancel.load(Ordering::Acquire) {
                        "CANCELLED"
                    } else {
                        code
                    }
                    .to_owned()
                });
            Outcome {
                rejected_tool_turn: None,
                content: Some(turn.content),
                reasoning_content: turn.reasoning_content,
                finish_reason: Some(turn.finish_reason),
                usage: turn.usage,
                tool_calls: turn.tool_calls,
                tool_results: results,
                error,
            }
        }
        Err(e) => Outcome {
            rejected_tool_turn: None,
            content: Some(turn.content),
            reasoning_content: turn.reasoning_content,
            finish_reason: Some(turn.finish_reason),
            usage: turn.usage,
            tool_calls: Vec::new(),
            tool_results: Vec::new(),
            error: Some(e.to_string()),
        },
    }
}

#[cfg(test)]
mod check_failure_tests {
    use super::*;

    #[test]
    fn only_a_confirmed_missing_acceptance_executable_ends_the_turn() {
        let code = crate::checks::CHECK_EXECUTABLE_MISSING;
        let result = crate::tool_protocol::error_response(Some("verify"), code);
        let call = crate::stream_turn::ToolCall {
            index: 0,
            id: "verify".into(),
            name: "code_verify".into(),
            arguments: json::parse(r#"{"checks":["acceptance"]}"#).unwrap(),
        };
        assert!(
            crate::model_tool_result::validate(&call, &result, &["acceptance".into()], 192_000)
                .is_ok()
        );
        assert_eq!(check_failure(&call.name, &result), Some(code));
        assert_eq!(check_failure("code_run", &result), None);
        let failed_test = json::parse(r#"{"ok":true,"passed":false,"exit_code":127}"#).unwrap();
        assert_eq!(check_failure(&call.name, &failed_test), None);
    }
}
