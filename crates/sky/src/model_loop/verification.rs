// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Count failed verification rounds, not model turns or bare exit codes.
//! Receipts have already been checked against the selected contract. Borrow
//! their contents for this decision only. No diagnostics go to the live log.

use crate::{json::JsonValue as J, one_turn::Outcome};
use std::borrow::Cow;

const INSPECT: &str = "The same checks failed twice. Inspect the first failing diagnostic and the exact affected source (including whitespace). Make a targeted change before retrying. Keep all checks intact.";
const SILENT_FAILURE: &str = "A check can fail without output. For example, grep exits with 1 when no lines match. Compare the exact source and whitespace with the task requirements before retrying. Keep all checks intact.";
const REPLAN: &str = "The same checks failed four times. Reconsider the approach using the failing case and the task requirements. Avoid repeating a previous fix or weakening a check.";

#[derive(PartialEq)]
struct Check<'a> {
    id: &'a str,
    exit: &'a J,
    stdout: Cow<'a, str>,
    stderr: Cow<'a, str>,
}

// Native macOS checks run in a new disposable directory each time. Ignore
// only our own copy sequence, preserving filenames, line numbers and errors.
fn stable_output(text: &str) -> Cow<'_, str> {
    if !text.contains("/scratch/.check-") {
        return Cow::Borrowed(text);
    }
    let prefix = format!("/scratch/.check-{}-", std::process::id());
    let mut parts = text.split(&prefix);
    let mut stable = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        stable.push_str(&prefix);
        let rest = part.trim_start_matches(|c: char| c.is_ascii_digit());
        // The check may print the working directory itself (e.g. pwd).
        if rest.len() < part.len() && (rest.is_empty() || rest.starts_with(['/', '\r', '\n'])) {
            stable.push('#');
            stable.push_str(rest);
        } else {
            stable.push_str(part);
        }
    }
    Cow::Owned(stable)
}

#[derive(PartialEq)]
struct Failure<'a> {
    revision: &'a str,
    failed: Vec<Check<'a>>,
}

impl<'a> Failure<'a> {
    fn from_turn(turn: &'a Outcome) -> Option<Self> {
        let (call, earlier) = turn.tool_calls.split_last()?;
        let result = turn.tool_results.last()?;
        if turn.error.is_some()
            || call.name != "code_verify"
            || earlier.iter().any(|c| c.name == "code_verify")
            || result.get("ok")?.as_bool() != Some(true)
            || result.get("id")?.as_str()? != call.id
        {
            return None;
        }
        let revision = result.get("revision")?.as_str()?;
        let mut failed = Vec::new();
        for check in result.get("checks")?.as_array()? {
            if check.get("passed")?.as_bool()? {
                continue;
            }
            let command = check.get("command")?;
            // Incomplete or transient diagnostics cannot establish a loop.
            if command.get("timed_out")?.as_bool()? || command.get("output_truncated")?.as_bool()? {
                return None;
            }
            failed.push(Check {
                id: check.get("id")?.as_str()?,
                exit: command.get("exit_code")?,
                stdout: stable_output(command.get("stdout")?.as_str()?),
                stderr: stable_output(command.get("stderr")?.as_str()?),
            });
        }
        (!failed.is_empty()).then_some(Self { revision, failed })
    }

    // Match the CPython process-creation frame, not arbitrary permission
    // errors (which may be normal, repairable application failures).
    fn subprocess_denied(&self) -> bool {
        self.failed.iter().all(|check| {
            matches!(check.exit, J::Number(code) if code != "0")
                && check
                    .stderr
                    .rsplit_once("/subprocess.py\", line ")
                    .is_some_and(|(_, frame)| {
                        frame
                            .lines()
                            .next()
                            .is_some_and(|line| line.ends_with("in _execute_child"))
                            && frame
                                .lines()
                                .nth(1)
                                .is_some_and(|line| line.trim() == "self.pid = _fork_exec(")
                            && frame.lines().last()
                                == Some("PermissionError: [Errno 1] Operation not permitted")
                    })
        })
    }

    fn same_checks(&self, other: &Self) -> bool {
        self.failed
            .iter()
            .map(|f| f.id)
            .eq(other.failed.iter().map(|f| f.id))
    }
}

// Compaction may discard a budget reminder or shorten a read, but the
// ordinal of a committed tool result stays fixed. Never match on user text.
pub(super) fn remember(hints: &mut Vec<(usize, &'static str)>, history: &J, hint: &'static str) {
    if let Some(items) = history.as_array()
        && items.last().and_then(|v| v.get("role")).and_then(J::as_str) == Some("tool")
    {
        let ordinal = items[..items.len() - 1]
            .iter()
            .filter(|m| m.get("role").and_then(J::as_str) == Some("tool"))
            .count();
        hints.push((ordinal, hint));
    }
}

pub(super) fn review(turns: &[Outcome]) -> Result<Option<&'static str>, &'static str> {
    review_with_backend(turns, crate::command::uses_macos_sandbox())
}

fn review_with_backend(
    turns: &[Outcome],
    native: bool,
) -> Result<Option<&'static str>, &'static str> {
    if super::stalled_on_read(turns) {
        return Err("NO_READ_PROGRESS");
    }
    let Some(latest) = turns.last().and_then(Failure::from_turn) else {
        return Ok(None);
    };
    let mut rounds = vec![latest];
    for turn in turns.iter().rev().skip(1) {
        if turn.error.is_some() {
            break;
        }
        if !turn.tool_calls.iter().any(|c| c.name == "code_verify") {
            continue;
        }
        let Some(previous) = Failure::from_turn(turn) else {
            break;
        };
        if !rounds[0].same_checks(&previous) {
            break;
        }
        rounds.push(previous);
    }
    let count = rounds.len();
    if count < 2 {
        let silent_failure = rounds[0].failed.iter().all(|check| {
            matches!(check.exit, J::Number(code) if code != "0")
                && check.stdout.is_empty()
                && check.stderr.is_empty()
        });
        return Ok(silent_failure.then_some(SILENT_FAILURE));
    }
    // The native profile disallows spawning. Two independent full
    // receipts for the same checks suffice even if a source edit changed
    // the revision or temporary path. Never bypass or relax isolation.
    if native && rounds[..2].iter().all(Failure::subprocess_denied) {
        return Err(super::NATIVE_SUBPROCESS_DENIED);
    }
    // Four identical receipts, or three trips around the same two revisions.
    // A changed diagnostic or new candidate can still make useful progress.
    let same_revision = rounds[0].revision == rounds[1].revision;
    let stalled = (count >= 4 && rounds[..4].iter().all(|r| r == &rounds[0]))
        || (count >= 6 && !same_revision && rounds[..4] == rounds[2..6]);
    let fields = [
        ("turn", crate::telemetry::number(turns.len())),
        ("rounds", crate::telemetry::number(count)),
        ("same_revision", J::Bool(same_revision)),
        (
            "same_diagnostic",
            J::Bool(rounds[0].failed == rounds[1].failed),
        ),
        ("stalled", J::Bool(stalled)),
    ];
    crate::telemetry::emit("verification_repeated", &fields);
    let mut event = vec![("event".into(), J::String("verification_repeated".into()))];
    event.extend(fields.into_iter().map(|(key, value)| (key.into(), value)));
    crate::live_log::emit(event);
    if stalled {
        return Err(super::NO_VERIFY_PROGRESS);
    }
    Ok(match count {
        2 => Some(INSPECT),
        4 => Some(REPLAN),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{json, stream_turn::ToolCall};

    fn attempt(revision: u32, check: &str, message: &str, passed: bool) -> Outcome {
        let result = json::parse(&format!(
            r#"{{
            "id":"call","ok":true,"revision":"{revision:064x}",
            "checks":[{{"id":"{check}","passed":{passed},"command":{{
                "exit_code":1,"timed_out":false,"output_truncated":false,
                "stdout":"","stderr":"{message}"}}}}]
        }}"#
        ))
        .unwrap();
        Outcome {
            rejected_tool_turn: None,
            content: None,
            reasoning_content: None,
            finish_reason: Some("tool_calls".into()),
            usage: None,
            error: None,
            tool_calls: vec![ToolCall {
                index: 0,
                id: "call".into(),
                name: "code_verify".into(),
                arguments: J::Object(vec![]),
            }],
            tool_results: vec![result],
        }
    }

    fn fail(revision: u32) -> Outcome {
        attempt(revision, "qa", "missing anchor", false)
    }

    #[test]
    fn native_spawn_diagnosis_requires_two_matching_full_python_failures() {
        let denied = |rev| {
            attempt(
                rev,
                "qa",
                r#"File \"/lib/python3.15/subprocess.py\", line 2086, in _execute_child\n    self.pid = _fork_exec(\n    args)\nPermissionError: [Errno 1] Operation not permitted\n"#,
                false,
            )
        };
        assert_eq!(review_with_backend(&[denied(1)], true), Ok(None));
        assert_eq!(
            review_with_backend(&[denied(1), denied(2)], true),
            Err(super::super::NATIVE_SUBPROCESS_DENIED)
        );
        assert_eq!(
            review_with_backend(&[denied(1), denied(2)], false),
            Ok(Some(INSPECT))
        );
        let permission = attempt(
            1,
            "qa",
            "PermissionError: [Errno 1] Operation not permitted",
            false,
        );
        assert_eq!(
            review_with_backend(&[permission, denied(2)], true),
            Ok(Some(INSPECT))
        );
        assert_eq!(
            review_with_backend(&[denied(1), attempt(2, "qa", "", true), denied(3)], true),
            Ok(None)
        );
    }

    #[test]
    fn silent_failure_hint() {
        let mut turns = vec![attempt(1, "qa", "", false)];
        assert_eq!(review(&turns), Ok(Some(SILENT_FAILURE)));
        turns.push(attempt(2, "qa", "", false));
        assert_eq!(review(&turns), Ok(Some(INSPECT)));

        assert_eq!(review(&[fail(1)]), Ok(None));
        assert_eq!(review(&[fail(1), fail(2)]), Ok(Some(INSPECT)));
    }

    #[test]
    fn silent_failure_requires_a_nonzero_exit_and_all_failed_checks_to_be_silent() {
        for exit in ["0", "null"] {
            let mut zero_or_null_exit = attempt(1, "qa", "", false);
            let body = json::stringify(&zero_or_null_exit.tool_results[0]);
            zero_or_null_exit.tool_results[0] =
                json::parse(&body.replace(r#""exit_code":1"#, &format!(r#""exit_code":{exit}"#)))
                    .unwrap();
            assert_eq!(review(&[zero_or_null_exit]), Ok(None));
        }

        for field in ["timed_out", "output_truncated"] {
            let mut incomplete = attempt(1, "qa", "", false);
            let body = json::stringify(&incomplete.tool_results[0]);
            incomplete.tool_results[0] = json::parse(&body.replace(
                &format!(r#""{field}":false"#),
                &format!(r#""{field}":true"#),
            ))
            .unwrap();
            assert_eq!(review(&[incomplete]), Ok(None));
        }

        let mut mixed = attempt(1, "silent", "", false);
        let noisy = attempt(1, "noisy", "diagnostic", false);
        let noisy_check = noisy.tool_results[0]
            .get("checks")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .clone();
        let J::Object(fields) = &mut mixed.tool_results[0] else {
            unreachable!()
        };
        let (_, J::Array(checks)) = fields.iter_mut().find(|(k, _)| k == "checks").unwrap() else {
            unreachable!()
        };
        checks.push(noisy_check);
        assert_eq!(review(&[mixed]), Ok(None));
    }

    #[test]
    fn edits_and_reads_between_attempts_are_not_extra_rounds() {
        let mut turns = vec![fail(1)];
        assert_eq!(review(&turns), Ok(None));
        let mut edit = fail(1);
        edit.tool_calls[0].name = "code_change".into();
        turns.push(edit);
        assert_eq!(review(&turns), Ok(None));
        turns.push(fail(2));
        assert_eq!(review(&turns), Ok(Some(INSPECT)));
        turns.push(fail(3));
        turns.push(fail(4));
        assert_eq!(review(&turns), Ok(Some(REPLAN)));
        for revision in 5..=9 {
            turns.push(fail(revision));
            assert_eq!(review(&turns), Ok(None));
        }
        turns.push(attempt(9, "qa", "", true));
        assert_eq!(review(&turns), Ok(None));
        turns.push(fail(9));
        assert_eq!(review(&turns), Ok(None));
    }

    #[test]
    fn stop_identical_retries_and_two_revision_cycles_only_with_matching_diagnostics() {
        let mut turns = vec![fail(1), fail(1), fail(1)];
        assert_eq!(review(&turns), Ok(None));
        turns.push(fail(1));
        assert_eq!(review(&turns), Err("NO_VERIFY_PROGRESS"));
        turns.pop();
        turns.push(attempt(1, "qa", "new failure", false));
        assert_eq!(review(&turns), Ok(Some(REPLAN)));
        turns.push(attempt(1, "other", "new failure", false));
        assert_eq!(review(&turns), Ok(None));
        let mut cycle = vec![fail(1), fail(2), fail(1), fail(2), fail(1)];
        assert_eq!(review(&cycle), Ok(None));
        cycle.push(fail(2));
        assert_eq!(review(&cycle), Err("NO_VERIFY_PROGRESS"));
        let flaky: Vec<_> = (0..6)
            .map(|i| attempt(1, "qa", if i % 2 == 0 { "A" } else { "B" }, false))
            .collect();
        assert_eq!(review(&flaky), Ok(None));
    }

    #[test]
    fn incomplete_diagnostics_and_ambiguous_batches_break_the_chain() {
        for field in ["timed_out", "output_truncated"] {
            let mut last = fail(1);
            let body = json::stringify(&last.tool_results[0]);
            last.tool_results[0] = json::parse(&body.replace(
                &format!(r#""{field}":false"#),
                &format!(r#""{field}":true"#),
            ))
            .unwrap();
            assert_eq!(review(&[fail(1), fail(1), fail(1), last]), Ok(None));
        }
        let mut batch = fail(1);
        batch.tool_calls.push(fail(1).tool_calls.remove(0));
        batch.tool_results.push(fail(1).tool_results.remove(0));
        assert_eq!(review(&[fail(1), fail(1), fail(1), batch]), Ok(None));
        let mut changed = fail(1);
        changed.tool_calls.push(ToolCall {
            index: 1,
            id: "edit".into(),
            name: "code_write".into(),
            arguments: J::Object(vec![]),
        });
        changed.tool_results.push(J::Null);
        assert_eq!(review(&[fail(1), fail(1), fail(1), changed]), Ok(None));
    }

    #[test]
    fn ignore_only_the_native_check_copy_sequence() {
        let path = |n: u32, file: &str, line: u32| {
            format!(
                "/project/scratch/.check-{}-{n}/{file}, line {line}",
                std::process::id()
            )
        };
        let cwd = |n: u32| format!("/project/scratch/.check-{}-{n}", std::process::id());
        for end in ["", "\n", "\r\n", "\r"] {
            assert_eq!(
                stable_output(&format!("{}{end}", cwd(1))),
                stable_output(&format!("{}{end}", cwd(12)))
            );
        }
        assert_ne!(
            stable_output(&format!("{}.txt", cwd(1))),
            stable_output(&format!("{}.txt", cwd(12)))
        );
        let first = path(1, "check.py", 9);
        assert_eq!(
            stable_output(&first),
            stable_output(&path(12, "check.py", 9))
        );
        assert_ne!(
            stable_output(&first),
            stable_output(&path(12, "check.py", 10))
        );
        assert_ne!(
            stable_output(&first),
            stable_output(&path(12, "other.py", 9))
        );
        assert_ne!(
            stable_output("/input/.check-1-2/data"),
            stable_output("/input/.check-1-3/data")
        );
    }
}
