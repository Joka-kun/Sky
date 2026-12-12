// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

pub(super) struct Candidate<'a> {
    pub verification: &'a JsonValue,
    pub receipt: receipt::Receipt,
    pub snapshots: BTreeMap<String, sky::native_fs::FileSnapshot>,
}

pub(super) struct Assessment<'a> {
    pub candidate: Option<Candidate<'a>>,
    pub error: Option<String>,
    pub error_code: Option<&'static str>,
    pub status: Option<&'static str>,
    pub handoff: Option<(&'static str, &'a str)>,
    pub checks_exceeded: Vec<String>,
}

impl Run<'_> {
    pub(super) fn assess<'a>(
        &self,
        docs: &contract::Documents,
        response: &'a JsonValue,
        exit: &WorkerExit,
    ) -> Assessment<'a> {
        let run = &self.run;
        let Plan {
            selection, scope, ..
        } = &self.plan;
        let interruption = exit.interruption();
        let verification = if *exit == WorkerExit::Exited(Some(0)) {
            completed_verification(response, &docs.check_ids)
        } else {
            None
        };
        let ok = verification.is_some();
        let mut error: Option<String> = interruption.map(str::to_string).or_else(|| {
            response
                .get("error")
                .and_then(JsonValue::as_str)
                .map(str::to_string)
        });
        let mut error_code = None;
        if !ok && error.as_deref() == Some("TOOL_FAILED") && check_backend_failed(response) {
            error_code = Some("CHECK_BACKEND_FAILED");
        }
        let mut candidate = None;
        if let Some(verification) = verification {
            match validate_verified(
                run,
                response,
                verification,
                selection,
                &scope.writable,
                &scope.creates,
                &docs.check_ids,
            ) {
                Ok((value, snaps)) => {
                    candidate = Some(Candidate {
                        verification,
                        receipt: value,
                        snapshots: snaps,
                    });
                }
                Err(failure) => {
                    error = Some(format!("CANDIDATE_INVALIDATED: {failure}"));
                }
            }
        }
        let ok = candidate.is_some();
        let mut status = match error.as_deref() {
            Some("CANCELLED") => Some("CANCELLED"),
            Some("DEADLINE_EXCEEDED" | "CHECK_TIMEOUT") => Some("TIMEOUT"),
            _ => None,
        };
        let handoff = if !ok && error.as_deref() == Some("SESSION_TERMINAL") {
            accepted_handoff(response)
        } else {
            None
        };
        if let Some((reason, _)) = handoff {
            status = Some(reason);
            error = Some(reason.into());
        }
        let mut checks_exceeded = Vec::new();
        if !ok
            && error
                .as_deref()
                .is_none_or(|code| code == "INCOMPLETE_SUBMISSION")
        {
            checks_exceeded = timed_out_checks(response, &docs.check_ids);
            if checks_exceeded.is_empty() {
                status = Some("INCOMPLETE_SUBMISSION");
                if error.is_none() {
                    error = Some(if failed_submission_tool(response) {
                        "INCOMPLETE_SUBMISSION: a tool failed in the last submission turn. Resolve the failure and retry code_verify with complete:true.".into()
                    } else {
                        "INCOMPLETE_SUBMISSION: no successful final verification was recorded. Resolve any remaining issues and retry code_verify with complete:true.".into()
                    });
                }
            } else {
                error = Some("CHECK_TIMEOUT".into());
                status = Some("TIMEOUT");
            }
        }

        Assessment {
            candidate,
            error,
            error_code,
            status,
            handoff,
            checks_exceeded,
        }
    }
}

pub(super) fn failed_submission_tool(response: &JsonValue) -> bool {
    let turns = response
        .get("turns")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten();
    for turn in turns.rev() {
        let calls = turn.get("tool_calls").and_then(JsonValue::as_array);
        let results = turn.get("tool_results").and_then(JsonValue::as_array);
        let (Some(calls), Some(results)) = (calls, results) else {
            continue;
        };
        if calls.len() != results.len() {
            continue;
        }
        if let Some(verify_index) = calls.iter().rposition(|call| {
            call.get("name").and_then(JsonValue::as_str) == Some("code_verify")
                && call
                    .get("arguments")
                    .and_then(|arguments| arguments.get("complete"))
                    == Some(&JsonValue::Bool(true))
        }) {
            return calls[..verify_index]
                .iter()
                .zip(&results[..verify_index])
                .any(|(call, result)| {
                    call.get("id")
                        .and_then(JsonValue::as_str)
                        .zip(result.get("id").and_then(JsonValue::as_str))
                        .is_some_and(|(call_id, result_id)| call_id == result_id)
                        && result.get("ok") == Some(&JsonValue::Bool(false))
                });
        }
    }
    false
}

fn json_truthy(value: &JsonValue) -> bool {
    match value {
        JsonValue::Null => false,
        JsonValue::Bool(value) => *value,
        JsonValue::Number(value) => value.parse::<f64>().is_ok_and(|number| number != 0.0),
        JsonValue::String(value) => !value.is_empty(),
        JsonValue::Array(value) => !value.is_empty(),
        JsonValue::Object(value) => !value.is_empty(),
    }
}

pub(super) fn completed_verification<'a>(
    response: &'a JsonValue,
    check_ids: &[String],
) -> Option<&'a JsonValue> {
    if response.get("error").is_some_and(json_truthy) {
        return None;
    }
    let turns = response.get("turns")?.as_array()?;
    let last = turns.last()?;
    if last
        .get("error")
        .is_some_and(|error| !matches!(error, JsonValue::Null))
    {
        return None;
    }
    let calls = last.get("tool_calls")?.as_array()?;
    let results = last.get("tool_results")?.as_array()?;
    if calls.is_empty()
        || calls.len() != results.len()
        || !results
            .iter()
            .all(|result| result.get("ok") == Some(&JsonValue::Bool(true)))
    {
        return None;
    }
    let call = calls.last()?;
    let result = results.last()?;
    if call.get("name").and_then(JsonValue::as_str) != Some("code_verify")
        || call
            .get("arguments")
            .and_then(|arguments| arguments.get("complete"))
            != Some(&JsonValue::Bool(true))
        || result.get("id") != call.get("id")
    {
        return None;
    }
    let checks = result.get("checks")?.as_array()?;
    if checks
        .iter()
        .any(|check| check.get("id").and_then(JsonValue::as_str).is_none())
    {
        return None;
    }
    let observed: BTreeSet<&str> = checks
        .iter()
        .filter_map(|check| check.get("id").and_then(JsonValue::as_str))
        .collect();
    let expected: BTreeSet<&str> = check_ids.iter().map(String::as_str).collect();
    if observed != expected
        || !checks
            .iter()
            .all(|check| check.get("passed") == Some(&JsonValue::Bool(true)))
    {
        return None;
    }
    Some(result)
}

pub(super) fn verification_matches_receipt(verification: &JsonValue, revision: &str) -> bool {
    verification.get("revision").and_then(JsonValue::as_str) == Some(revision)
        && verification
            .get("checks")
            .and_then(JsonValue::as_array)
            .is_some_and(|checks| {
                checks.iter().all(|check| {
                    check.get("revision").and_then(JsonValue::as_str) == Some(revision)
                })
            })
}

/// Only an acknowledged terminal call can publish a worker message to the parent.
pub(super) fn accepted_handoff(response: &JsonValue) -> Option<(&'static str, &str)> {
    let turn = response.get("turns")?.as_array()?.last()?;
    let calls = turn.get("tool_calls")?.as_array()?;
    let results = turn.get("tool_results")?.as_array()?;
    calls.iter().zip(results).find_map(|(call, result)| {
        let id = call.get("id")?.as_str()?;
        let args = call.get("arguments")?;
        if call.get("name")?.as_str()? != "code_task"
            || result.get("id")?.as_str()? != id
            || !result.get("ok")?.as_bool()?
        {
            return None;
        }
        let status = match (
            args.get("action")?.as_str()?,
            result.get("status")?.as_str()?,
        ) {
            ("request_context", "needs_context") => "NEEDS_CONTEXT",
            ("blocked", "blocked") => "BLOCKED",
            _ => return None,
        };
        let text = result.get("text")?.as_str()?;
        if text != args.get("text")?.as_str()?
            || text.is_empty()
            || text.chars().count() > sky::session::MAX_HANDOFF_TEXT_CHARS
        {
            return None;
        }
        Some((status, text))
    })
}

pub(super) fn check_backend_failed(response: &JsonValue) -> bool {
    response
        .get("turns")
        .and_then(JsonValue::as_array)
        .and_then(|turns| turns.last())
        .and_then(|turn| turn.get("tool_results"))
        .and_then(JsonValue::as_array)
        .is_some_and(|results| {
            results.iter().any(|result| {
                result.get("code").and_then(JsonValue::as_str) == Some("CHECK_BACKEND_FAILED")
            })
        })
}

fn validate_verified(
    run: &Path,
    response: &JsonValue,
    verification: &JsonValue,
    selection: &Selection,
    writable: &[String],
    creates: &[String],
    check_ids: &[String],
) -> Result<
    (
        receipt::Receipt,
        BTreeMap<String, sky::native_fs::FileSnapshot>,
    ),
    String,
> {
    let receipt = receipt::load(&run.join("state"))?;
    if receipt::last_verification_revision(response) != Some(receipt.revision.as_str())
        || !verification_matches_receipt(verification, &receipt.revision)
    {
        return Err("Candidate receipt does not match the acceptance revision".into());
    }
    let observed = receipt::last_check_ids(response);
    if observed != check_ids.iter().cloned().collect() {
        return Err("Acceptance checks differ from the sealed selection".into());
    }
    if receipt
        .files
        .keys()
        .any(|name| !selection.files.contains_key(name) && !creates.contains(name))
    {
        return Err(
            "Candidate contains a file outside the selected paths and create grants".into(),
        );
    }
    for (name, baseline) in selection.baselines() {
        if !writable.contains(&name) && receipt.files.get(&name) != Some(&baseline) {
            return Err(format!("Candidate changed read-only input: {name}"));
        }
    }
    let candidate = run.join("state/prepared/workspace");
    if !candidate.is_dir() {
        return Err("Candidate workspace missing".into());
    }
    let snaps = receipt.capture(&candidate, writable)?;
    Ok((receipt, snaps))
}

fn visit_verified_checks(response: &JsonValue, mut visit: impl FnMut(&JsonValue)) {
    for turn in response
        .get("turns")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
    {
        let calls = turn.get("tool_calls").and_then(JsonValue::as_array);
        let results = turn.get("tool_results").and_then(JsonValue::as_array);
        let (Some(calls), Some(results)) = (calls, results) else {
            continue;
        };
        for (call, result) in calls.iter().zip(results.iter()) {
            let Some(call_id) = call.get("id").and_then(JsonValue::as_str) else {
                continue;
            };
            if call.get("name").and_then(JsonValue::as_str) != Some("code_verify")
                || result.get("id").and_then(JsonValue::as_str) != Some(call_id)
                || result.get("ok") != Some(&JsonValue::Bool(true))
            {
                continue;
            }
            for check in result
                .get("checks")
                .and_then(JsonValue::as_array)
                .into_iter()
                .flatten()
            {
                visit(check);
            }
        }
    }
}

pub(super) fn timed_out_checks(response: &JsonValue, check_ids: &[String]) -> Vec<String> {
    let mut latest = BTreeMap::new();
    visit_verified_checks(response, |check| {
        if let Some(id) = check.get("id").and_then(JsonValue::as_str) {
            let timed_out = check.get("passed") == Some(&JsonValue::Bool(false))
                && check.get("command").and_then(|cmd| cmd.get("timed_out"))
                    == Some(&JsonValue::Bool(true));
            latest.insert(id.to_string(), timed_out);
        }
    });
    check_ids
        .iter()
        .filter(|id| latest.get(*id) == Some(&true))
        .cloned()
        .collect()
}

// Keep at most one unresolved failure per sealed check, in observation order.
pub(super) struct FailedChecks<'a> {
    required: &'a [String],
    failures: Vec<(&'a str, i32)>,
    saw_live_attempt: bool,
}

impl<'a> FailedChecks<'a> {
    pub(super) fn new(required: &'a [String]) -> Self {
        Self {
            required,
            failures: Vec::new(),
            saw_live_attempt: false,
        }
    }

    fn observe(&mut self, id: &str, failed_exit: Option<i32>) -> bool {
        let Some(id) = self
            .required
            .iter()
            .find(|required| required.as_str() == id)
        else {
            return false;
        };
        self.failures
            .retain(|(previous, _)| *previous != id.as_str());
        if let Some(code) = failed_exit {
            self.failures.push((id.as_str(), code));
        }
        true
    }

    pub(super) fn observe_live(&mut self, event: &JsonValue) {
        let Some(id) = event.get("id").and_then(JsonValue::as_str) else {
            return;
        };
        let failed_exit = match event.get("event").and_then(JsonValue::as_str) {
            Some("check_start" | "check_error") => None,
            Some("check_done") => event
                .get("exit_code")
                .and_then(JsonValue::as_i64)
                .and_then(|code| i32::try_from(code).ok())
                .filter(|code| {
                    *code != 0 || event.get("timed_out").and_then(JsonValue::as_bool) == Some(true)
                }),
            _ => return,
        };
        self.saw_live_attempt |= self.observe(id, failed_exit);
    }

    pub(super) fn last(mut self, response: &JsonValue) -> Option<JsonValue> {
        // A terminal worker can stop before its latest turn reaches stdout.
        if !self.saw_live_attempt {
            visit_verified_checks(response, |check| {
                if let Some(id) = check.get("id").and_then(JsonValue::as_str) {
                    let failed_exit = check
                        .get("command")
                        .and_then(|cmd| cmd.get("exit_code"))
                        .and_then(JsonValue::as_i64)
                        .and_then(|code| i32::try_from(code).ok())
                        .filter(|_| {
                            check.get("passed").and_then(JsonValue::as_bool) == Some(false)
                        });
                    self.observe(id, failed_exit);
                }
            });
        }
        let (id, code) = self.failures.last()?;
        Some(obj(vec![
            ("id", s(*id)),
            ("exit_code", JsonValue::Number(code.to_string())),
        ]))
    }
}
