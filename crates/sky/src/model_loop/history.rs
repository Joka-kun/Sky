// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

mod cache;
mod compaction;
mod prepared;
mod projection;
use cache::{CompactableRead, HistoryCache, ReadRefEntry, ensure_len_cache};
use compaction::compact_older_read_history;
use prepared::{PreparedTurn, append_prepared_history};
#[cfg(test)]
use projection::project_history_results;
use projection::{deduplicate_projected_results, project_history_results_with_cache};

fn escaped_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\t' | '\n' | '\x0C' | '\r' => 2,
        c if (c as u32) <= 0x1f => 6,
        c => c.len_utf8(),
    }
}

fn escaped_str_len(s: &str, remaining: usize) -> Result<usize, &'static str> {
    crate::json::escaped_len(s, remaining).ok_or(CONTEXT_LIMIT)
}

// Providers that use plaintext reasoning need it back for tool-calling
// continuity, but one uncontrolled chain-of-thought field may not consume the
// whole 192 KiB history in a few turns. The raw turn remains in `turns` for
// audit; committed history keeps a bounded tail because the end is what leads
// into the assistant content and tool calls. ChatGPT Responses continuity does
// not consume this plaintext field: responses.rs reinjects encrypted reasoning
// items independently, keyed by the function-call id.
const COMMITTED_REASONING_MAX_BYTES: usize = 16 * 1024;
const REASONING_ELISION: &str = "[earlier reasoning omitted]\n";

pub(super) fn committed_reasoning(reasoning: &str) -> Cow<'_, str> {
    bounded_reasoning(reasoning, COMMITTED_REASONING_MAX_BYTES)
}

pub(super) fn bounded_reasoning(reasoning: &str, max_bytes: usize) -> Cow<'_, str> {
    if escaped_str_len(reasoning, max_bytes).is_ok() {
        return Cow::Borrowed(reasoning);
    }

    // The limit is a serialized-string budget, including
    // the surrounding quotes and JSON escaping. Otherwise a control-heavy
    // chain could occupy up to six times its raw UTF-8 length in history.
    let marker_cost: usize = REASONING_ELISION.chars().map(escaped_char_len).sum();
    let mut suffix_cost = 0usize;
    let mut start = reasoning.len();
    for (index, ch) in reasoning.char_indices().rev() {
        let cost = escaped_char_len(ch);
        if 2 + marker_cost + suffix_cost + cost > max_bytes {
            break;
        }
        suffix_cost += cost;
        start = index;
    }
    Cow::Owned(format!("{}{}", REASONING_ELISION, &reasoning[start..]))
}

pub(super) fn canonical_json_len(
    val: &JsonValue,
    depth: usize,
    budget: usize,
) -> Result<usize, &'static str> {
    let remaining = 64usize.checked_sub(depth).ok_or(CONTEXT_LIMIT)?;
    crate::json::encoded_len(val, budget, remaining).ok_or(CONTEXT_LIMIT)
}

// Count the JSON string actually sent in function arguments/tool content. A
// blanket 2x bound rejects valid histories rich in ordinary source text. First
// bound the temporary serialization by the existing history cap; only then
// allocate at most that many bytes and count its exact JSON escaping. The final
// whole-history check and authority/result validation remain unchanged.
#[cfg(test)]
fn canonical_string_len(value: &JsonValue, budget: usize) -> Result<usize, &'static str> {
    let inner_len = canonical_json_len(value, 0, budget)?;
    let serialized = json::stringify_with_capacity(value, inner_len);
    escaped_str_len(&serialized, budget)
}

pub(crate) const REPEATED_READ_PREFIX: &str = "Same file page as earlier code_read ";
pub(crate) const COMPACTED_READ_PREFIX: &str = "Earlier code_read compacted ";
const REPEATED_READ_SUFFIX: &str = ". Use that result for the page text.";
const COMPACT_MIN_TEXT_BYTES: usize = 256;

#[derive(Clone, Eq, Hash, PartialEq)]
struct ReadPageMeta {
    path: String,
    range: [Option<String>; 3],
    sha256: String,
    truncated: bool,
    next: Option<String>,
}

impl ReadPageMeta {
    fn from_result<'a>(args: &JsonValue, result: &'a JsonValue) -> Option<(Self, &'a str)> {
        if result.get("ok")?.as_bool() != Some(true) {
            return None;
        }
        let text = result.get("text")?.as_str()?;
        if text.starts_with(REPEATED_READ_PREFIX) || text.starts_with(COMPACTED_READ_PREFIX) {
            return None;
        }
        let mut range = ["start", "end", "cursor"].map(|key| args.get(key).map(json::stringify));
        if range[0].is_none() && range[2].is_none() {
            range[0] = Some("1".into());
        }
        Some((
            Self {
                path: result.get("path")?.as_str()?.into(),
                range,
                sha256: result.get("sha256")?.as_str()?.into(),
                truncated: result.get("truncated")?.as_bool()?,
                next: result
                    .get("next")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned),
            },
            text,
        ))
    }
}

fn parse_repeated_read_target(text: &str) -> Option<String> {
    let rest = text.strip_prefix(REPEATED_READ_PREFIX)?;
    let quoted = rest.strip_suffix(REPEATED_READ_SUFFIX)?;
    match json::parse(quoted) {
        Ok(JsonValue::String(id)) => Some(id),
        _ => None,
    }
}

/// Exact inverse of `invalidate_read_references`: matches only the canonical
/// quoted reference string that `invalidate_read_references` would rewrite.
fn exact_canonical_reference(text: &str) -> Option<String> {
    let rest = text.strip_prefix(REPEATED_READ_PREFIX)?;
    let quoted = rest.strip_suffix(REPEATED_READ_SUFFIX)?;
    let Ok(JsonValue::String(id)) = json::parse(quoted) else {
        return None;
    };
    let canonical = json::stringify(&JsonValue::String(id.clone()));
    (canonical == quoted).then_some(id)
}

/// Four consecutive turns spent reading only the same unchanged page.
pub(super) fn stalled_on_read(turns: &[one_turn::Outcome]) -> bool {
    fn page(turn: &one_turn::Outcome) -> Option<(ReadPageMeta, &str)> {
        let [call] = turn.tool_calls.as_slice() else {
            return None;
        };
        let [result] = turn.tool_results.as_slice() else {
            return None;
        };
        if turn.error.is_some() || call.name != "code_read" {
            return None;
        }
        ReadPageMeta::from_result(&call.arguments, result)
    }
    let Some(last) = turns.last_chunk::<4>() else {
        return false;
    };
    let Some(first) = page(&last[0]) else {
        return false;
    };
    last[1..]
        .iter()
        .all(|turn| page(turn).as_ref() == Some(&first))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ToolTurn {
    Continue,
    Verified { history_retained: bool },
}

// A terminal receipt is runtime evidence. Verify it under the same hard
// raw-result bound as resume, independently of space for model history.
pub(super) fn receipt_budget(verified: bool, history_budget: usize) -> usize {
    if verified {
        crate::sealed::MAX_CONTEXT_BUDGET as usize
    } else {
        history_budget
    }
}

pub(super) struct CommitLimits<'a> {
    pub(super) budget: usize,
    pub(super) deadline: Deadline,
    pub(super) cancel: &'a AtomicBool,
}

fn commit_deduplicated_results(
    notices: &mut BudgetNotices,
    committed: &mut JsonValue,
    turn: &one_turn::Outcome,
    complete: bool,
    results: Result<Vec<(JsonValue, Option<ReadPageMeta>)>, &'static str>,
    limits: CommitLimits<'_>,
) -> Result<ToolTurn, &'static str> {
    let CommitLimits {
        budget,
        deadline,
        cancel,
    } = limits;
    let append = results.and_then(|results| {
        let (base_len, old_count) = {
            let cache = ensure_len_cache(committed, notices)?;
            (cache.canonical_len, cache.msg_count)
        };
        // Capture protected reference targets before `results` is moved into `PreparedTurn`.
        let mut protected_ids: HashSet<String> = HashSet::new();
        for (res, _) in &results {
            if let Some(text) = res.get("text").and_then(JsonValue::as_str)
                && let Some(id) = parse_repeated_read_target(text)
            {
                protected_ids.insert(id);
            }
        }
        let prepared = PreparedTurn::from_projected(turn, results, budget)?;
        let len = match prepared.total_for(base_len, old_count, budget) {
            Ok(len) => len,
            Err(CONTEXT_LIMIT) if !complete => {
                compact_older_read_history(committed, &prepared, &protected_ids, budget, notices)
                    .ok_or(CONTEXT_LIMIT)?
            }
            Err(error) => return Err(error),
        };
        append_prepared_history(committed, turn, prepared, budget, len, notices)
    });
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED);
    }
    if Instant::now() >= deadline {
        return Err(DEADLINE_EXCEEDED);
    }
    match append {
        Ok(()) if complete => Ok(ToolTurn::Verified {
            history_retained: true,
        }),
        Ok(()) => Ok(ToolTurn::Continue),
        Err(CONTEXT_LIMIT) if complete => Ok(ToolTurn::Verified {
            history_retained: false,
        }),
        Err(error) => Err(error),
    }
}

/// Commit a turn whose raw tool receipts have ALREADY been validated and
/// projected via `model_tool_result::project` under `receipt_budget(complete, budget)`.
/// Eliminates the second redundant `model_tool_result::validate` pass in `Session::consume`.
pub(super) fn commit_projected_tool_turn(
    notices: &mut BudgetNotices,
    committed: &mut JsonValue,
    turn: &one_turn::Outcome,
    projected_results: Vec<JsonValue>,
    complete: bool,
    limits: CommitLimits<'_>,
) -> Result<ToolTurn, &'static str> {
    let results = deduplicate_projected_results(
        committed,
        turn,
        projected_results,
        receipt_budget(complete, limits.budget),
        Some(notices),
    );
    commit_deduplicated_results(notices, committed, turn, complete, results, limits)
}

// Call only after validating the raw receipts, matching call IDs, and
// checking the tool session. The raw turn is always retained for audit and
// delivery. Only a next model request needs the projected exchange to fit.
pub(super) fn commit_validated_tool_turn(
    notices: &mut BudgetNotices,
    committed: &mut JsonValue,
    turn: &one_turn::Outcome,
    checks: &[String],
    budget: usize,
    deadline: Deadline,
    cancel: &AtomicBool,
) -> Result<ToolTurn, &'static str> {
    let complete = crate::model_completion::verified(turn, checks);
    let results = project_history_results_with_cache(
        committed,
        turn,
        checks,
        receipt_budget(complete, budget),
        Some(notices),
    );
    commit_deduplicated_results(
        notices,
        committed,
        turn,
        complete,
        results,
        CommitLimits {
            budget,
            deadline,
            cancel,
        },
    )
}

pub(super) fn report_history_limit(history: &JsonValue, limit: usize) {
    if let Ok(history_bytes) = canonical_json_len(history, 0, limit) {
        crate::live_log::eprint_line(&format!(
            "{{\"event\":\"context_limit\",\"stage\":\"append_tool_history\",\"limit_bytes\":{limit},\"history_bytes\":{history_bytes}}}"
        ));
    }
}

// Exact serialized-length accounting for the correction history without
// cloning it. Appending one element to a JSON array adds exactly the element's
// canonical length plus one separator comma when the array is non-empty, so
// measuring the array that would result from appending `partial` to
// `committed` can be done by reference with identical arithmetic. Mirrors the
// legacy clone-then-measure path exactly, including its quirks: the partial is
// appended only when committed is an array (committed always is one here), and
// any length above the budget is CONTEXT_LIMIT. Returns the combined canonical
// length and the resulting element count.
#[cfg(test)]
pub(super) fn correction_committed_len(
    committed: &JsonValue,
    partial: Option<&JsonValue>,
    budget: usize,
) -> Result<(usize, usize), &'static str> {
    let base_len = canonical_json_len(committed, 0, budget)?;
    let base_count = match committed {
        JsonValue::Array(a) => a.len(),
        _ => 0,
    };
    let Some(partial) = partial else {
        return Ok((base_len, base_count));
    };
    if !matches!(committed, JsonValue::Array(_)) {
        return Ok((base_len, base_count));
    }
    let partial_len = canonical_json_len(partial, 0, budget)?;
    let comma = if base_count > 0 { 1usize } else { 0usize };
    let combined = base_len
        .checked_add(comma)
        .and_then(|l| l.checked_add(partial_len))
        .filter(|&l| l <= budget)
        .ok_or(CONTEXT_LIMIT)?;
    Ok((combined, base_count + 1))
}

/// Atomically validate and append an optional partial assistant message plus a
/// feedback message while maintaining the incremental `HistoryCache` in O(|new|).
pub(super) fn append_feedback_tracked(
    notices: &mut BudgetNotices,
    committed: &mut JsonValue,
    partial: Option<JsonValue>,
    feedback: JsonValue,
    budget: usize,
) -> Result<(), &'static str> {
    if !matches!(committed, JsonValue::Array(_)) {
        return Err(PROTOCOL_ERROR);
    }
    let length = |history: &JsonValue, notices: &mut BudgetNotices| {
        let cache = ensure_len_cache(history, notices)?;
        let mut used = cache.canonical_len;
        let additions = partial.iter().chain(std::iter::once(&feedback));
        for (count, message) in (cache.msg_count..).zip(additions) {
            let needed = canonical_json_len(message, 1, budget)?;
            used = used
                .checked_add(usize::from(count > 0))
                .and_then(|n| n.checked_add(needed))
                .filter(|&n| n <= budget)
                .ok_or(CONTEXT_LIMIT)?;
        }
        Ok(used)
    };
    let final_len = match length(committed, notices) {
        Ok(len) => len,
        Err(CONTEXT_LIMIT) => {
            return notices.without_reminders(committed, |history| {
                let JsonValue::Array(items) = history else {
                    return Err(PROTOCOL_ERROR);
                };
                items.extend(partial);
                items.push(feedback);
                canonical_json_len(history, 0, budget).map(|_| ())
            });
        }
        Err(error) => return Err(error),
    };
    let JsonValue::Array(messages) = committed else {
        return Err(PROTOCOL_ERROR);
    };
    messages.extend(partial);
    messages.push(feedback);
    if let Some(cache) = &mut notices.cache {
        cache.msg_count = messages.len();
        cache.canonical_len = final_len;
    }
    Ok(())
}

// Append-only reminders for long jobs. A reminder is optional: it cannot
// displace task evidence, change the contract, or prevent a legal tool call.
fn budget_stage(used: usize, limit: usize, minimum: usize) -> u8 {
    if limit < minimum || limit == usize::MAX {
        return 0;
    }
    if used >= limit - limit / 5 {
        2
    } else if used >= limit.div_ceil(2) {
        1
    } else {
        0
    }
}

#[derive(Default)]
pub(super) struct BudgetNotices {
    stage: u8,
    // These are positions of notices inserted by this run. User input is never identified by text.
    indices: Vec<usize>,
    cache: Option<HistoryCache>,
}

impl BudgetNotices {
    pub(super) fn indices(&self) -> &[usize] {
        &self.indices
    }

    // Only on overflow, stage a copy without our own reminders. Keep
    // identically worded user input and roll back on a second failure.
    pub(super) fn without_reminders(
        &mut self,
        history: &mut JsonValue,
        retry: impl FnOnce(&mut JsonValue) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        if self.indices.is_empty() {
            return Err(CONTEXT_LIMIT);
        }
        let mut items = history.as_array().ok_or(PROTOCOL_ERROR)?.clone();
        for &index in self.indices.iter().rev() {
            if index >= items.len() {
                return Err(PROTOCOL_ERROR);
            }
            items.remove(index);
        }
        let mut staged = JsonValue::Array(items);
        retry(&mut staged)?;
        *history = staged;
        self.indices.clear();
        self.invalidate_cache();
        Ok(())
    }

    pub(super) fn invalidate_cache(&mut self) {
        self.cache = None;
    }
}

pub(super) fn append_budget_notice(
    history: &mut JsonValue,
    limits: &Limits,
    turns: usize,
    calls: usize,
    notices: &mut BudgetNotices,
) {
    let stage = budget_stage(turns, limits.max_turns, 12).max(budget_stage(
        calls,
        limits.max_tool_calls,
        24,
    ));
    // A worker can consume the rest of the budget with one read batch.
    // Once near the end, give the exact remaining count. The final one
    // and two call submission reminders have priority in the caller.
    let low = limits.max_tool_calls >= 48
        && limits.max_tool_calls != usize::MAX
        && matches!(limits.max_tool_calls.checked_sub(calls), Some(3..=8));
    let stage = if low { 3 } else { stage };
    if stage <= notices.stage {
        return;
    }
    let mut remaining = Vec::new();
    if limits.max_turns > 0 {
        remaining.push(format!(
            "{} model turns",
            limits.max_turns.saturating_sub(turns)
        ));
    }
    if limits.max_tool_calls != usize::MAX {
        remaining.push(format!(
            "{} tool calls",
            limits.max_tool_calls.saturating_sub(calls)
        ));
    }
    let advice = if low {
        "Stay within this count across all batches. A larger batch is rejected in full. Reserve calls for the remaining changes and verification."
    } else {
        "Use evidence already collected. Narrow any further reads to missing facts and reserve calls to deliver and verify the requested result."
    };
    let note = JsonValue::Object(vec![
        ("role".into(), JsonValue::String("user".into())),
        (
            "content".into(),
            JsonValue::String(format!(
                "Sky budget remaining: {}. {advice}",
                remaining.join(", ")
            )),
        ),
    ]);
    let Ok(note_len) = canonical_json_len(&note, 1, limits.max_context_bytes) else {
        return;
    };
    let Ok(cache) = ensure_len_cache(history, notices) else {
        return;
    };
    let sep = usize::from(cache.msg_count > 0);
    let Some(new_len) = cache
        .canonical_len
        .checked_add(sep)
        .and_then(|l| l.checked_add(note_len))
        .filter(|&l| l <= limits.max_context_bytes)
    else {
        return;
    };
    if let JsonValue::Array(items) = history {
        items.push(note);
        let new_idx = items.len() - 1;
        cache.msg_count = items.len();
        cache.canonical_len = new_len;
        notices.indices.push(new_idx);
        notices.stage = stage;
    }
}

#[cfg(test)]
mod tests;
