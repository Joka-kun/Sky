// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Retry only recoverable turns. All attempts spend the original turn budget.
use super::*;

#[derive(Default)]
pub(super) struct Corrections {
    json: usize,
    invalid: usize,
    incomplete: usize,
    report_requests: Option<u8>,
    pub(super) readonly_turn: Option<usize>,
    pub(super) reviewed_evidence: bool,
}

impl Corrections {
    pub(super) fn reserve_report_request(&mut self) -> Result<(), String> {
        if let Some(left) = &mut self.report_requests {
            *left = left.checked_sub(1).ok_or("INCOMPLETE_SUBMISSION")?;
        }
        Ok(())
    }
}

impl Session<'_> {
    pub(super) fn reject_batch(&mut self, turn: &one_turn::Outcome) -> Step {
        let record = turn.rejected_tool_turn.as_ref().ok_or(PROTOCOL_ERROR)?;
        self.used_calls = self.used_calls.saturating_add(record.call_count());
        if self.corrections.json >= crate::tool_json_recovery::MAX_CORRECTIONS {
            return Err(record.limit_code().into());
        }
        self.require_next_turn(self.turns.len() + 1)?;
        if self.limits.max_tool_calls != usize::MAX && self.used_calls >= self.limits.max_tool_calls
        {
            return Err("TOOL_BUDGET_EXCEEDED".into());
        }
        let budget = self.limits.max_context_bytes;
        self.correct_history(|messages| append_rejected_json(messages, record, budget))?;
        self.corrections.json += 1;
        Ok(Next::Retry)
    }

    pub(super) fn on_text(&mut self, turn: &one_turn::Outcome) -> Step {
        let (reminder, limit) = match self.submission {
            Submission::Optional => return Ok(Next::Complete),
            Submission::Parent(_) => (PARENT_REMINDER, 2),
            Submission::Delegation => (DELEGATION_REMINDER, 1),
            Submission::WorkspaceReport => (REPORT_REMINDER, 1),
        };
        if self.corrections.incomplete >= limit {
            return Err("INCOMPLETE_SUBMISSION".into());
        }
        self.require_next_turn(self.turns.len() + 1)?;
        let budget = self.limits.max_context_bytes;
        self.correct_history(|messages| incomplete_completion(messages, turn, budget, reminder))?;
        if matches!(self.submission, Submission::WorkspaceReport) {
            self.corrections.report_requests = Some(2);
        }
        self.corrections.incomplete += 1;
        Ok(Next::Retry)
    }

    pub(super) fn correct_invalid(
        &mut self,
        previous: &one_turn::Outcome,
        error: &str,
        compact: bool,
    ) -> Step {
        if self.corrections.invalid >= 2
            || !previous.tool_calls.is_empty()
            || !previous.tool_results.is_empty()
        {
            return Err(error.into());
        }
        let is_output_limit = match (error, previous.finish_reason.as_deref()) {
            (INVALID_TURN, Some("tool_calls")) => false,
            (OUTPUT_LIMIT, Some("length")) => true,
            _ => return Err(error.into()),
        };
        self.require_next_turn(self.turns.len() + 1)?;
        let no_text = previous.content.as_deref().is_none_or(str::is_empty);
        let feedback_text = if is_output_limit && no_text {
            if self.corrections.invalid == 0 {
                "Output limit reached before any visible answer. No tools ran. Take one small concrete step now with a single valid tool call. Split large changes across turns. Finish with code_verify complete:true."
            } else {
                "Output limit reached again. No tools ran. Stop planning and make the smallest useful call immediately. Use existing evidence. If ready, submit with code_verify complete:true."
            }
        } else if is_output_limit {
            "The previous response exhausted the output budget before completing, and no tools were run. Continue from the committed state with a concise valid tool call. When the task is done, submit the current revision with code_verify complete:true."
        } else {
            "The previous tool-call turn was rejected before any tools ran. Return a valid call to an advertised tool using its exact schema. When the task is done, submit the current revision with code_verify complete:true."
        };
        let feedback_msg = JsonValue::Object(vec![
            ("role".to_string(), JsonValue::String("user".to_string())),
            (
                "content".to_string(),
                JsonValue::String(feedback_text.to_string()),
            ),
        ]);

        // Build the optional truncated-turn partial without touching
        // committed; error paths below still return it unmodified.
        // An empty message provides no continuity. Keep authentic provider
        // text where available, including reasoning-only continuations.
        let has_reasoning = previous
            .reasoning_content
            .as_deref()
            .is_some_and(|s| !s.is_empty());
        let partial_msg = if is_output_limit && (!no_text || has_reasoning) {
            let mut partial = vec![
                ("role".into(), JsonValue::String("assistant".into())),
                (
                    "content".into(),
                    if no_text && has_reasoning {
                        JsonValue::Null
                    } else {
                        JsonValue::String(previous.content.clone().unwrap_or_default())
                    },
                ),
            ];
            if let Some(reasoning) = &previous.reasoning_content {
                partial.push((
                    "reasoning_content".into(),
                    JsonValue::String(
                        if compact {
                            bounded_reasoning(reasoning, pressure::TAIL_BYTES)
                        } else {
                            committed_reasoning(reasoning)
                        }
                        .into_owned(),
                    ),
                ));
            }
            Some(JsonValue::Object(partial))
        } else {
            None
        };

        // A reasoning-only length stop has not executed a tool. If the
        // normal tail crowds out the correction, retry the atomic append
        // with a smaller authentic suffix. No extra model call or budget.
        // Never elide visible text, tool results or committed evidence.
        match self.append_feedback(partial_msg, feedback_msg.clone()) {
            Err(error)
                if error == CONTEXT_LIMIT
                    && is_output_limit
                    && previous.content.as_deref().is_none_or(str::is_empty) =>
            {
                let Some(reasoning) = previous.reasoning_content.as_deref() else {
                    return Err(error);
                };
                let std::borrow::Cow::Owned(tail) = bounded_reasoning(reasoning, 1024) else {
                    return Err(error);
                };
                let partial = JsonValue::Object(vec![
                    ("role".into(), JsonValue::String("assistant".into())),
                    ("content".into(), JsonValue::Null),
                    ("reasoning_content".into(), JsonValue::String(tail)),
                ]);
                self.append_feedback(Some(partial), feedback_msg)?;
            }
            result => result?,
        }
        self.corrections.invalid += 1;
        Ok(Next::Retry)
    }

    fn correct_history(
        &mut self,
        append: impl Fn(&JsonValue) -> Result<JsonValue, &'static str>,
    ) -> Result<(), &'static str> {
        match append(&self.messages) {
            Ok(messages) => {
                self.messages = messages;
                self.notice.invalidate_cache();
                Ok(())
            }
            Err(CONTEXT_LIMIT) => self
                .notice
                .without_reminders(&mut self.messages, |history| {
                    *history = append(history)?;
                    Ok(())
                }),
            Err(error) => Err(error),
        }
    }

    // Validate both additions before changing the transcript. A rejected
    // correction must leave committed messages byte-for-byte unchanged.
    pub(super) fn append_feedback(
        &mut self,
        partial: Option<JsonValue>,
        feedback: JsonValue,
    ) -> Result<(), String> {
        let budget = self.limits.max_context_bytes;
        append_feedback_tracked(
            &mut self.notice,
            &mut self.messages,
            partial,
            feedback,
            budget,
        )
        .map_err(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_retries_stop_exactly_at_the_limit() {
        let mut state = Corrections {
            report_requests: Some(2),
            ..Default::default()
        };
        for _ in 0..2 {
            state.reserve_report_request().unwrap();
        }
        for _ in 0..2 {
            assert_eq!(
                state.reserve_report_request().unwrap_err(),
                "INCOMPLETE_SUBMISSION"
            );
        }
    }

    fn delegation(messages: JsonValue) -> Session<'static> {
        Session {
            limits: Limits {
                max_turns: 32,
                max_tool_calls: 96,
                max_context_bytes: 4096,
            },
            submission: Submission::Delegation,
            initial_messages: messages.as_array().unwrap().len(),
            messages,
            turns: vec![],
            used_calls: 0,
            notice: BudgetNotices::default(),
            repair_hints: vec![],
            corrections: Corrections::default(),
            review_round: 0,
        }
    }

    #[test]
    fn submission_warning_reserves_verification_even_for_a_combined_edit() {
        let mut session = delegation(JsonValue::Array(vec![]));
        assert_eq!(session.final_submission_hint(), None);
        session.used_calls = 94;
        assert!(
            session
                .final_submission_hint()
                .unwrap()
                .contains("Two tool calls")
        );
        session.used_calls = 95;
        assert!(
            session
                .final_submission_hint()
                .unwrap()
                .contains("Only code_verify")
        );
        session.limits.max_tool_calls = usize::MAX;
        session.limits.max_turns = 1;
        assert!(
            session
                .final_submission_hint()
                .unwrap()
                .contains("Last model turn")
        );
        session.submission = Submission::Optional;
        assert_eq!(session.final_submission_hint(), None);
        session.submission = Submission::Delegation;
        session.limits.max_turns = 0;
        assert_eq!(session.final_submission_hint(), None);
    }

    #[test]
    fn feedback_displaces_only_runtime_notices_and_only_if_it_fits() {
        let task = json::parse(r#"[{"role":"user","content":"task"}]"#).unwrap();
        let mut session = delegation(task.clone());
        append_budget_notice(
            &mut session.messages,
            &session.limits,
            16,
            16,
            &mut session.notice,
        );
        let before = session.messages.clone();
        let feedback = JsonValue::String("я".repeat(220));
        let mut expected = task.as_array().unwrap().clone();
        expected.push(feedback.clone());
        let expected = JsonValue::Array(expected);
        session.limits.max_context_bytes = json::stringify(&expected).len() - 1;
        assert_eq!(
            session.append_feedback(None, feedback.clone()).unwrap_err(),
            CONTEXT_LIMIT
        );
        assert_eq!(session.messages, before);
        assert_eq!(session.notice.indices(), &[1]);
        session.limits.max_context_bytes += 1;
        session.append_feedback(None, feedback).unwrap();
        assert_eq!(session.messages, expected);
        assert!(session.notice.indices().is_empty());
    }

    #[test]
    fn correction_preserves_user_copy_of_a_runtime_reminder() {
        let mut session = delegation(JsonValue::Array(vec![]));
        append_budget_notice(
            &mut session.messages,
            &session.limits,
            16,
            16,
            &mut session.notice,
        );
        let user_copy = session.messages.clone();
        session.notice = BudgetNotices::default();
        append_budget_notice(
            &mut session.messages,
            &session.limits,
            16,
            16,
            &mut session.notice,
        );
        assert_eq!(session.notice.indices(), &[1]);
        session
            .correct_history(|history| {
                if history == &user_copy {
                    Ok(history.clone())
                } else {
                    Err(CONTEXT_LIMIT)
                }
            })
            .unwrap();
        assert_eq!(session.messages, user_copy);
        assert!(session.notice.indices().is_empty());
    }

    #[test]
    fn feedback_is_atomic_at_utf8_byte_boundary() {
        let original = JsonValue::Array(vec![JsonValue::Null]);
        let partial = JsonValue::String("я".into());
        let feedback = JsonValue::String("retry".into());
        let bytes = r#"[null,"я","retry"]"#.len();
        let mut session = Session {
            limits: Limits {
                max_turns: 2,
                max_tool_calls: 1,
                max_context_bytes: bytes - 1,
            },
            submission: Submission::Optional,
            messages: original.clone(),
            initial_messages: 1,
            turns: vec![],
            used_calls: 0,
            notice: BudgetNotices::default(),
            repair_hints: Vec::new(),
            corrections: Corrections::default(),
            review_round: 0,
        };
        assert_eq!(
            session
                .append_feedback(Some(partial.clone()), feedback.clone())
                .unwrap_err(),
            CONTEXT_LIMIT
        );
        assert_eq!(session.messages, original);
        session.limits.max_context_bytes = bytes;
        session
            .append_feedback(Some(partial.clone()), feedback.clone())
            .unwrap();
        assert_eq!(
            session.messages,
            JsonValue::Array(vec![JsonValue::Null, partial, feedback])
        );
    }
}
