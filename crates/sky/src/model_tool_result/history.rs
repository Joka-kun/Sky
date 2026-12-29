// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::budget::{
    CONTEXT_LIMIT, HARD_MAX_BYTES, PROTOCOL_ERROR, admit_raw_len, canonical_len, i32_exit,
    validate_budget,
};
use super::commands::{pc_command_shape, pr_command};
use super::diagnostics::{DIAGNOSTIC_TOTAL_BYTES, hp_check_fields, hp_diagnostic_bytes};
use super::fields::{pr_bool, pr_field, pr_hex, pr_id, pr_object, pr_public_checks, pr_string};
use super::task::tp_check_min_arr;
use super::validation::{rv_code, rv_tool, rv_tool_call_id, rv_ui_kind, validate};
const PREFIX_KEYS: [&str; 2] = ["role", "content"];
const ASSISTANT_KEYS: [&str; 3] = ["role", "content", "tool_calls"];
const CALL_KEYS: [&str; 3] = ["id", "type", "function"];
const FUNC_KEYS: [&str; 2] = ["name", "arguments"];
const TOOL_KEYS: [&str; 3] = ["role", "tool_call_id", "content"];

use super::projection::trusted_error_hint;
use crate::json::JsonValue;

fn wh_prefix_msg(v: &crate::json::JsonValue, max: usize) -> Result<(), &'static str> {
    let fields = pr_object(v, &PREFIX_KEYS, max)?;
    let r_val = pr_field(fields, "role")?;
    let role = pr_string(r_val, 16, max)?;
    if role != "system" && role != "user" {
        return Err(PROTOCOL_ERROR);
    }
    let c_val = pr_field(fields, "content")?;
    let content = pr_string(c_val, HARD_MAX_BYTES, max)?;
    if content.is_empty() {
        return Err(PROTOCOL_ERROR);
    }
    Ok(())
}
fn wh_call_item(v: &crate::json::JsonValue, max: usize) -> Result<&str, &'static str> {
    let fields = pr_object(v, &CALL_KEYS, max)?;
    let id_val = pr_field(fields, "id")?;
    let id = pr_string(id_val, 256, max)?;
    let ty_val = pr_field(fields, "type")?;
    let ty = pr_string(ty_val, 16, max)?;
    if ty != "function" {
        return Err(PROTOCOL_ERROR);
    }
    let fn_val = pr_field(fields, "function")?;
    let fn_fields = pr_object(fn_val, &FUNC_KEYS, max)?;
    let name_val = pr_field(fn_fields, "name")?;
    let name = pr_string(name_val, 64, max)?;
    let _ = rv_tool(name)?;
    let args_val = pr_field(fn_fields, "arguments")?;
    let _ = pr_string(args_val, HARD_MAX_BYTES, max)?;
    Ok(id)
}
fn wh_tool_msg(v: &crate::json::JsonValue, max: usize, expected: &str) -> Result<(), &'static str> {
    let fields = pr_object(v, &TOOL_KEYS, max)?;
    let r_val = pr_field(fields, "role")?;
    let role = pr_string(r_val, 16, max)?;
    if role != "tool" {
        return Err(PROTOCOL_ERROR);
    }
    let id_val = pr_field(fields, "tool_call_id")?;
    let id = pr_string(id_val, 256, max)?;
    if id != expected {
        return Err(PROTOCOL_ERROR);
    }
    let c_val = pr_field(fields, "content")?;
    let _ = pr_string(c_val, HARD_MAX_BYTES, max)?;
    Ok(())
}
pub fn ph_wrapper(
    messages: &crate::json::JsonValue,
    public_checks: &[String],
    max: usize,
) -> Result<(), &'static str> {
    validate_budget(max)?;
    pr_public_checks(public_checks, max)?;
    let msgs = match messages.as_array() {
        Some(arr) => arr,
        None => return Err(PROTOCOL_ERROR),
    };
    let total = msgs.len();
    if total == 0 || total > 256 {
        return Err(PROTOCOL_ERROR);
    }
    tp_check_min_arr(total, max)?;
    let mut idx = 0;
    let mut prefix_count = 0;
    while idx < total {
        let m = &msgs[idx];
        let obj = match m.as_object() {
            Some(o) => o,
            None => return Err(PROTOCOL_ERROR),
        };
        if obj.len() == 2 {
            if prefix_count >= 64 {
                return Err(PROTOCOL_ERROR);
            }
            wh_prefix_msg(m, max)?;
            prefix_count += 1;
            idx += 1;
        } else {
            break;
        }
    }
    if prefix_count == 0 {
        return Err(PROTOCOL_ERROR);
    }
    let mut _group_count = 0;
    let mut _total_calls = 0;
    while idx < total {
        let asst = &msgs[idx];
        let asst_fields = pr_object(asst, &ASSISTANT_KEYS, max)?;
        let r_val = pr_field(asst_fields, "role")?;
        let role = pr_string(r_val, 16, max)?;
        if role != "assistant" {
            return Err(PROTOCOL_ERROR);
        }
        let c_val = pr_field(asst_fields, "content")?;
        match c_val {
            crate::json::JsonValue::Null => {}
            crate::json::JsonValue::String(_) => {
                let _ = pr_string(c_val, HARD_MAX_BYTES, max)?;
            }
            _ => return Err(PROTOCOL_ERROR),
        }
        let calls_val = pr_field(asst_fields, "tool_calls")?;
        let calls_arr = match calls_val.as_array() {
            Some(arr) => arr,
            None => return Err(PROTOCOL_ERROR),
        };
        let call_count = calls_arr.len();
        if call_count == 0 || call_count > 128 {
            return Err(PROTOCOL_ERROR);
        }
        tp_check_min_arr(call_count, max)?;
        idx += 1;
        if idx + call_count > total {
            return Err(PROTOCOL_ERROR);
        }
        for call in calls_arr {
            let expected = wh_call_item(call, max)?;
            wh_tool_msg(&msgs[idx], max, expected)?;
            idx += 1;
        }
        _total_calls += call_count;
        _group_count += 1;
    }
    if idx != total {
        return Err(PROTOCOL_ERROR);
    }
    Ok(())
}
const HP_ERR_KEYS: &[&str] = &["code", "id", "ok"];
const HP_EXT_KEYS: &[&str] = &["capability", "code", "command", "id", "ok", "revision"];
const HP_VRF_KEYS: &[&str] = &["checks", "id", "ok"];

pub fn ph_public_result(
    call: &crate::stream_turn::ToolCall,
    result: &crate::json::JsonValue,
    public_checks: &[String],
    max: usize,
) -> Result<(), &'static str> {
    validate_budget(max)?;
    let _ = rv_tool(&call.name)?;
    admit_raw_len(call.id.len(), max)?;
    if call.id.len() > 256 {
        return Err(PROTOCOL_ERROR);
    }
    rv_tool_call_id(&call.id)?;
    pr_public_checks(public_checks, max)?;
    let root_obj = result.as_object().ok_or(PROTOCOL_ERROR)?;
    let r_len = root_obj.len();
    if !(3..=7).contains(&r_len) && !(call.name == "code_read" && r_len == 8) {
        return Err(PROTOCOL_ERROR);
    }
    for (k, v) in root_obj {
        admit_raw_len(k.len(), max)?;
        match v {
            crate::json::JsonValue::String(s) => admit_raw_len(s.len(), max)?,
            crate::json::JsonValue::Number(n) => admit_raw_len(n.len(), max)?,
            _ => {}
        }
    }
    if let Some(kind) = rv_ui_kind(&call.name) {
        let code_str = pr_field(root_obj, "code").ok().and_then(|v| v.as_str());
        let is_ok_compact = pr_bool(pr_field(root_obj, "ok")?).unwrap_or(false);
        let is_compact_err = !is_ok_compact
            && code_str.is_some_and(|c| c.starts_with("UI_") || c == "INVALID_ARGUMENTS");
        if is_ok_compact || is_compact_err {
            canonical_len(result, max)?;
            return crate::ui_guard::validate_tool_result(&call.id, kind, result)
                .map_err(|_| PROTOCOL_ERROR);
        }
    }
    let ok_val = pr_bool(pr_field(root_obj, "ok")?)?;
    if ok_val && call.name != "code_verify" {
        return validate(call, result, public_checks, max);
    }
    if !ok_val {
        if r_len == 4 {
            let code = result
                .get("code")
                .and_then(JsonValue::as_str)
                .ok_or(PROTOCOL_ERROR)?;
            let message = result
                .get("message")
                .and_then(JsonValue::as_str)
                .ok_or(PROTOCOL_ERROR)?;
            if trusted_error_hint(call, code, Some(message)).as_deref() != Some(message) {
                return Err(PROTOCOL_ERROR);
            }
            return validate(call, result, public_checks, max);
        } else if r_len == 3 {
            let fields = pr_object(result, HP_ERR_KEYS, max)?;
            let id_v = pr_field(fields, "id")?;
            let code_v = pr_field(fields, "code")?;
            let _ = pr_string(id_v, 256, max)?;
            let _ = pr_string(code_v, 128, max)?;
            canonical_len(result, max)?;
            let res_id = pr_id(id_v, max)?;
            rv_tool_call_id(res_id)?;
            if res_id != call.id {
                return Err(PROTOCOL_ERROR);
            }
            let code_str = pr_string(code_v, 128, max)?;
            if !rv_code(code_str) {
                return Err(PROTOCOL_ERROR);
            }
            return Ok(());
        } else if r_len == 6 && call.name == "code_run" {
            let fields = pr_object(result, HP_EXT_KEYS, max)?;
            let id_v = pr_field(fields, "id")?;
            let code_v = pr_field(fields, "code")?;
            let cmd_v = pr_field(fields, "command")?;
            let rev_v = pr_field(fields, "revision")?;
            let cap_v = pr_field(fields, "capability")?;
            let _ = pr_string(id_v, 256, max)?;
            let _ = pr_string(code_v, 128, max)?;
            pc_command_shape(cmd_v, max)?;
            let _ = pr_string(rev_v, 64, max)?;
            let _ = pr_string(cap_v, 64, max)?;
            canonical_len(result, max)?;
            let res_id = pr_id(id_v, max)?;
            rv_tool_call_id(res_id)?;
            if res_id != call.id {
                return Err(PROTOCOL_ERROR);
            }
            if pr_string(code_v, 128, max)? != "COMMAND_FAILED" {
                return Err(PROTOCOL_ERROR);
            }
            let _ = pr_hex(rev_v, max)?;
            if pr_string(cap_v, 64, max)? != crate::checks::LOCAL_CHECK_CAPABILITY
                && pr_string(cap_v, 64, max)? != "native-rootless-oci"
            {
                return Err(PROTOCOL_ERROR);
            }
            let _ = pr_command(cmd_v, max)?;
            return Ok(());
        } else {
            return Err(PROTOCOL_ERROR);
        }
    }
    if call.name != "code_verify" || r_len != 3 {
        return Err(PROTOCOL_ERROR);
    }
    let fields = pr_object(result, HP_VRF_KEYS, max)?;
    let id_v = pr_field(fields, "id")?;
    let _ = pr_string(id_v, 256, max)?;
    let chk_arr = pr_field(fields, "checks")?
        .as_array()
        .ok_or(PROTOCOL_ERROR)?;
    if chk_arr.len() != public_checks.len() || chk_arr.len() > 64 {
        return Err(PROTOCOL_ERROR);
    }
    tp_check_min_arr(chk_arr.len(), max)?;
    let mut diagnostic_bytes = 0usize;
    for item in chk_arr {
        let s_fields = hp_check_fields(item, max)?;
        diagnostic_bytes = diagnostic_bytes
            .checked_add(hp_diagnostic_bytes(s_fields))
            .ok_or(PROTOCOL_ERROR)?;
        if diagnostic_bytes > DIAGNOSTIC_TOTAL_BYTES {
            return Err(PROTOCOL_ERROR);
        }
        let s_id = pr_field(s_fields, "id")?;
        let _ = pr_string(s_id, 128, max)?;
        let _ = pr_bool(pr_field(s_fields, "passed")?)?;
        match pr_field(s_fields, "exit_code")? {
            crate::json::JsonValue::Null => {}
            crate::json::JsonValue::Number(n) => admit_raw_len(n.len(), max)?,
            _ => return Err(PROTOCOL_ERROR),
        }
    }
    canonical_len(result, max)?;
    let res_id = pr_id(id_v, max)?;
    rv_tool_call_id(res_id)?;
    if res_id != call.id {
        return Err(PROTOCOL_ERROR);
    }
    for (idx, item) in chk_arr.iter().enumerate() {
        let s_fields = hp_check_fields(item, max)?;
        let s_id_v = pr_field(s_fields, "id")?;
        let summary_id = pr_string(s_id_v, 128, max)?;
        if summary_id != public_checks[idx] {
            return Err(PROTOCOL_ERROR);
        }
        let passed = pr_bool(pr_field(s_fields, "passed")?)?;
        let exit_code = i32_exit(pr_field(s_fields, "exit_code")?, max)?;
        if passed && exit_code != Some(0) {
            return Err(PROTOCOL_ERROR);
        }
    }
    Ok(())
}
pub fn validate_public_history(
    messages: &crate::json::JsonValue,
    public_checks: &[String],
    max_bytes: usize,
) -> Result<(), &'static str> {
    ph_wrapper(messages, public_checks, max_bytes)?;
    canonical_len(messages, max_bytes)?;
    crate::model_history::validate_resume(messages, max_bytes, usize::MAX).map_err(|e| {
        if e == CONTEXT_LIMIT {
            CONTEXT_LIMIT
        } else {
            PROTOCOL_ERROR
        }
    })?;
    let items = messages.as_array().ok_or(PROTOCOL_ERROR)?;
    let mut idx = 0usize;
    while idx < items.len() {
        let msg = items.get(idx).ok_or(PROTOCOL_ERROR)?;
        let obj = msg.as_object().ok_or(PROTOCOL_ERROR)?;
        if obj.len() == 2 {
            idx += 1;
            continue;
        }
        let tool_calls = hl_field(obj, "tool_calls")?
            .as_array()
            .ok_or(PROTOCOL_ERROR)?;
        let call_count = tool_calls.len();
        for (j, call_val) in tool_calls.iter().enumerate() {
            let call_obj = call_val.as_object().ok_or(PROTOCOL_ERROR)?;
            let call_id = hl_field(call_obj, "id")?.as_str().ok_or(PROTOCOL_ERROR)?;
            let func_obj = hl_field(call_obj, "function")?
                .as_object()
                .ok_or(PROTOCOL_ERROR)?;
            let name_str = hl_field(func_obj, "name")?.as_str().ok_or(PROTOCOL_ERROR)?;
            rv_tool(name_str)?;
            let args_raw = hl_field(func_obj, "arguments")?
                .as_str()
                .ok_or(PROTOCOL_ERROR)?;
            let tool_msg_idx = idx
                .checked_add(1)
                .and_then(|v| v.checked_add(j))
                .ok_or(PROTOCOL_ERROR)?;
            let tool_msg = items.get(tool_msg_idx).ok_or(PROTOCOL_ERROR)?;
            let tool_obj = tool_msg.as_object().ok_or(PROTOCOL_ERROR)?;
            let content_raw = hl_field(tool_obj, "content")?
                .as_str()
                .ok_or(PROTOCOL_ERROR)?;
            let parsed_args = crate::json::parse(args_raw).map_err(|_| PROTOCOL_ERROR)?;
            let parsed_result = crate::json::parse(content_raw).map_err(|_| PROTOCOL_ERROR)?;
            let call = crate::stream_turn::ToolCall {
                index: j as u64,
                id: call_id.to_string(),
                name: name_str.to_string(),
                arguments: parsed_args,
            };
            ph_public_result(&call, &parsed_result, public_checks, max_bytes)?;
        }
        idx = idx
            .checked_add(1)
            .and_then(|v| v.checked_add(call_count))
            .ok_or(PROTOCOL_ERROR)?;
    }
    Ok(())
}
#[inline]
fn hl_field<'a>(
    obj: &'a [(String, crate::json::JsonValue)],
    key: &str,
) -> Result<&'a crate::json::JsonValue, &'static str> {
    for (k, v) in obj {
        if k == key {
            return Ok(v);
        }
    }
    Err(PROTOCOL_ERROR)
}

#[cfg(test)]
mod wrapper_order_tests {
    use super::*;

    #[test]
    fn history_pairs_each_reply_with_the_matching_tool_call() {
        let msgs = crate::json::parse(
            r#"[
                {"role":"user","content":"go"},
                {"role":"assistant","content":null,"tool_calls":[
                    {"id":"call_a","type":"function","function":{"name":"code_read","arguments":"{}"}},
                    {"id":"call_b","type":"function","function":{"name":"code_read","arguments":"{}"}}
                ]},
                {"role":"tool","tool_call_id":"call_b","content":"{}"},
                {"role":"tool","tool_call_id":"call_a","content":"{}"}
            ]"#,
        )
        .unwrap();
        assert_eq!(ph_wrapper(&msgs, &[], HARD_MAX_BYTES), Err(PROTOCOL_ERROR));
        let JsonValue::Array(mut rows) = msgs else {
            unreachable!()
        };
        rows.swap(2, 3);
        assert!(ph_wrapper(&JsonValue::Array(rows.clone()), &[], HARD_MAX_BYTES).is_ok());
        rows[3] = rows[2].clone();
        assert_eq!(
            ph_wrapper(&JsonValue::Array(rows), &[], HARD_MAX_BYTES),
            Err(PROTOCOL_ERROR)
        );
    }
}
