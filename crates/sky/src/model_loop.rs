// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::{
    json::{self, JsonValue},
    model_client::{Client, Deadline},
    model_history, one_turn,
    worker_tools::Tools,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub const INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";
pub const CONTEXT_LIMIT: &str = "CONTEXT_LIMIT";
pub const TOOL_FAILED: &str = "TOOL_FAILED";
pub const SESSION_TERMINAL: &str = "SESSION_TERMINAL";
pub const PROTOCOL_ERROR: &str = "PROTOCOL_ERROR";
pub const TURN_BUDGET_EXCEEDED: &str = "TURN_BUDGET_EXCEEDED";
pub const NATIVE_SUBPROCESS_DENIED: &str = "NATIVE_SUBPROCESS_DENIED";
pub const NO_VERIFY_PROGRESS: &str = "NO_VERIFY_PROGRESS";
pub const CANCELLED: &str = "CANCELLED";
pub const DEADLINE_EXCEEDED: &str = "DEADLINE_EXCEEDED";
pub const INVALID_TURN: &str = "INVALID_TURN";
pub const OUTPUT_LIMIT: &str = "OUTPUT_LIMIT";

pub struct Limits {
    pub max_turns: usize,
    pub max_tool_calls: usize,
    pub max_context_bytes: usize,
}

pub struct Outcome {
    pub messages: JsonValue,
    pub turns: Vec<one_turn::Outcome>,
    pub error: Option<String>,
}

mod aggregate_review;
mod briefing;
mod character_review;
mod completion;
mod evidence;
mod history;
mod pressure;
mod recovery;
mod resume;
mod verification;

pub(crate) use briefing::broad_implementation;
use briefing::compile_briefing_messages;
use completion::*;
pub(crate) use history::REPEATED_READ_PREFIX;
use history::*;
pub use resume::run_resume;
#[cfg(feature = "study-source-prefill-core")]
#[path = "source_prefill.rs"]
pub(crate) mod source_prefill;

pub fn run(
    client: &Client,
    messages: &JsonValue,
    tools: &mut Tools,
    limits: Limits,
    deadline: impl Into<Deadline>,
    cancel: &AtomicBool,
) -> Outcome {
    run_with_feedback(client, messages, tools, limits, deadline, cancel, None)
}

pub fn run_with_feedback(
    client: &Client,
    messages: &JsonValue,
    tools: &mut Tools,
    limits: Limits,
    deadline: impl Into<Deadline>,
    cancel: &AtomicBool,
    feedback_state: Option<&std::path::Path>,
) -> Outcome {
    run_with_submission(
        client,
        messages,
        tools,
        limits,
        deadline,
        cancel,
        feedback_state.map_or(Submission::Optional, Submission::Parent),
    )
}

pub(crate) enum Submission<'a> {
    Optional,
    WorkspaceReport,
    Delegation,
    Parent(&'a std::path::Path),
}

mod correction;
mod turn;
use correction::Corrections;

/// The transcript is the single source of truth for consumed model turns.
/// A failed or rejected turn is recorded exactly once, even when it cannot
/// be added to the history sent to the model.
struct Session<'a> {
    limits: Limits,
    submission: Submission<'a>,
    messages: JsonValue,
    initial_messages: usize,
    turns: Vec<one_turn::Outcome>,
    used_calls: usize,
    notice: BudgetNotices,
    repair_hints: Vec<(usize, &'static str)>,
    corrections: Corrections,
    review_round: u64,
}

enum Next {
    Retry,
    Complete,
    Committed(ToolTurn),
}

type Step = Result<Next, String>;

pub(crate) fn run_with_submission(
    client: &Client,
    messages: &JsonValue,
    tools: &mut Tools,
    limits: Limits,
    deadline: impl Into<Deadline>,
    cancel: &AtomicBool,
    submission: Submission<'_>,
) -> Outcome {
    let deadline = deadline.into();
    tools.set_request_deadline(deadline);
    let mut session = Session {
        limits,
        submission,
        messages: JsonValue::Array(Vec::new()),
        initial_messages: 0,
        turns: Vec::new(),
        used_calls: 0,
        notice: BudgetNotices::default(),
        repair_hints: Vec::new(),
        corrections: Corrections::default(),
        review_round: 0,
    };
    let error = session.run(client, messages, tools, deadline, cancel).err();
    Outcome {
        messages: session.messages,
        turns: session.turns,
        error,
    }
}

impl Session<'_> {
    fn run(
        &mut self,
        client: &Client,
        initial: &JsonValue,
        tools: &mut Tools,
        deadline: Deadline,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        self.initialize(client, initial, tools, deadline, cancel)?;
        loop {
            let until = deadline.min(tools.deadline());
            let outcome = self.request(client, tools, until, cancel)?;
            let step = self.consume(&outcome, tools, until, cancel);
            self.turns.push(outcome);
            match step? {
                Next::Complete => return Ok(()),
                Next::Retry => continue,
                Next::Committed(turn) => {
                    let repair_hint = verification::review(&self.turns)?
                        .or_else(|| pressure::repeated_invalid_compute(&self.turns))
                        .or_else(|| pressure::check_after_investigation(&self.turns))
                        .or_else(|| {
                            pressure::before_first_edit(
                                &self.turns,
                                &tools.prepared().authority().draft,
                            )
                        })
                        .or_else(|| pressure::read_pressure(&self.turns));
                    if let ToolTurn::Verified { history_retained } = turn
                        && self.accept_submission(tools, until, cancel, history_retained)?
                    {
                        return Ok(());
                    }
                    self.require_next_turn(self.turns.len())?;
                    if let Some(hint) = self.final_submission_hint().or(repair_hint) {
                        // Only one reminder per round. A pending budget notice
                        // can be delivered on the following tool round trip.
                        verification::remember(&mut self.repair_hints, &self.messages, hint);
                        continue;
                    }
                    append_budget_notice(
                        &mut self.messages,
                        &self.limits,
                        self.turns.len(),
                        self.used_calls,
                        &mut self.notice,
                    );
                }
            }
        }
    }

    fn initialize(
        &mut self,
        client: &Client,
        messages: &JsonValue,
        tools: &mut Tools,
        deadline: Deadline,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        let limits = &self.limits;
        let effective_deadline = deadline.min(tools.deadline());
        if limits.max_turns > 40
            || (limits.max_tool_calls != usize::MAX && limits.max_tool_calls > 128)
            || !(1..=crate::sealed::MAX_CONTEXT_BUDGET as usize).contains(&limits.max_context_bytes)
        {
            return Err(INVALID_ARGUMENT.into());
        }
        model_history::validate_initial(messages, limits.max_context_bytes)?;
        let mut compiled = compile_briefing_messages(
            &tools.prepared().authority().draft,
            messages,
            crate::model_interface::duplicate_run(
                &tools.prepared().authority().draft,
                tools.prepared().policy(),
            ),
            client.economy(),
        );
        if matches!(self.submission, Submission::Parent(_)) {
            parent_completion_briefing(&mut compiled);
        }

        model_history::validate_compiled(&compiled, limits.max_context_bytes)?;
        self.initial_messages = compiled.as_array().ok_or(PROTOCOL_ERROR)?.len();
        self.messages = compiled;
        #[cfg(feature = "study-source-prefill-core")]
        {
            self.used_calls = source_prefill::run(
                &mut self.messages,
                tools,
                limits,
                effective_deadline,
                cancel,
                client.economy().prefill_sources,
                client.economy().prefill_references,
            )?;
        }
        #[cfg(not(feature = "study-source-prefill-core"))]
        let _ = (effective_deadline, cancel);
        Ok(())
    }

    // A previous percentage reminder may still show several turns or calls.
    // Use the last tool result to warn a worker that must submit explicitly.
    fn final_submission_hint(&self) -> Option<&'static str> {
        if matches!(self.submission, Submission::Optional) {
            return None;
        }
        match self.limits.max_tool_calls.checked_sub(self.used_calls) {
            Some(1) => {
                return Some(
                    "One tool call left. Only code_verify complete:true can submit a finished candidate within this budget. An edit plus verification costs two calls.",
                );
            }
            Some(2) => {
                return Some(
                    "Two tool calls left. If ready, submit with code_verify complete:true. A final edit and verification use both calls, even when combined. Keep all checks intact.",
                );
            }
            _ => {}
        }
        if self.limits.max_turns.checked_sub(self.turns.len()) == Some(1) {
            return Some(
                "Last model turn. Finish required edits and submit with code_verify complete:true in this batch. Keep all checks intact.",
            );
        }
        None
    }

    fn require_next_turn(&self, consumed: usize) -> Result<(), String> {
        if self.limits.max_turns != 0 && consumed >= self.limits.max_turns {
            return Err(TURN_BUDGET_EXCEEDED.into());
        }
        Ok(())
    }

    fn request(
        &mut self,
        client: &Client,
        tools: &mut Tools,
        until: Deadline,
        cancel: &AtomicBool,
    ) -> Result<one_turn::Outcome, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        if Instant::now() >= until {
            return Err(DEADLINE_EXCEEDED.into());
        }
        if tools.is_terminal() {
            return Err(SESSION_TERMINAL.into());
        }
        let remaining = match self.limits.max_tool_calls {
            usize::MAX => usize::MAX,
            cap => cap.saturating_sub(self.used_calls),
        };
        let number = self.turns.len() + 1;
        let started = turn::start(number, &self.messages);
        if !matches!(self.submission, Submission::Optional) && remaining == 0 {
            return Err("TOOL_BUDGET_EXCEEDED".into());
        }
        self.corrections.reserve_report_request()?;
        let outcome = one_turn::run_with_notices(
            client,
            &self.messages,
            tools,
            until,
            cancel,
            remaining,
            crate::model_wire::Notices {
                budget: self.notice.indices(),
                repairs: &self.repair_hints,
                limit: self.limits.max_context_bytes,
            },
        );
        turn::finish(number, started, &outcome);
        Ok(outcome)
    }

    fn consume(
        &mut self,
        turn: &one_turn::Outcome,
        tools: &Tools,
        until: Deadline,
        cancel: &AtomicBool,
    ) -> Step {
        if matches!(
            turn.error.as_deref(),
            Some(
                crate::tool_json_recovery::INVALID_TOOL_JSON
                    | crate::tool_json_recovery::INVALID_COMPLETE_POSITION
            )
        ) {
            return self.reject_batch(turn);
        }
        let draft = &tools.prepared().authority().draft;
        let selected = &draft.checks;
        let bytes = self.limits.max_context_bytes;
        let complete = crate::model_completion::verified(turn, selected);
        let result_budget = receipt_budget(complete, bytes);
        let mut projected_results =
            Vec::with_capacity(turn.tool_calls.len().min(turn.tool_results.len()));
        for (call, result) in turn.tool_calls.iter().zip(&turn.tool_results) {
            match crate::model_tool_result::project(call, result, selected, result_budget) {
                Ok(projected) => projected_results.push(projected),
                Err(error) => return self.invalid_history(error),
            }
        }
        if let Some(error) = &turn.error {
            return self.with_pressure_relief(|s, compact| s.correct_invalid(turn, error, compact));
        }
        if !recovery::results_accepted(
            turn,
            draft,
            bytes,
            self.turns.len(),
            &mut self.corrections.readonly_turn,
        ) {
            return Err(if cancel.load(Ordering::Acquire) {
                CANCELLED
            } else {
                TOOL_FAILED
            }
            .into());
        }
        let count = turn.tool_calls.len();
        if count != turn.tool_results.len() {
            return Err(PROTOCOL_ERROR.into());
        }
        if count == 0 {
            return self.with_pressure_relief(|s, _| s.on_text(turn));
        }
        self.used_calls = self.used_calls.checked_add(count).ok_or(PROTOCOL_ERROR)?;
        if tools.is_terminal() {
            return Err(SESSION_TERMINAL.into());
        }
        if !recovery::ids_match(turn) {
            return Err(PROTOCOL_ERROR.into());
        }
        let mut projected = Some(projected_results);
        let step = self.with_pressure_relief(|s, _| {
            let results = match projected.take() {
                Some(first) => first,
                None => pressure::compact_results(turn, selected, result_budget)?,
            };
            commit_projected_tool_turn(
                &mut s.notice,
                &mut s.messages,
                turn,
                results,
                complete,
                CommitLimits {
                    budget: bytes,
                    deadline: until,
                    cancel,
                },
            )
            .map(Next::Committed)
            .map_err(str::to_owned)
        });
        match step {
            Ok(decision) => Ok(decision),
            Err(error) => {
                if error == CONTEXT_LIMIT {
                    report_history_limit(&self.messages, bytes);
                }
                self.invalid_history(&error)
            }
        }
    }

    fn invalid_history(&mut self, error: &str) -> Step {
        if error == PROTOCOL_ERROR {
            self.messages = JsonValue::Array(Vec::new());
            self.notice.invalidate_cache();
        }
        Err(error.into())
    }

    fn accept_submission(
        &mut self,
        tools: &Tools,
        until: Deadline,
        cancel: &AtomicBool,
        history_retained: bool,
    ) -> Result<bool, String> {
        use crate::parent_feedback::{self, Decision};
        if history_retained && self.review_evidence(tools) {
            return Ok(false);
        }
        let Submission::Parent(state) = self.submission else {
            return Ok(true);
        };
        self.review_round += 1;
        let review_round = self.review_round;
        let results = &self.turns.last().ok_or(PROTOCOL_ERROR)?.tool_results;
        match parent_feedback::wait(state, review_round, tools, results, until, cancel)? {
            Decision::Accept => Ok(true),
            Decision::Reject => Err("PARENT_REJECTED".into()),
            Decision::Revise(feedback) => {
                let budget = self.limits.max_context_bytes;
                if !history_retained {
                    report_history_limit(&self.messages, budget);
                    return Err(CONTEXT_LIMIT.into());
                }
                let message = JsonValue::Object(vec![
                    ("role".into(), JsonValue::String("user".into())),
                    (
                        "content".into(),
                        JsonValue::String(format!(
                            "Parent review round {review_round}: {feedback}\nContinue this same task and workspace. Preserve scope and budgets. Re-run checks and finish with code_verify complete=true."
                        )),
                    ),
                ]);

                self.append_feedback(None, message)?;
                Ok(false)
            }
        }
    }
}
