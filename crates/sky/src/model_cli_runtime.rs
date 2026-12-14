// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::{
    envelope, json::JsonValue, model_cli_input::Inputs, model_client::Client, model_loop,
    model_request, native_fs::Root, private_state, sealed::Policy, worker_tools::Tools,
    workspace::Prepared,
};

pub const INVALID_INPUT: &str = "INVALID_INPUT";
pub const CANCELLED: &str = "CANCELLED";

fn rooted_open_os_error(error: &str) -> Option<u32> {
    // The Windows rooted filesystem propagates this Win32 error as a String.
    let (_, code) = error
        .strip_prefix("NT rooted open failed: ")?
        .rsplit_once(" (os error ")?;
    code.strip_suffix(')')?.parse().ok()
}

/// Report a startup failure to the local diagnostic log while keeping the
/// public result code unchanged. Never write the underlying error text: it
/// can contain paths or other task and environment data.
pub fn report_startup_failure(stage: &'static str, error: &str) -> &'static str {
    let mut stderr = io::stderr().lock();
    if let Some(code) = rooted_open_os_error(error) {
        let _ = writeln!(
            stderr,
            r#"{{"event":"worker_startup_failed","stage":"{stage}","cause":"NT_ROOTED_OPEN","os_error":{code}}}"#
        );
    } else {
        match error {
            crate::model_client::ERR_MISSING_CREDENTIAL
            | crate::model_client::ERR_INVALID_CREDENTIAL => {
                let _ = writeln!(
                    stderr,
                    r#"{{"event":"worker_startup_failed","stage":"{stage}","cause":"{error}"}}"#
                );
            }
            _ => {
                let _ = writeln!(
                    stderr,
                    r#"{{"event":"worker_startup_failed","stage":"{stage}"}}"#
                );
            }
        }
    }
    INVALID_INPUT
}

pub struct Outcome {
    pub outcome: model_loop::Outcome,
    pub tools_used: u64,
    pub terminal: bool,
}

pub fn run(
    project: &Path,
    sealed: &str,
    policy: &Policy,
    inputs: Inputs,
    state: &Path,
) -> Result<Outcome, &'static str> {
    // 1. Validate envelope and request before credential/state/network
    let validated = envelope::validate(project, sealed, policy)
        .map_err(|e| report_startup_failure("validate_envelope", &e))?;

    let request =
        model_request::validate(&inputs.request, &validated.draft.budgets, &policy.budgets)
            .map_err(|e| {
                if e == model_loop::CONTEXT_LIMIT {
                    model_loop::CONTEXT_LIMIT
                } else {
                    report_startup_failure("validate_request", e)
                }
            })?;

    // Pre-cancel returns runtime Outcome.error CANCELLED, used 0, terminal true, no HTTP
    if request.cancelled {
        return Ok(Outcome {
            outcome: model_loop::Outcome {
                messages: JsonValue::Null,
                turns: Vec::new(),
                error: Some(CANCELLED.to_string()),
            },
            tools_used: 0,
            terminal: true,
        });
    }

    // 2. Open client (ONLY secret reader)

    let ui_adapters = ui_runtime_load_and_attach().inspect_err(|error| {
        report_startup_failure("load_ui_adapters", error);
    })?;

    let client =
        Client::open(inputs.config).map_err(|e| report_startup_failure("open_model_client", &e))?;

    let ToolSession {
        mut tools,
        cancelled_flag,
        _guard,
    } = open_tools(project, sealed, policy, state)?;
    // 5. Calculate deadline: min(now + timeout, tools.deadline())
    let requested_deadline = crate::model_client::Deadline::after_millis(request.timeout_ms)
        .ok_or_else(|| report_startup_failure("create_request_deadline", ""))?;
    let deadline = requested_deadline.min(tools.deadline());

    // 6. Run model_loop once
    ui_runtime_install_adapters(&mut tools, ui_adapters).inspect_err(|error| {
        report_startup_failure("install_ui_adapters", error);
    })?;

    let mut outcome = model_loop::run_with_submission(
        &client,
        request.messages,
        &mut tools,
        request.limits,
        deadline,
        &cancelled_flag,
        model_loop::Submission::new(
            request.parent_feedback.then_some(state),
            request.require_report,
        ),
    );

    record_verification(&mut outcome, &tools, state, &validated.draft.checks);
    let tools_used = tools.used();
    let terminal = tools.is_terminal();

    Ok(Outcome {
        outcome,
        tools_used,
        terminal,
    })
}

pub struct NativeDeliveryOutcome {
    pub runtime: Outcome,
    pub delivery: Option<crate::json::JsonValue>,
    pub delivery_error: Option<String>,
}

const NATIVE_JOURNAL_FAILED: &str = "NATIVE_JOURNAL_FAILED";

const NATIVE_SESSION_QUARANTINED: &str = "NATIVE_SESSION_QUARANTINED";

mod cancellation;
use cancellation::CancelObserverGuard;
use cancellation::spawn_cancel_observer;

mod supervision;
use supervision::NativeRuntimeOwner;

mod native;
pub use native::run_native;
pub(crate) use native::run_protected_check_native;

mod delivery;
pub use delivery::run_native_delivery;

mod ui;
use ui::ui_runtime_install_adapters;
use ui::ui_runtime_load_and_attach;

mod imported;
pub use imported::verify_import;

struct ToolSession {
    tools: Tools<'static, 'static>,
    cancelled_flag: Arc<AtomicBool>,
    _guard: cancellation::CancelObserverGuard,
}
fn open_tools(
    project: &Path,
    sealed: &str,
    policy: &Policy,
    state: &Path,
) -> Result<ToolSession, &'static str> {
    let root = Root::open(project).map_err(|e| report_startup_failure("open_project_root", &e))?;
    let session_private = private_state::create(&root, state)
        .map_err(|e| report_startup_failure("create_private_state", &e))?;

    let prepared_path = state.join("prepared");
    let session_path = state.join("session");

    let prepared = Prepared::open(project, sealed, policy, &prepared_path)
        .map_err(|e| report_startup_failure("prepare_workspace", &e))?;
    let tools = Tools::open(prepared, &session_path)
        .map_err(|e| report_startup_failure("open_worker_tools", &e))?;

    // Watch only the pinned cancellation marker.
    let cancel_initial = session_private
        .create("cancel", b"0", 0o600)
        .map_err(|e| report_startup_failure("create_cancel_file", &e))?;

    let pinned_dev = cancel_initial.dev;
    let pinned_inode = cancel_initial.inode;

    let (cancelled_flag, _guard) =
        spawn_cancel_observer(session_private, pinned_dev, pinned_inode, None)
            .map_err(|_| report_startup_failure("start_cancel_observer", ""))?;

    Ok(ToolSession {
        tools,
        cancelled_flag,
        _guard,
    })
}

fn record_verification(
    outcome: &mut model_loop::Outcome,
    tools: &Tools,
    state: &Path,
    checks: &[String],
) {
    if outcome.error.is_none()
        && let Some(turn) = outcome
            .turns
            .last()
            .filter(|turn| crate::model_completion::verified(turn, checks))
    {
        let proof = turn
            .tool_results
            .last()
            .and_then(|verification| verification.get("revision").and_then(JsonValue::as_str))
            .ok_or_else(|| "Missing verification revision".to_string())
            .and_then(|revision| {
                let receipt = tools.candidate_receipt(revision)?;
                Root::open(state)?.create(
                    "VERIFIED-CANDIDATE.json",
                    crate::json::stringify(&receipt).as_bytes(),
                    0o600,
                )
            });
        if proof.is_err() {
            outcome.error = Some("INTEGRITY_ERROR".to_string());
        }
    }
}
