// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! One bounded review of an apparent discrepancy in the worker's own evidence.
//! Never rewrite a value or treat source text as a command.
use super::{JsonValue, Session, Submission, Tools, briefing, json};
use briefing::TableTask;

const REVIEW: &str = "Check the short findings against the cited passages. A leading word in a value does not appear with the rest of that phrase in its cited source. Is that word an attribution or document label? Keep the finding itself as a contiguous phrase unless the task needs the qualifier. Reread the output before any correction, then run code_verify with complete:true again. If the qualifier is necessary, verify without changes.";

const SHARED_CITATION: &str = "One source is cited for both a number and a separate qualitative conclusion. Audit each use independently. For the number, which records supply the quantities and the applicable rule? Keep shared evidence if it establishes an operand or controls that exact calculation. A record that only confirms a separate event or status belongs with that finding alone. Try deriving the number without it. Preserve all necessary evidence. Reread the output before correcting it. Run code_verify with complete:true again, even if no edit is needed.";

fn shared_citation(text: &str) -> bool {
    if text.len() > 32768 {
        return false;
    }
    let Ok(value) = json::parse(text) else {
        return false;
    };
    let Some(fields) = value.as_object().filter(|fields| fields.len() <= 32) else {
        return false;
    };
    let mut numeric = std::collections::BTreeSet::new();
    let mut qualitative = std::collections::BTreeSet::new();
    for (_, field) in fields {
        let Some(ids) = field
            .get("sources")
            .and_then(JsonValue::as_array)
            .filter(|a| a.len() <= 16)
        else {
            continue;
        };
        let pool = match field.get("value") {
            Some(JsonValue::Number(_)) if ids.len() > 1 => &mut numeric,
            Some(JsonValue::String(_)) => &mut qualitative,
            _ => continue,
        };
        pool.extend(
            ids.iter()
                .filter_map(JsonValue::as_str)
                .filter(|s| (1..=64).contains(&s.len())),
        );
    }
    !numeric.is_disjoint(&qualitative)
}

fn possible_attribution(text: &str, sources: &str) -> bool {
    if text.len() > 32768 || sources.is_empty() {
        return false;
    }
    let Ok(value) = json::parse(text) else {
        return false;
    };
    let Some(fields) = value.as_object().filter(|fields| fields.len() <= 32) else {
        return false;
    };
    fields.iter().any(|(_, field)| {
        let Some(ids) = field
            .get("sources")
            .and_then(JsonValue::as_array)
            .filter(|ids| (1..=16).contains(&ids.len()))
        else {
            return false;
        };
        let Some(label) = field
            .get("value")
            .and_then(JsonValue::as_str)
            .filter(|s| s.len() <= 200)
        else {
            return false;
        };
        let label = label.trim().to_ascii_lowercase();
        let Some((head, tail)) = label.split_once(' ') else {
            return false;
        };
        if head.is_empty() || tail.split_whitespace().count() < 3 || sources.contains(&label) {
            return false;
        }
        sources.lines().any(|line| {
            line.contains(tail)
                && ids.iter().filter_map(JsonValue::as_str).any(|id| {
                    (1..=64).contains(&id.len()) && line.contains(&id.to_ascii_lowercase())
                })
        })
    })
}

const FAILED_CHECK: &str = "The most recent code_compute check failed. Resolve that discrepancy before relying on an earlier result. Verify the calculation independently with a valid expression on the original input. Ensure all derived groups and filters affect the final values, and check their bounds and units. Reread the output before any correction, then use code_verify with complete:true again.";

const RANK_REVIEW: &str = "The open check may only confirm the format. Verify the optimum on the original table with code_compute. Use knapsack or earliest_path if the constraints match. Apply all revisions and compare every tie-breaker in order. Reread the output before correcting it, then use code_verify with complete:true again even if unchanged.";

const REVISION_REVIEW: &str = "The open check may only confirm the format. Use code_compute on the original table. Check eligibility at the specified time, rank each key in the requested priority order, then inspect the winners before applying final filters. Later criteria only break ties. A valid query can return no rows. If no winners survive, follow the empty-result rule. A list of raw rows does not supersede a filtered calculation. Reread the file before correcting it and run code_verify with complete:true again even if unchanged.";

const SNAPSHOT_REVIEW: &str = "The table query uses a lower bound at the snapshot cutoff. Check which column it filters. A historical snapshot at T inclusive must include earlier events and exclude future events. Apply time <= T before ranking versions. A key prefix is independent of time. Keep other lower bounds if requested. Recompute on the original table, compare the keys and totals, reread before correcting the file, then run code_verify with complete:true again even if unchanged.";

// Advisory only. Look for a simple comparison with this exact integer.
// Skip quoted text, comments and compound windows. Do not evaluate or edit SQL.
fn suspect_lower_bound(expr: &str, cutoff: i64) -> bool {
    // Hide comments and quoted text before checking for exclusion keywords.
    // Keep a separator so that tokens never merge across a comment.
    let mut code = String::with_capacity(expr.len());
    let mut chars = expr.chars();
    while let Some(c) = chars.next() {
        match c {
            '-' if chars.as_str().starts_with('-') => {
                code.push(' ');
                chars.next();
                chars.by_ref().find(|&v| v == '\n');
            }
            '/' if chars.as_str().starts_with('*') => {
                code.push(' ');
                chars.next();
                let mut star = false;
                chars.by_ref().find(|&v| {
                    let end = star && v == '/';
                    star = v == '*';
                    end
                });
            }
            '\'' | '"' | '`' | '[' => {
                code.push('?');
                let end = if c == '[' { ']' } else { c };
                chars.by_ref().find(|&v| v == end);
            }
            _ => code.push(c),
        }
    }
    if code
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|w| w.eq_ignore_ascii_case("not") || w.eq_ignore_ascii_case("between"))
    {
        return false;
    }
    let mut chars = code.chars();
    let mut found = false;
    while let Some(c) = chars.next() {
        match c {
            '<' if chars.as_str().starts_with('>') => {
                chars.next();
            }
            '<' => return false,
            '>' if chars.as_str().starts_with('>') => {
                chars.next();
            }
            '>' => {
                let tail = chars.as_str();
                let rhs = tail.strip_prefix('=').unwrap_or(tail).trim_start();
                let token = rhs
                    .split(|c: char| c.is_whitespace() || matches!(c, ')' | ',' | ';'))
                    .next()
                    .unwrap_or_default();
                found |= token.parse::<i64>() == Ok(cutoff);
            }
            _ => {}
        }
    }
    found
}

const SELECTION_REVIEW: &str = "The ID list in the written JSON differs from the last computed selection. Reread the file and compare the IDs in order against the code_compute result. Check the calculation parameters and all tie-breakers. If they match the task, copy the computed IDs exactly. Otherwise verify your alternative. Run code_verify with complete:true again even if unchanged.";

const CAPACITY_REVIEW: &str = "The IDs match the selection, but the stated used or remaining capacity differs. Check the original limit and the gap between consecutive items. Pass both unchanged to knapsack on the input table. It includes the gap once per adjacent pair. Check any unit conversions, IDs and totals. Reread before editing and run code_verify with complete:true again even if unchanged.";

const UPDATES_REVIEW: &str = "The route calculation appears to exclude a reactivated ID or use an inactive one. Replay the status log in order, keeping only the final state per ID. An activation supersedes an earlier cancellation when the latest status wins. Check other restrictions, recompute earliest_path with the final exclusions, and compare the full ordered result. Reread the file before any edit and run code_verify with complete:true again even if unchanged.";

// Only inspect structured results the worker has already seen. A task may
// rename the ID field or legitimately transform the result, so ask the worker
// to check a discrepancy once. Never substitute values into a file here.
fn selection_feedback(value: &JsonValue, text: &str) -> Option<&'static str> {
    let ids = value.get("ids")?.as_array()?;
    if text.len() > 32768 {
        return None;
    }
    let JsonValue::Object(fields) = json::parse(text).ok()? else {
        return None;
    };
    let mut list_seen = false;
    let mut matches = false;
    for (_, field) in &fields {
        if let Some(items) = field.as_array() {
            if items == ids {
                matches = true;
                break;
            }
            list_seen |= items.iter().all(|item| item.as_str().is_some());
        }
    }
    if !matches {
        return list_seen.then_some(SELECTION_REVIEW);
    }
    // Only compare like-for-like counts alongside the chosen IDs. A route
    // has no capacity fields and a SQL table has no selection receipt.
    let used = value.get("used")?.as_i64()?;
    let remaining = value.get("remaining")?.as_i64()?;
    fields.iter().find_map(|(name, field)| {
        let expected = match name.to_ascii_lowercase().as_str() {
            "used" | "occupied" => used,
            "remaining" | "unused" => remaining,
            _ => return None,
        };
        (field.as_i64()? != expected).then_some(CAPACITY_REVIEW)
    })
}

fn calculation_reminder(
    task: Option<TableTask>,
    computations: impl Iterator<Item = (bool, bool)>,
) -> Option<&'static str> {
    let mut successful = false;
    let mut checked_table = false;
    let mut unresolved = false;
    for (ok, on_source) in computations {
        successful |= ok;
        checked_table |= ok && on_source;
        unresolved = !ok;
    }
    if let Some(task) = task
        && (!checked_table || unresolved)
    {
        Some(match task {
            TableTask::Selection => RANK_REVIEW,
            TableTask::Revisions => REVISION_REVIEW,
        })
    } else {
        (successful && unresolved).then_some(FAILED_CHECK)
    }
}

impl Session<'_> {
    pub(super) fn review_evidence(&mut self, tools: &Tools) -> bool {
        let draft = &tools.prepared().authority().draft;
        if self.corrections.reviewed_evidence
            || !matches!(self.submission, Submission::Delegation)
            || self.require_next_turn(self.turns.len() + 2).is_err()
            || self.limits.max_tool_calls.saturating_sub(self.used_calls) < 4
        {
            return false;
        }
        let task = briefing::table_task(draft);
        let cutoff = if task == Some(TableTask::Revisions) {
            briefing::snapshot_time(draft)
        } else {
            None
        };
        let mut reversed = false;
        let computations = self
            .turns
            .iter()
            .flat_map(|turn| {
                turn.tool_calls
                    .iter()
                    .zip(&turn.tool_results)
                    .filter(|(call, _)| call.name == "code_compute")
            })
            .map(|(call, result)| {
                let ok = result.get("ok").and_then(JsonValue::as_bool) == Some(true);
                let on_source = task.is_some()
                    && call
                        .arguments
                        .get("path")
                        .and_then(JsonValue::as_str)
                        .is_some_and(|path| {
                            briefing::source_table(draft, path)
                                && draft.inputs.iter().any(|p| p == path)
                        });
                // A subsequent scalar sum does not supersede the source predicate.
                if ok
                    && on_source
                    && let Some(t) = cutoff
                {
                    reversed = call
                        .arguments
                        .get("expr")
                        .and_then(JsonValue::as_str)
                        .is_some_and(|expr| suspect_lower_bound(expr, t));
                }
                (ok, on_source)
            });
        let reminder = if let Some(message) = calculation_reminder(task, computations) {
            message
        } else if reversed {
            SNAPSHOT_REVIEW
        } else if task == Some(TableTask::Selection)
            && let Some(message) = self.selection_reminder(draft)
        {
            message
        } else if briefing::needs_evidence_guidance(draft)
            && let Some(message) = self.citation_reminder(draft)
        {
            message
        } else if let Some(message) = self.aggregate_reminder(draft) {
            message
        } else if let Some(message) = self.character_reminder(draft) {
            message
        } else {
            return false;
        };
        self.corrections.reviewed_evidence = true;
        let message = JsonValue::Object(vec![
            ("role".into(), JsonValue::String("user".into())),
            ("content".into(), JsonValue::String(reminder.into())),
        ]);
        self.append_feedback(None, message).is_ok()
    }

    // A patch fragment cannot establish the complete output. A later successful
    // partial update invalidates an earlier write, even across a verify turn.
    pub(super) fn last_full_write(&self, target: &str) -> Option<&str> {
        for turn in self.turns.iter().rev() {
            for (call, result) in turn.tool_calls.iter().zip(&turn.tool_results).rev() {
                if result.get("ok").and_then(JsonValue::as_bool) != Some(true)
                    || call.arguments.get("path").and_then(JsonValue::as_str) != Some(target)
                {
                    continue;
                }
                let key = match call.name.as_str() {
                    "code_write" => "content",
                    "code_change"
                        if call.arguments.get("action").and_then(JsonValue::as_str)
                            == Some("create") =>
                    {
                        "new"
                    }
                    "code_change" => return None,
                    _ => continue,
                };
                return call.arguments.get(key).and_then(JsonValue::as_str);
            }
        }
        None
    }

    fn selection_reminder(&self, draft: &crate::sealed::Draft) -> Option<&'static str> {
        let [target] = draft.write_scope.as_slice() else {
            return None;
        };
        let mut computed = None;
        for turn in &self.turns {
            for (call, result) in turn.tool_calls.iter().zip(&turn.tool_results) {
                if result.get("ok").and_then(JsonValue::as_bool) != Some(true) {
                    continue;
                }
                let path = call.arguments.get("path").and_then(JsonValue::as_str);
                if call.name == "code_compute"
                    && path.is_some_and(|p| briefing::source_table(draft, p))
                    && let Some(value) = result.get("value")
                    && (value.get("ids").is_some() || value == &JsonValue::Null)
                {
                    computed = Some((call, value));
                }
            }
        }
        let (query, value) = computed?;
        if briefing::ordered_updates(draft)
            && let Some(expr) = query.arguments.get("expr").and_then(JsonValue::as_str)
        {
            // Only full, successful reads from other granted inputs. A range
            // could omit a later update. Do not copy any file text to feedback.
            let logs = self
                .turns
                .iter()
                .flat_map(|t| t.tool_calls.iter().zip(&t.tool_results))
                .filter_map(|(call, result)| {
                    let path = result.get("path")?.as_str()?;
                    if call.name != "code_read"
                        || call.arguments.as_object()?.len() != 1
                        || result.get("ok")?.as_bool() != Some(true)
                        || result.get("truncated")?.as_bool() != Some(false)
                        || path == target
                        || Some(path) == query.arguments.get("path")?.as_str()
                        || !draft.inputs.iter().any(|p| p == path)
                    {
                        return None;
                    }
                    result.get("text")?.as_str()
                });
            if crate::model_compute::route_update_conflict(expr, value, logs) {
                return Some(UPDATES_REVIEW);
            }
        }
        self.last_full_write(target)
            .and_then(|text| selection_feedback(value, text))
    }

    fn citation_reminder(&self, draft: &crate::sealed::Draft) -> Option<&'static str> {
        // Inspect only receipts already returned to this worker. Ignore
        // output files so the worker's own draft cannot validate itself.
        let mut sources = String::new();
        for turn in &self.turns {
            for (call, result) in turn.tool_calls.iter().zip(&turn.tool_results) {
                if call.name == "code_read"
                    && result.get("ok").and_then(JsonValue::as_bool) == Some(true)
                    && let Some(path) = call.arguments.get("path").and_then(JsonValue::as_str)
                    && !draft.write_scope.iter().any(|p| p == path)
                    && let Some(text) = result.get("text").and_then(JsonValue::as_str)
                    && sources.len() + text.len() < 65536
                {
                    sources.push_str(&text.to_ascii_lowercase());
                    sources.push('\n');
                }
            }
        }
        // A separate verify turn may follow a write. Consider only the most
        // recent successful operation per output in this session.
        let mut seen = std::collections::BTreeSet::new();
        let mut feedback = None;
        for turn in self.turns.iter().rev() {
            for (call, result) in turn.tool_calls.iter().zip(&turn.tool_results).rev() {
                let key = match call.name.as_str() {
                    "code_write" => "content",
                    "code_change" => "new",
                    _ => continue,
                };
                if result.get("ok").and_then(JsonValue::as_bool) != Some(true) {
                    continue;
                }
                let Some(path) = call.arguments.get("path").and_then(JsonValue::as_str) else {
                    continue;
                };
                if !path.ends_with(".json") || seen.len() >= 8 || !seen.insert(path) {
                    continue;
                }
                let Some(text) = call.arguments.get(key).and_then(JsonValue::as_str) else {
                    continue;
                };
                if possible_attribution(text, &sources) {
                    feedback = Some(REVIEW);
                } else if shared_citation(text) && feedback.is_none() {
                    feedback = Some(SHARED_CITATION);
                }
            }
        }
        feedback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_review_scopes_a_simple_lower_bound_to_the_actual_cutoff() {
        for expr in [
            "SELECT k FROM data WHERE t>=17",
            "SELECT k FROM data WHERE (CAST(receipt AS INTEGER) >= 17) AND status <> 'off'",
            "SELECT k FROM data WHERE flag <> 2 AND clock > 17 ORDER BY k",
            "SELECT k FROM data WHERE [when] >=\n17;",
        ] {
            assert!(suspect_lower_bound(expr, 17), "{expr}");
            assert!(!suspect_lower_bound(expr, 1));
        }
        assert!(suspect_lower_bound(
            "SELECT k FROM data WHERE tick >= -8",
            -8
        ));
        for expr in [
            "t <= 17",
            "t < 17",
            "t=17",
            "t <> 17",
            "t >> 17",
            "t >= 170",
            "t > 17.50",
            "t >= 17+1",
            "t >= 17 and t < 22",
            "t > 17 and e BETWEEN 10 and 18",
            "NOT(t >= 17)",
            "name = 'don''t include >= 17 here'",
            "col = '>= 17 '",
            "x = [>= 17 ]",
            "x = \" >= 17 \"",
            "x = `x >= 17 `",
            "id > 3 -- t >= 17",
            "/* t >= 17 */",
        ] {
            assert!(!suspect_lower_bound(expr, 17), "{expr}");
        }
    }

    #[test]
    fn ranked_choices_check_the_final_ordered_list_against_the_receipt() {
        let value = json::parse(r#"{"ids":["K","P"],"arrival":21}"#).unwrap();
        let conflict = |text| selection_feedback(&value, text) == Some(SELECTION_REVIEW);
        assert!(conflict(r#"{"via":["P","K"],"time":21}"#));
        assert!(conflict(r#"{"chosen":["K","Q"],"time":21}"#));
        assert!(conflict(r#"{"journey":[],"time":21}"#));
        assert!(!conflict(r#"{"hops":["K","P"],"tick":21}"#));
        assert!(!conflict(r#"{"omit":["Q"],"hops":["K","P"]}"#));
        assert!(!conflict(r#"{"tick":21}"#));
        assert!(!conflict(r#"{"costs":[2,4]}"#));
        assert!(!conflict("not a JSON file"));
        assert!(selection_feedback(&JsonValue::Null, r#"{"chosen":["P"]}"#).is_none());
    }

    #[test]
    fn selection_feedback_compares_capacity_only_for_a_matching_pick() {
        let pick = json::parse(r#"{"ids":["X","Z"],"used":17,"remaining":3,"value":50}"#).unwrap();
        let review = |s| selection_feedback(&pick, s);
        for answer in [
            r#"{"items":["X","Z"],"occupied":16}"#,
            r#"{"items":["X","Z"],"used":19}"#,
            r#"{"items":["X","Z"],"remaining":2}"#,
            r#"{"items":["X","Z"],"unused":4}"#,
        ] {
            assert_eq!(review(answer), Some(CAPACITY_REVIEW));
        }
        for answer in [
            r#"{"items":["X","Z"],"used":17,"remaining":3}"#,
            r#"{"items":["X","Z"],"occupied":17,"unused":3}"#,
            r#"{"items":["X","Z"],"used":true,"other":2}"#,
            r#"{"items":["X","Z"],"used":"16 kg"}"#,
            r#"{"occupied":2}"#,
            r#"{"items":[1,2],"used":3}"#,
        ] {
            assert_eq!(review(answer), None);
        }
        assert_eq!(
            review(r#"{"items":["Z","X"],"used":3}"#),
            Some(SELECTION_REVIEW)
        );
        let path = json::parse(r#"{"ids":["X","Z"],"arrival":21}"#).unwrap();
        assert_eq!(
            selection_feedback(&path, r#"{"stops":["X","Z"],"used":2}"#),
            None
        );
    }

    #[test]
    fn review_only_an_unresolved_cross_check() {
        let ok = (true, false);
        let err = (false, true);
        assert_eq!(
            calculation_reminder(None, [ok, err].into_iter()),
            Some(FAILED_CHECK)
        );
        for calls in [vec![], vec![err], vec![ok, err, ok], vec![ok]] {
            assert_eq!(calculation_reminder(None, calls.into_iter()), None);
        }
    }

    #[test]
    fn ranked_choices_and_revised_records_need_a_successful_source_check() {
        let ok = (true, true);
        let literal = (true, false);
        let err = (false, true);
        for calls in [
            vec![],
            vec![err],
            vec![err, literal],
            vec![literal],
            vec![ok, err],
        ] {
            for (task, reminder) in [
                (TableTask::Selection, RANK_REVIEW),
                (TableTask::Revisions, REVISION_REVIEW),
            ] {
                assert_eq!(
                    calculation_reminder(Some(task), calls.iter().copied()),
                    Some(reminder)
                );
            }
        }
        for calls in [vec![ok], vec![ok, literal], vec![err, ok]] {
            for task in [TableTask::Selection, TableTask::Revisions] {
                assert_eq!(
                    calculation_reminder(Some(task), calls.iter().copied()),
                    None
                );
            }
        }
    }

    #[test]
    fn only_cross_field_reuse_triggers_a_quantitative_citation_review() {
        let text = r#"{"date":{"value":"spring","sources":["note"]},"mass":{"value":15,"sources":["scale","note"]}}"#;
        assert!(shared_citation(text));
        for other in [
            text.replace("spring", "autumn")
                .replace("scale", "note2")
                .replace(r#""sources":["note"]"#, r#""sources":["calendar"]"#),
            text.replace(r#""scale","#, ""),
            text.replace(r#""spring""#, "12"),
            text.replace("15", r#""high""#),
        ] {
            assert!(!shared_citation(&other));
        }
        assert!(!shared_citation("not json"));
    }

    #[test]
    fn flag_only_a_near_match_with_an_attributed_source() {
        let src = "4: abc12 notes mention that the inlet valve failed on startup.";
        let report =
            r#"{"finding":{"value":"lab inlet valve failed on startup","sources":["ABC12"]}}"#;
        assert!(possible_attribution(report, src));
        assert!(!possible_attribution(&report.replace("lab ", ""), src));
        assert!(!possible_attribution(
            &report.replace("ABC12", "ABC16"),
            src
        ));
        assert!(!possible_attribution(
            &report.replace("lab inlet valve failed on startup", "not supported"),
            src
        ));
        assert!(!possible_attribution("[]", src));
    }
}

#[cfg(test)]
mod snapshot_bound_tests {
    use super::*;

    #[test]
    fn snapshot_review_skips_comments_and_quoted_text() {
        assert!(suspect_lower_bound("-- snapshot header\nt >= 17", 17));
        assert!(suspect_lower_bound("/* note */ t >= 17", 17));
        assert!(suspect_lower_bound("t >= 17/* not between */", 17));
        assert!(suspect_lower_bound(
            "t >= /* cutoff */ 17 -- not a window",
            17
        ));
        assert!(suspect_lower_bound("x = 'between' and t >= 17", 17));
        assert!(!suspect_lower_bound("x = 'not' and t >= '17'", 17));
        assert!(!suspect_lower_bound("t >= 1/**/7", 17));
        assert!(suspect_lower_bound("name = '--' AND t >= 17", 17));
        assert!(!suspect_lower_bound("id > 3 -- t >= 17", 17));
        assert!(!suspect_lower_bound("/* t >= 17 */", 17));
        assert!(suspect_lower_bound("status = '/*' AND t>=17", 17));
        assert!(!suspect_lower_bound("x = 't >= 17' -- t >= 17", 17));
        assert!(!suspect_lower_bound("t >= 17 /* note */ and t < 22", 17));
        assert!(!suspect_lower_bound("t >= 17 and x BETWEEN 1 and 2", 17));
    }
}
