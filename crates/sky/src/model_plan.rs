// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::json::{self, JsonValue};
use crate::sealed::{self, Draft, Policy};

const INVALID_PLAN: &str = "INVALID_PLAN";

fn check_string_scalar_count(
    s: &str,
    byte_min: usize,
    byte_max: usize,
    nonblank: bool,
    scalar_max: usize,
) -> Result<(), &'static str> {
    let blen = s.len();
    if blen < byte_min || blen > byte_max {
        return Err(INVALID_PLAN);
    }
    if nonblank && s.trim().is_empty() {
        return Err(INVALID_PLAN);
    }
    let scount = s.chars().count();
    if scount > scalar_max {
        return Err(INVALID_PLAN);
    }
    Ok(())
}

fn check_string_raw(s: &str, byte_min: usize, byte_max: usize) -> Result<(), &'static str> {
    let blen = s.len();
    if blen < byte_min || blen > byte_max {
        return Err(INVALID_PLAN);
    }
    Ok(())
}

fn admit_policy(policy: &Policy) -> Result<(), &'static str> {
    if policy.read.len() > 2048
        || policy.write.len() > 256
        || policy.checks.len() > 32
        || policy.commands.len() > 32
    {
        return Err(INVALID_PLAN);
    }

    for p in &policy.read {
        check_string_raw(p.as_str(), 1, 240)?;
    }
    for p in &policy.write {
        check_string_raw(p.as_str(), 1, 240)?;
    }
    for row in &policy.checks {
        check_string_raw(row.id.as_str(), 1, 48)?;
        check_string_raw(row.cwd.as_str(), 1, 240)?;
    }
    for row in &policy.commands {
        check_string_raw(row.id.as_str(), 1, 48)?;
        check_string_raw(row.cwd.as_str(), 1, 240)?;
    }

    if policy.budgets.model_calls != 0
        && (policy.budgets.model_calls < 1 || policy.budgets.model_calls > 40)
    {
        return Err(INVALID_PLAN);
    }
    if policy.budgets.tool_calls != u64::MAX
        && (policy.budgets.tool_calls < 1 || policy.budgets.tool_calls > 256)
    {
        return Err(INVALID_PLAN);
    }
    if policy.budgets.seconds != 0 && (policy.budgets.seconds < 1 || policy.budgets.seconds > 1800)
    {
        return Err(INVALID_PLAN);
    }
    if !(1..=sealed::MAX_CONTEXT_BUDGET).contains(&policy.budgets.context_chars) {
        return Err(INVALID_PLAN);
    }

    for p in &policy.read {
        crate::contract::validate_path_syntax(p.as_str(), false).map_err(|_| INVALID_PLAN)?;
    }
    for p in &policy.write {
        crate::contract::validate_path_syntax(p.as_str(), true).map_err(|_| INVALID_PLAN)?;
    }

    for i in 0..policy.read.len() {
        for j in (i + 1)..policy.read.len() {
            if policy.read[i] == policy.read[j] {
                return Err(INVALID_PLAN);
            }
        }
    }
    for i in 0..policy.write.len() {
        for j in (i + 1)..policy.write.len() {
            if policy.write[i] == policy.write[j] {
                return Err(INVALID_PLAN);
            }
        }
    }

    for row in &policy.checks {
        sealed::validate_id_syntax(row.id.as_str()).map_err(|_| INVALID_PLAN)?;
        if row.cwd != "." {
            crate::contract::validate_path_syntax(row.cwd.as_str(), false)
                .map_err(|_| INVALID_PLAN)?;
        }
    }
    for row in &policy.commands {
        sealed::validate_id_syntax(row.id.as_str()).map_err(|_| INVALID_PLAN)?;
        if row.cwd != "." {
            crate::contract::validate_path_syntax(row.cwd.as_str(), false)
                .map_err(|_| INVALID_PLAN)?;
        }
    }

    for i in 0..policy.checks.len() {
        for j in (i + 1)..policy.checks.len() {
            if policy.checks[i].id == policy.checks[j].id {
                return Err(INVALID_PLAN);
            }
        }
    }
    for i in 0..policy.commands.len() {
        for j in (i + 1)..policy.commands.len() {
            if policy.commands[i].id == policy.commands[j].id {
                return Err(INVALID_PLAN);
            }
        }
    }
    for c in &policy.checks {
        for cmd in &policy.commands {
            if c.id == cmd.id {
                return Err(INVALID_PLAN);
            }
        }
    }

    Ok(())
}

fn check_no_duplicate_keys(entries: &[(String, JsonValue)]) -> Result<(), &'static str> {
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            if entries[i].0 == entries[j].0 {
                return Err(INVALID_PLAN);
            }
        }
    }
    Ok(())
}

fn find_field<'a>(
    entries: &'a [(String, JsonValue)],
    key: &str,
) -> Result<&'a JsonValue, &'static str> {
    for entry in entries {
        if entry.0 == key {
            return Ok(&entry.1);
        }
    }
    Err(INVALID_PLAN)
}

pub fn validate(text: &str, policy: &Policy) -> Result<JsonValue, &'static str> {
    let tlen = text.len();
    if !(1..=16384).contains(&tlen) {
        return Err(INVALID_PLAN);
    }

    admit_policy(policy)?;

    let parsed_root = json::parse(text).map_err(|_| INVALID_PLAN)?;
    let root_obj = parsed_root.as_object().ok_or(INVALID_PLAN)?;
    let root_len = root_obj.len();
    if root_len != 3 && root_len != 4 {
        return Err(INVALID_PLAN);
    }

    check_no_duplicate_keys(root_obj.as_slice())?;

    let schema_ver = find_field(root_obj.as_slice(), "schema_version")?;
    match schema_ver.as_integer_lexeme() {
        Some("1") => {}
        _ => return Err(INVALID_PLAN),
    }

    let status_val = find_field(root_obj.as_slice(), "status")?;
    let status_str = status_val.as_str().ok_or(INVALID_PLAN)?;

    if status_str == "ready" {
        if root_len != 3 {
            return Err(INVALID_PLAN);
        }
        let draft_val = find_field(root_obj.as_slice(), "draft")?;
        let draft_obj = draft_val.as_object().ok_or(INVALID_PLAN)?;
        if draft_obj.len() != 10 {
            return Err(INVALID_PLAN);
        }
        check_no_duplicate_keys(draft_obj.as_slice())?;

        let d_ver = find_field(draft_obj.as_slice(), "schema_version")?;
        match d_ver.as_integer_lexeme() {
            Some("2") => {}
            _ => return Err(INVALID_PLAN),
        }

        let d_task_id = find_field(draft_obj.as_slice(), "task_id")?;
        let task_id_str = d_task_id.as_str().ok_or(INVALID_PLAN)?;
        check_string_raw(task_id_str, 1, 64)?;

        let d_goal = find_field(draft_obj.as_slice(), "goal")?;
        let goal_str = d_goal.as_str().ok_or(INVALID_PLAN)?;
        check_string_scalar_count(goal_str, 1, 16000, true, 4000)?;

        let d_inputs = find_field(draft_obj.as_slice(), "inputs")?;
        let inputs_arr = d_inputs.as_array().ok_or(INVALID_PLAN)?;
        if inputs_arr.len() > 2048 {
            return Err(INVALID_PLAN);
        }
        for item in inputs_arr {
            let s = item.as_str().ok_or(INVALID_PLAN)?;
            check_string_raw(s, 1, 240)?;
        }

        let d_scope = find_field(draft_obj.as_slice(), "scope")?;
        let scope_obj = d_scope.as_object().ok_or(INVALID_PLAN)?;
        if scope_obj.len() != 1 {
            return Err(INVALID_PLAN);
        }
        check_no_duplicate_keys(scope_obj.as_slice())?;
        let scope_write = find_field(scope_obj.as_slice(), "write")?;
        let write_arr = scope_write.as_array().ok_or(INVALID_PLAN)?;
        if write_arr.is_empty() || write_arr.len() > 64 {
            return Err(INVALID_PLAN);
        }
        for item in write_arr {
            let s = item.as_str().ok_or(INVALID_PLAN)?;
            check_string_raw(s, 1, 240)?;
        }

        let d_checks = find_field(draft_obj.as_slice(), "checks")?;
        let checks_arr = d_checks.as_array().ok_or(INVALID_PLAN)?;
        if checks_arr.is_empty() || checks_arr.len() > 16 {
            return Err(INVALID_PLAN);
        }
        for item in checks_arr {
            let s = item.as_str().ok_or(INVALID_PLAN)?;
            check_string_raw(s, 1, 48)?;
        }

        let d_commands = find_field(draft_obj.as_slice(), "commands")?;
        let commands_arr = d_commands.as_array().ok_or(INVALID_PLAN)?;
        if commands_arr.len() > 16 {
            return Err(INVALID_PLAN);
        }
        for item in commands_arr {
            let s = item.as_str().ok_or(INVALID_PLAN)?;
            check_string_raw(s, 1, 48)?;
        }

        let d_context = find_field(draft_obj.as_slice(), "context")?;
        let context_obj = d_context.as_object().ok_or(INVALID_PLAN)?;
        if context_obj.len() != 1 {
            return Err(INVALID_PLAN);
        }
        check_no_duplicate_keys(context_obj.as_slice())?;
        let context_summary = find_field(context_obj.as_slice(), "summary")?;
        let summary_str = context_summary.as_str().ok_or(INVALID_PLAN)?;
        check_string_scalar_count(summary_str, 0, 16000, false, 12000)?;

        let d_requirements = find_field(draft_obj.as_slice(), "requirements")?;
        let reqs_arr = d_requirements.as_array().ok_or(INVALID_PLAN)?;
        if reqs_arr.is_empty() || reqs_arr.len() > 24 {
            return Err(INVALID_PLAN);
        }
        for req in reqs_arr {
            let req_obj = req.as_object().ok_or(INVALID_PLAN)?;
            if req_obj.len() != 3 {
                return Err(INVALID_PLAN);
            }
            check_no_duplicate_keys(req_obj.as_slice())?;

            let r_text = find_field(req_obj.as_slice(), "text")?;
            let r_text_str = r_text.as_str().ok_or(INVALID_PLAN)?;
            check_string_scalar_count(r_text_str, 1, 4000, true, 1000)?;

            let r_source = find_field(req_obj.as_slice(), "source")?;
            let r_source_str = r_source.as_str().ok_or(INVALID_PLAN)?;
            check_string_raw(r_source_str, 1, 240)?;

            let r_checks = find_field(req_obj.as_slice(), "checks")?;
            let r_checks_arr = r_checks.as_array().ok_or(INVALID_PLAN)?;
            if r_checks_arr.is_empty() || r_checks_arr.len() > 16 {
                return Err(INVALID_PLAN);
            }
            for rc in r_checks_arr {
                let rc_str = rc.as_str().ok_or(INVALID_PLAN)?;
                check_string_raw(rc_str, 1, 48)?;
            }
        }

        let d_budgets = find_field(draft_obj.as_slice(), "budgets")?;
        let budgets_obj = d_budgets.as_object().ok_or(INVALID_PLAN)?;
        if budgets_obj.len() != 4 {
            return Err(INVALID_PLAN);
        }
        check_no_duplicate_keys(budgets_obj.as_slice())?;
        let _ = find_field(budgets_obj.as_slice(), "model_calls")?;
        let _ = find_field(budgets_obj.as_slice(), "tool_calls")?;
        let _ = find_field(budgets_obj.as_slice(), "seconds")?;
        let _ = find_field(budgets_obj.as_slice(), "context_chars")?;

        let serialized_draft = json::stringify(draft_val);
        let parsed_draft: Draft =
            sealed::parse_draft(serialized_draft.as_str()).map_err(|_| INVALID_PLAN)?;
        sealed::validate_draft_authority(&parsed_draft, policy).map_err(|_| INVALID_PLAN)?;

        let out = vec![
            ("status".to_string(), JsonValue::String("ready".to_string())),
            ("advisory_only".to_string(), JsonValue::Bool(true)),
            (
                "task_id".to_string(),
                JsonValue::String(task_id_str.to_string()),
            ),
            (
                "input_count".to_string(),
                JsonValue::Number(inputs_arr.len().to_string()),
            ),
            (
                "write_count".to_string(),
                JsonValue::Number(write_arr.len().to_string()),
            ),
            (
                "check_count".to_string(),
                JsonValue::Number(checks_arr.len().to_string()),
            ),
            (
                "command_count".to_string(),
                JsonValue::Number(commands_arr.len().to_string()),
            ),
        ];

        Ok(JsonValue::Object(out))
    } else if status_str == "needs_context" {
        if root_len != 4 {
            return Err(INVALID_PLAN);
        }
        let goal_val = find_field(root_obj.as_slice(), "goal")?;
        let goal_str = goal_val.as_str().ok_or(INVALID_PLAN)?;
        check_string_scalar_count(goal_str, 1, 4000, true, 1000)?;

        let req_inputs_val = find_field(root_obj.as_slice(), "requested_inputs")?;
        let req_inputs_arr = req_inputs_val.as_array().ok_or(INVALID_PLAN)?;
        if req_inputs_arr.is_empty() || req_inputs_arr.len() > 16 {
            return Err(INVALID_PLAN);
        }

        for item in req_inputs_arr {
            let s = item.as_str().ok_or(INVALID_PLAN)?;
            check_string_raw(s, 1, 240)?;
        }

        for i in 0..req_inputs_arr.len() {
            let si = req_inputs_arr[i].as_str().ok_or(INVALID_PLAN)?;
            crate::contract::validate_path_syntax(si, false).map_err(|_| INVALID_PLAN)?;
            for other in &req_inputs_arr[i + 1..] {
                let sj = other.as_str().ok_or(INVALID_PLAN)?;
                if si == sj {
                    return Err(INVALID_PLAN);
                }
            }
            let mut matched = false;
            for p in &policy.read {
                if p.as_str() == si {
                    matched = true;
                    break;
                }
            }
            if !matched {
                return Err(INVALID_PLAN);
            }
        }

        let mut out_req = Vec::with_capacity(req_inputs_arr.len());
        for item in req_inputs_arr {
            let s = item.as_str().ok_or(INVALID_PLAN)?;
            out_req.push(JsonValue::String(s.to_string()));
        }

        let out = vec![
            (
                "status".to_string(),
                JsonValue::String("needs_context".to_string()),
            ),
            ("advisory_only".to_string(), JsonValue::Bool(true)),
            ("requested_inputs".to_string(), JsonValue::Array(out_req)),
        ];

        Ok(JsonValue::Object(out))
    } else {
        Err(INVALID_PLAN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_accepts_contract_context_budget() {
        let mut policy = sealed::parse_policy(r#"{"read":["a.py"],"write":["a.py"],"commands":[],"checks":[],"budgets":{"model_calls":8,"tool_calls":40,"seconds":120,"context_chars":16000}}"#).unwrap();
        let plan = r#"{"schema_version":1,"status":"needs_context","goal":"Read the selected file","requested_inputs":["a.py"]}"#;
        for context in [sealed::DEFAULT_CONTEXT_BUDGET, sealed::MAX_CONTEXT_BUDGET] {
            policy.budgets.context_chars = context;
            assert!(validate(plan, &policy).is_ok());
        }
        policy.budgets.context_chars = sealed::MAX_CONTEXT_BUDGET + 1;
        assert_eq!(validate(plan, &policy), Err(INVALID_PLAN));
    }
}
