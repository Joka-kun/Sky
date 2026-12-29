// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! A second, local history admission on overflow. Never reissue a tool or model call.
use super::*;

pub(super) const TAIL_BYTES: usize = 2048;

impl Session<'_> {
    // Call only for atomic history operations. Budget checks, tool execution
    // and call accounting stay outside. The normal path never clones history.
    pub(super) fn with_pressure_relief(
        &mut self,
        mut admit: impl FnMut(&mut Self, bool) -> Step,
    ) -> Step {
        match admit(self, false) {
            Err(error) if error == CONTEXT_LIMIT => {}
            other => return other,
        }
        let original = self.messages.clone();
        if let JsonValue::Array(items) = &mut self.messages {
            for message in items.iter_mut().skip(self.initial_messages) {
                if message.get("role").and_then(JsonValue::as_str) == Some("assistant")
                    && let JsonValue::Object(fields) = message
                    && let Some((_, JsonValue::String(text))) =
                        fields.iter_mut().find(|(k, _)| k == "reasoning_content")
                    && let std::borrow::Cow::Owned(tail) = bounded_reasoning(text, TAIL_BYTES)
                {
                    *text = tail;
                }
            }
        }
        self.notice.invalidate_cache();
        let result = admit(self, true);
        if result.is_err() {
            self.messages = original;
            self.notice.invalidate_cache();
        }
        result
    }
}

// A large search batch can overflow even with no older reads left. Bound
// only its model-facing excerpts. Raw receipts retain every byte for audit.
pub(super) fn compact_results(
    turn: &one_turn::Outcome,
    checks: &[String],
    budget: usize,
) -> Result<Vec<JsonValue>, String> {
    turn.tool_calls
        .iter()
        .zip(&turn.tool_results)
        .map(|(call, raw)| {
            let mut result = crate::model_tool_result::project(call, raw, checks, budget)?;
            if call.name == "code_search"
                && result.get("ok").and_then(JsonValue::as_bool) == Some(true)
                && let JsonValue::Object(fields) = &mut result
                && let Some((_, JsonValue::String(text))) =
                    fields.iter_mut().find(|(key, _)| key == "text")
                && text.len() > 2048
            {
                text.truncate(text.floor_char_boundary(2048));
                text.push_str(
                    "\n[Search excerpt truncated for context. Narrow the query or path.]",
                );
                let (_, truncated) = fields
                    .iter_mut()
                    .find(|(key, _)| key == "truncated")
                    .ok_or(PROTOCOL_ERROR)?;
                *truncated = JsonValue::Bool(true);
            }
            Ok(result)
        })
        .collect()
}

// Look only at validated outcomes. Never copy input, arguments or provider
// text into the guidance. Successful calculations, edits and checks reset the streak.
pub(super) fn repeated_invalid_compute(turns: &[one_turn::Outcome]) -> Option<&'static str> {
    let calls = turns
        .iter()
        .rev()
        .flat_map(|t| t.tool_calls.iter().zip(&t.tool_results).rev());
    let mut failures = 0;
    for (index, (call, result)) in calls.take(8).enumerate() {
        if result.get("ok").and_then(JsonValue::as_bool) == Some(true)
            && matches!(
                call.name.as_str(),
                "code_compute" | "code_change" | "code_write" | "code_verify"
            )
        {
            break;
        }
        if call.name == "code_compute"
            && result.get("ok").and_then(JsonValue::as_bool) == Some(false)
            && result.get("code").and_then(JsonValue::as_str) == Some("INVALID_ARGUMENTS")
        {
            failures += 1;
        } else if index == 0 {
            return None;
        }
    }
    match failures {
        2 => Some(
            "Repeated invalid code_compute calls. Check its schema and the last error. Each call starts fresh. Try a single small expression with a granted input or use the existing evidence and move on. Reserve calls for editing and verification.",
        ),
        4 => Some(
            "Change the calculation strategy. Use a minimal valid example before extending it. Use map(list,expr) with x,i or map(list,name,expr) to keep outer variables. fold(list,init,expr) binds acc,x,i. Keep formulas separate from SQL. Only non-recursive CTEs. Pass path each time data is needed.",
        ),
        _ => None,
    }
}

// Long investigations sometimes restart after the first patch. Suggest a
// check before another broad scan. Verification and submission stay explicit.
pub(super) fn check_after_investigation(turns: &[one_turn::Outcome]) -> Option<&'static str> {
    let (latest, earlier) = turns.split_last()?;
    let edited = |t: &one_turn::Outcome| {
        t.tool_calls
            .iter()
            .zip(&t.tool_results)
            .any(|(call, result)| {
                matches!(call.name.as_str(), "code_change" | "code_write")
                    && result.get("ok").and_then(JsonValue::as_bool) == Some(true)
            })
    };
    if !edited(latest)
        || earlier.iter().any(edited)
        || turns
            .iter()
            .flat_map(|t| &t.tool_calls)
            .any(|c| c.name == "code_verify")
        || latest
            .tool_results
            .iter()
            .any(|r| r.get("ok").and_then(JsonValue::as_bool) != Some(true))
    {
        return None;
    }
    let inspected = earlier
        .iter()
        .flat_map(|t| &t.tool_calls)
        .filter(|c| matches!(c.name.as_str(), "code_read" | "code_search"))
        .take(24)
        .count();
    (inspected == 24).then_some("You have already inspected many sources and made a change. Check this revision with code_verify before another broad scan. Use complete:true only if all requested work is done. If work remains, use the diagnostics to target the next edit. Keep all checks intact.")
}

// A load-tools turn, or an unsuccessful edit, can split a long scan into
// several short ones. Count actual reads across those interruptions. No
// hidden tool calls or automatic submissions, even near the call limit.
pub(super) fn before_first_edit(
    turns: &[one_turn::Outcome],
    draft: &crate::sealed::Draft,
) -> Option<&'static str> {
    let latest = turns.last()?;
    if !latest
        .tool_calls
        .iter()
        .any(|c| matches!(c.name.as_str(), "code_read" | "code_search"))
        || !briefing::broad_implementation(draft)
    {
        return None;
    }
    scan_hint(turns)
}

fn scan_hint(turns: &[one_turn::Outcome]) -> Option<&'static str> {
    let mut seen = 0;
    let mut previous = 0;
    for t in turns {
        previous = seen;
        for (c, r) in t.tool_calls.iter().zip(&t.tool_results) {
            if r.get("ok").and_then(JsonValue::as_bool) != Some(true) {
                continue;
            }
            match c.name.as_str() {
                "code_write" | "code_change" => return None,
                "code_search" | "code_read" => seen += 1,
                _ => {}
            }
        }
    }
    if previous < 32 && seen >= 32 {
        Some(
            "No successful edit yet. Stop broad scans. Implement the first confirmed fix now, then use code_verify to guide further work. If evidence is still missing, look up only the exact definition you need.",
        )
    } else if previous < 12 && seen >= 12 {
        Some(
            "You have already inspected many sources. Use the evidence in this history to make the first focused change as soon as its cause is understood. Avoid another file inventory. Keep all required checks.",
        )
    } else {
        None
    }
}

// Warn only as a batch crosses a threshold, never on every later request.
pub(super) fn read_pressure(turns: &[one_turn::Outcome]) -> Option<&'static str> {
    let current = turns.last()?.tool_calls.len();
    let mut reads: usize = 0;
    for call in turns
        .iter()
        .rev()
        .flat_map(|turn| turn.tool_calls.iter().rev())
    {
        match call.name.as_str() {
            "code_read" | "code_search" => reads += 1,
            _ => break,
        }
    }
    let previous = reads.saturating_sub(current);
    [24, 48, 72].iter().any(|&limit| previous < limit && limit <= reads)
        .then_some("Long read sequences can displace earlier pages. Reuse the evidence you already have. If you have made changes, check them with code_verify before further investigation. Otherwise make a focused change when ready. For any missing definition use code_search and read only the relevant lines. Save calls for tests and verification.")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn session(max_context_bytes: usize) -> Session<'static> {
        Session {
            limits: Limits {
                max_turns: 4,
                max_tool_calls: 8,
                max_context_bytes,
            },
            submission: Submission::Optional,
            messages: json::parse(r#"[{"role":"user","content":"task"}]"#).unwrap(),
            initial_messages: 1,
            turns: vec![],
            used_calls: 0,
            notice: BudgetNotices::default(),
            repair_hints: vec![],
            corrections: Corrections::default(),
            review_round: 0,
        }
    }

    fn exhausted() -> one_turn::Outcome {
        one_turn::Outcome {
            rejected_tool_turn: None,
            content: Some(String::new()),
            reasoning_content: None,
            finish_reason: Some("length".into()),
            usage: None,
            tool_calls: vec![],
            tool_results: vec![],
            error: Some(OUTPUT_LIMIT.into()),
        }
    }

    fn attempt(tool: &str, ok: bool) -> one_turn::Outcome {
        let mut t = exhausted();
        t.error = None;
        t.tool_calls.push(crate::stream_turn::ToolCall {
            id: "c".into(),
            index: 0,
            name: tool.into(),
            arguments: JsonValue::Object(vec![]),
        });
        t.tool_results
            .push(json::parse(&format!(r#"{{"ok":{ok},"code":"INVALID_ARGUMENTS"}}"#)).unwrap());
        t
    }

    #[test]
    fn pre_edit_hint_crosses_batches_but_stops_after_progress() {
        let mut turns: Vec<_> = (0..11).map(|_| attempt("code_read", true)).collect();
        turns.push(attempt("code_tools", true));
        turns.push(attempt("code_read", false));
        assert_eq!(scan_hint(&turns), None);
        let mut batch = attempt("code_read", true);
        let mut search = attempt("code_search", true);
        batch.tool_calls.append(&mut search.tool_calls);
        batch.tool_results.append(&mut search.tool_results);
        turns.push(batch);
        assert!(scan_hint(&turns).unwrap().contains("focused change"));
        turns.push(attempt("code_read", true));
        assert_eq!(scan_hint(&turns), None);
        turns.push(attempt("code_change", false));
        turns.extend((0..18).map(|_| attempt("code_read", true)));
        assert!(scan_hint(&turns).unwrap().contains("No successful edit"));
        turns.insert(1, attempt("code_change", true));
        assert_eq!(scan_hint(&turns), None);
    }

    #[test]
    fn only_first_successful_edit_after_extensive_reads_suggests_a_check() {
        let history = || {
            (0..24)
                .map(|_| attempt("code_read", true))
                .collect::<Vec<_>>()
        };
        let mut t = history();
        t.push(attempt("code_change", false));
        assert_eq!(check_after_investigation(&t), None);
        t.push(attempt("code_change", true));
        assert!(
            check_after_investigation(&t)
                .unwrap()
                .contains("code_verify")
        );
        t.push(attempt("code_write", true));
        assert_eq!(check_after_investigation(&t), None);
        let mut mixed = history();
        let mut edit = attempt("code_write", true);
        let mut verify = attempt("code_verify", true);
        edit.tool_calls.append(&mut verify.tool_calls);
        edit.tool_results.append(&mut verify.tool_results);
        mixed.push(edit);
        assert_eq!(check_after_investigation(&mixed), None);
        assert_eq!(
            check_after_investigation(&[attempt("code_change", true)]),
            None
        );
    }

    #[test]
    fn repeat_guidance_stops_after_progress_and_ignores_other_tools() {
        let invalid = || attempt("code_compute", false);
        assert!(repeated_invalid_compute(&[invalid()]).is_none());
        assert!(repeated_invalid_compute(&[invalid(), invalid()]).is_some());
        assert!(
            repeated_invalid_compute(&[invalid(), invalid(), attempt("code_compute", true)])
                .is_none()
        );
        assert!(repeated_invalid_compute(&[invalid(), attempt("code_read", false)]).is_none());
        assert!(
            repeated_invalid_compute(&[
                invalid(),
                attempt("code_read", true),
                invalid(),
                invalid(),
                invalid()
            ])
            .unwrap()
            .contains("strategy")
        );
        assert!(
            repeated_invalid_compute(&[invalid(), attempt("code_compute", true), invalid()])
                .is_none()
        );
        let mut history: Vec<_> = (0..23).map(|_| attempt("code_read", true)).collect();
        assert!(read_pressure(&history).is_none());
        let mut batch = attempt("code_search", true);
        let mut next = attempt("code_read", true);
        batch.tool_calls.append(&mut next.tool_calls);
        batch.tool_results.append(&mut next.tool_results);
        history.push(batch);
        assert!(read_pressure(&history).is_some());
        history.push(attempt("code_read", true));
        assert!(read_pressure(&history).is_none());
        history.push(attempt("code_change", true));
        assert!(read_pressure(&history).is_none());
    }

    #[test]
    fn empty_length_does_not_invent_an_assistant_or_extend_retry_budget() {
        let mut s = session(2048);
        let turn = exhausted();
        for _ in 0..2 {
            assert!(matches!(
                s.with_pressure_relief(|s, compact| s.correct_invalid(
                    &turn,
                    OUTPUT_LIMIT,
                    compact
                )),
                Ok(Next::Retry)
            ));
        }
        let items = s.messages.as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert!(
            items
                .iter()
                .all(|m| m.get("role").unwrap().as_str() == Some("user"))
        );
        assert_ne!(items[1], items[2]);
        assert!(
            matches!(s.correct_invalid(&turn, OUTPUT_LIMIT, false), Err(e) if e == OUTPUT_LIMIT)
        );
        assert_eq!(s.used_calls, 0);
    }

    #[test]
    fn correction_preserves_original_turn_and_protected_prefix_and_fails_atomically() {
        let mut s = session(16000);
        let mut turn = exhausted();
        turn.reasoning_content = Some("я\n".repeat(3000));
        assert!(s.correct_invalid(&turn, OUTPUT_LIMIT, false).is_ok());
        let original = s.messages.clone();
        let raw_len = json::stringify(&original).len();
        assert!(raw_len > 8000);
        s.initial_messages = original.as_array().unwrap().len();
        s.limits.max_context_bytes = raw_len + 5;
        let correct =
            |s: &mut Session<'_>, compact| s.correct_invalid(&turn, OUTPUT_LIMIT, compact);
        assert!(matches!(s.with_pressure_relief(correct), Err(e) if e == CONTEXT_LIMIT));
        assert_eq!(s.messages, original);
        s.limits.max_context_bytes = raw_len + 3000;
        assert!(s.with_pressure_relief(correct).is_ok());
        assert_eq!(
            &s.messages.as_array().unwrap()[..s.initial_messages],
            original.as_array().unwrap()
        );
        assert_eq!(turn.reasoning_content.unwrap(), "я\n".repeat(3000));
        assert!(json::stringify(&s.messages).len() <= s.limits.max_context_bytes);
    }

    #[test]
    fn old_generated_reasoning_releases_space_and_cache_stays_exact() {
        let mut s = session(20000);
        let mut turn = exhausted();
        turn.reasoning_content = Some("r".repeat(12000));
        assert!(s.correct_invalid(&turn, OUTPUT_LIMIT, false).is_ok());
        let feedback = JsonValue::String("x".repeat(12000));
        let append = |s: &mut Session<'_>, _| {
            s.append_feedback(None, feedback.clone())?;
            Ok(Next::Retry)
        };
        assert!(s.with_pressure_relief(append).is_ok());
        let items = s.messages.as_array().unwrap();
        assert!(
            items[1]
                .get("reasoning_content")
                .unwrap()
                .as_str()
                .unwrap()
                .len()
                <= TAIL_BYTES
        );
        assert_eq!(items.last(), Some(&feedback));
        let original = s.messages.clone();
        s.limits.max_context_bytes = json::stringify(&original).len() + 3;
        assert!(s.append_feedback(None, JsonValue::Null).is_err());
        assert_eq!(s.messages, original);
        s.limits.max_context_bytes += 2;
        assert!(s.append_feedback(None, JsonValue::Null).is_ok());
        assert_eq!(
            json::stringify(&s.messages).len(),
            s.limits.max_context_bytes
        );
    }

    #[test]
    fn large_search_batch_preserves_ids_and_raw_results_and_revalidates() {
        let mut s = session(32000);
        let mut turn = exhausted();
        turn.error = None;
        turn.finish_reason = Some("tool_calls".into());
        for index in 0..8 {
            let id = format!("search-{index}");
            turn.tool_calls.push(crate::stream_turn::ToolCall {
                id: id.clone(),
                index,
                name: "code_search".into(),
                arguments: json::parse(r#"{"query":"foo"}"#).unwrap(),
            });
            turn.tool_results.push(
                json::parse(&format!(
                    r#"{{"ok":true,"id":"{id}","text":"{}","truncated":false,"revision":"{}"}}"#,
                    "あ".repeat(3000),
                    "a".repeat(64)
                ))
                .unwrap(),
            );
        }
        let original = turn.tool_results.clone();
        let cancel = AtomicBool::new(false);
        let step = s.with_pressure_relief(|s, compact| {
            let projected = if compact {
                compact_results(&turn, &[], 32000)?
            } else {
                original.clone()
            };
            commit_projected_tool_turn(
                &mut s.notice,
                &mut s.messages,
                &turn,
                projected,
                false,
                CommitLimits {
                    budget: 32000,
                    deadline: Deadline::Unlimited,
                    cancel: &cancel,
                },
            )
            .map(Next::Committed)
            .map_err(str::to_owned)
        });
        assert!(matches!(step, Ok(Next::Committed(ToolTurn::Continue))));
        let items = s.messages.as_array().unwrap();
        assert_eq!(items.len(), 10);
        for (msg, call) in items[2..].iter().zip(&turn.tool_calls) {
            let projected = json::parse(msg.get("content").unwrap().as_str().unwrap()).unwrap();
            assert_eq!(
                projected.get("id").unwrap().as_str(),
                Some(call.id.as_str())
            );
            assert_eq!(projected.get("truncated"), Some(&JsonValue::Bool(true)));
            crate::model_tool_result::validate(call, &projected, &[], 32000).unwrap();
        }
        assert!(json::stringify(&s.messages).len() <= 32000);
        assert_eq!(original, turn.tool_results);
        turn.tool_calls[0].id = "mismatch".into();
        assert!(matches!(compact_results(&turn,&[],32000),Err(e) if e==PROTOCOL_ERROR));
    }
}
