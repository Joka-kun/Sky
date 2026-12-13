// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::json::JsonValue;

pub const INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";
pub const CONTEXT_LIMIT: &str = "CONTEXT_LIMIT";
const MAX_HISTORY_BYTES: usize = crate::sealed::MAX_CONTEXT_BUDGET as usize;

fn escaped_str_len(s: &str, remaining: usize) -> Result<usize, &'static str> {
    crate::json::escaped_len(s, remaining).ok_or(CONTEXT_LIMIT)
}

fn exact_str_len(s: &str) -> Result<usize, &'static str> {
    escaped_str_len(s, usize::MAX)
}

fn add_bytes(total: usize, part: usize) -> Result<usize, &'static str> {
    total.checked_add(part).ok_or(CONTEXT_LIMIT)
}

// Fixed ASCII object keys cost quote + key bytes + quote + colon on the wire.
fn key_bytes(key: &str) -> usize {
    key.len() + 3
}

fn simple_message_bytes(item: &JsonValue) -> Result<usize, &'static str> {
    let entries = item.as_object().ok_or(INVALID_ARGUMENT)?;
    if entries.len() != 2 {
        return Err(INVALID_ARGUMENT);
    }
    let mut role_val: Option<&str> = None;
    let mut content_val: Option<&str> = None;
    for (key, value) in entries {
        match key.as_str() {
            "role" if role_val.is_none() => {
                role_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            "content" if content_val.is_none() => {
                content_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            _ => return Err(INVALID_ARGUMENT),
        }
    }
    let role = role_val.ok_or(INVALID_ARGUMENT)?;
    if role != "system" && role != "user" {
        return Err(INVALID_ARGUMENT);
    }
    let content = content_val.ok_or(INVALID_ARGUMENT)?;
    if content.is_empty() {
        return Err(INVALID_ARGUMENT);
    }

    let mut bytes = 2 + 1 + key_bytes("role") + key_bytes("content");
    bytes = add_bytes(bytes, exact_str_len(role)?)?;
    bytes = add_bytes(bytes, exact_str_len(content)?)?;
    Ok(bytes)
}

fn tool_call_bytes(call: &JsonValue) -> Result<usize, &'static str> {
    let entries = call.as_object().ok_or(INVALID_ARGUMENT)?;
    if entries.len() != 3 {
        return Err(INVALID_ARGUMENT);
    }
    let mut id_val: Option<&str> = None;
    let mut type_val: Option<&str> = None;
    let mut function_val: Option<&Vec<(String, JsonValue)>> = None;
    for (key, value) in entries {
        match key.as_str() {
            "id" if id_val.is_none() => {
                id_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            "type" if type_val.is_none() => {
                type_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            "function" if function_val.is_none() => {
                function_val = Some(value.as_object().ok_or(INVALID_ARGUMENT)?);
            }
            _ => return Err(INVALID_ARGUMENT),
        }
    }
    let id = id_val.ok_or(INVALID_ARGUMENT)?;
    let call_type = type_val.ok_or(INVALID_ARGUMENT)?;
    if call_type != "function" {
        return Err(INVALID_ARGUMENT);
    }
    let function_entries = function_val.ok_or(INVALID_ARGUMENT)?;
    if function_entries.len() != 2 {
        return Err(INVALID_ARGUMENT);
    }

    let mut name_val: Option<&str> = None;
    let mut arguments_val: Option<&str> = None;
    for (key, value) in function_entries {
        match key.as_str() {
            "name" if name_val.is_none() => {
                name_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            "arguments" if arguments_val.is_none() => {
                arguments_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            _ => return Err(INVALID_ARGUMENT),
        }
    }
    let name = name_val.ok_or(INVALID_ARGUMENT)?;
    let arguments = arguments_val.ok_or(INVALID_ARGUMENT)?;

    // Three call keys plus two nested function keys, object braces and commas.
    let mut bytes = 2
        + 2
        + key_bytes("id")
        + key_bytes("type")
        + key_bytes("function")
        + 2
        + 1
        + key_bytes("name")
        + key_bytes("arguments");
    bytes = add_bytes(bytes, exact_str_len(id)?)?;
    bytes = add_bytes(bytes, exact_str_len(call_type)?)?;
    bytes = add_bytes(bytes, exact_str_len(name)?)?;
    bytes = add_bytes(bytes, exact_str_len(arguments)?)?;
    Ok(bytes)
}

fn tool_calls_bytes(calls: &[JsonValue]) -> Result<usize, &'static str> {
    if calls.is_empty() || calls.len() > 128 {
        return Err(INVALID_ARGUMENT);
    }
    let mut bytes = 2usize;
    for (index, call) in calls.iter().enumerate() {
        if index > 0 {
            bytes = add_bytes(bytes, 1)?;
        }
        bytes = add_bytes(bytes, tool_call_bytes(call)?)?;
    }
    Ok(bytes)
}

fn assistant_message_bytes(item: &JsonValue) -> Result<usize, &'static str> {
    let entries = item.as_object().ok_or(INVALID_ARGUMENT)?;
    if !(2..=4).contains(&entries.len()) {
        return Err(INVALID_ARGUMENT);
    }

    let mut role_seen = false;
    let mut content_val: Option<&JsonValue> = None;
    let mut reasoning_val: Option<&str> = None;
    let mut tool_calls_val: Option<&Vec<JsonValue>> = None;
    for (key, value) in entries {
        match key.as_str() {
            "role" if !role_seen => {
                if value.as_str() != Some("assistant") {
                    return Err(INVALID_ARGUMENT);
                }
                role_seen = true;
            }
            "content" if content_val.is_none() => {
                if !matches!(value, JsonValue::Null | JsonValue::String(_)) {
                    return Err(INVALID_ARGUMENT);
                }
                content_val = Some(value);
            }
            "reasoning_content" if reasoning_val.is_none() => {
                reasoning_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            "tool_calls" if tool_calls_val.is_none() => {
                tool_calls_val = Some(value.as_array().ok_or(INVALID_ARGUMENT)?);
            }
            _ => return Err(INVALID_ARGUMENT),
        }
    }
    if !role_seen || content_val.is_none() {
        return Err(INVALID_ARGUMENT);
    }
    let optional_fields = reasoning_val.is_some() as usize + tool_calls_val.is_some() as usize;
    if entries.len() != 2 + optional_fields {
        return Err(INVALID_ARGUMENT);
    }

    let mut bytes = 2 + (entries.len() - 1) + key_bytes("role") + key_bytes("content");
    if reasoning_val.is_some() {
        bytes = add_bytes(bytes, key_bytes("reasoning_content"))?;
    }
    if tool_calls_val.is_some() {
        bytes = add_bytes(bytes, key_bytes("tool_calls"))?;
    }
    bytes = add_bytes(bytes, exact_str_len("assistant")?)?;
    bytes = add_bytes(
        bytes,
        match content_val.ok_or(INVALID_ARGUMENT)? {
            JsonValue::Null => 4,
            JsonValue::String(text) => exact_str_len(text)?,
            _ => return Err(INVALID_ARGUMENT),
        },
    )?;
    if let Some(reasoning) = reasoning_val {
        bytes = add_bytes(bytes, exact_str_len(reasoning)?)?;
    }
    if let Some(calls) = tool_calls_val {
        bytes = add_bytes(bytes, tool_calls_bytes(calls)?)?;
    }
    Ok(bytes)
}

fn tool_message_bytes(item: &JsonValue) -> Result<usize, &'static str> {
    let entries = item.as_object().ok_or(INVALID_ARGUMENT)?;
    if entries.len() != 3 {
        return Err(INVALID_ARGUMENT);
    }
    let mut role_seen = false;
    let mut tool_call_id_val: Option<&str> = None;
    let mut content_val: Option<&str> = None;
    for (key, value) in entries {
        match key.as_str() {
            "role" if !role_seen => {
                if value.as_str() != Some("tool") {
                    return Err(INVALID_ARGUMENT);
                }
                role_seen = true;
            }
            "tool_call_id" if tool_call_id_val.is_none() => {
                tool_call_id_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            "content" if content_val.is_none() => {
                content_val = Some(value.as_str().ok_or(INVALID_ARGUMENT)?);
            }
            _ => return Err(INVALID_ARGUMENT),
        }
    }
    if !role_seen {
        return Err(INVALID_ARGUMENT);
    }
    let tool_call_id = tool_call_id_val.ok_or(INVALID_ARGUMENT)?;
    let content = content_val.ok_or(INVALID_ARGUMENT)?;

    let mut bytes = 2 + 2 + key_bytes("role") + key_bytes("tool_call_id") + key_bytes("content");
    bytes = add_bytes(bytes, exact_str_len("tool")?)?;
    bytes = add_bytes(bytes, exact_str_len(tool_call_id)?)?;
    bytes = add_bytes(bytes, exact_str_len(content)?)?;
    Ok(bytes)
}

pub fn validate_initial(messages: &JsonValue, max_bytes: usize) -> Result<(), &'static str> {
    validate_prefix(messages, max_bytes, 64)
}

pub(crate) fn validate_compiled(
    messages: &JsonValue,
    max_bytes: usize,
) -> Result<(), &'static str> {
    validate_prefix(messages, max_bytes, 66)
}

fn validate_prefix(
    messages: &JsonValue,
    max_bytes: usize,
    max_messages: usize,
) -> Result<(), &'static str> {
    if !(1..=MAX_HISTORY_BYTES).contains(&max_bytes) {
        return Err(INVALID_ARGUMENT);
    }

    let arr = match messages.as_array() {
        Some(a) => a,
        None => return Err(INVALID_ARGUMENT),
    };

    if arr.is_empty() || arr.len() > max_messages {
        return Err(INVALID_ARGUMENT);
    }

    // Canonical byte length of JSON array of messages:
    // '[' + msg_0 + ',' + msg_1 + ... + ']'
    // Starts with 2 for '[' and ']'
    let mut total_bytes: usize = 2;
    if total_bytes > max_bytes {
        return Err(CONTEXT_LIMIT);
    }
    let mut is_first = true;

    for item in arr {
        let entries = match item.as_object() {
            Some(e) => e,
            None => return Err(INVALID_ARGUMENT),
        };

        if entries.len() != 2 {
            return Err(INVALID_ARGUMENT);
        }

        let mut role_val: Option<&str> = None;
        let mut content_val: Option<&str> = None;

        for (k, v) in entries {
            match k.as_str() {
                "role" => {
                    if role_val.is_some() {
                        return Err(INVALID_ARGUMENT);
                    }
                    let r = match v.as_str() {
                        Some(s) => s,
                        None => return Err(INVALID_ARGUMENT),
                    };
                    if r != "system" && r != "user" {
                        return Err(INVALID_ARGUMENT);
                    }
                    role_val = Some(r);
                }
                "content" => {
                    if content_val.is_some() {
                        return Err(INVALID_ARGUMENT);
                    }
                    let c = match v.as_str() {
                        Some(s) => s,
                        None => return Err(INVALID_ARGUMENT),
                    };
                    if c.is_empty() {
                        return Err(INVALID_ARGUMENT);
                    }
                    content_val = Some(c);
                }
                _ => return Err(INVALID_ARGUMENT),
            }
        }

        let role_str = match role_val {
            Some(r) => r,
            None => return Err(INVALID_ARGUMENT),
        };

        let content_str = match content_val {
            Some(c) => c,
            None => return Err(INVALID_ARGUMENT),
        };

        if !is_first {
            // ',' between elements in JSON array
            total_bytes = total_bytes.checked_add(1).ok_or(CONTEXT_LIMIT)?;
            if total_bytes > max_bytes {
                return Err(CONTEXT_LIMIT);
            }
        } else {
            is_first = false;
        }

        // Object serialized format in canonical JSON:
        // Object braces: "{" and "}" -> 2 bytes
        // Between two entries: "," -> 1 byte
        // Each entry: '"' + key + '":' + escaped_value
        // key "role" is 6 bytes: '"' + "role" + '":' -> 1 + 4 + 2 = 7 bytes
        // key "content" is 9 bytes: '"' + "content" + '":' -> 1 + 7 + 2 = 10 bytes
        // Sum of fixed bytes for object = 2 ('{' '}') + 1 (',') + 7 + 10 = 20 bytes
        // Plus role escaped value len, plus content escaped value len.
        let rem_before_obj = max_bytes.checked_sub(total_bytes).ok_or(CONTEXT_LIMIT)?;
        let rem_role = rem_before_obj.checked_sub(20).ok_or(CONTEXT_LIMIT)?;
        let role_len = escaped_str_len(role_str, rem_role)?;

        let rem_content = rem_role.checked_sub(role_len).ok_or(CONTEXT_LIMIT)?;
        let content_len = escaped_str_len(content_str, rem_content)?;

        let msg_bytes = 20usize
            .checked_add(role_len)
            .ok_or(CONTEXT_LIMIT)?
            .checked_add(content_len)
            .ok_or(CONTEXT_LIMIT)?;

        total_bytes = total_bytes.checked_add(msg_bytes).ok_or(CONTEXT_LIMIT)?;

        if total_bytes > max_bytes {
            return Err(CONTEXT_LIMIT);
        }
    }

    Ok(())
}

pub fn validate_resume_layout(
    messages: &JsonValue,
    max_tool_calls: usize,
) -> Result<(), &'static str> {
    if max_tool_calls > 128 && max_tool_calls != usize::MAX {
        return Err(INVALID_ARGUMENT);
    }

    let arr = match messages.as_array() {
        Some(a) => a,
        None => return Err(INVALID_ARGUMENT),
    };

    if arr.is_empty() || arr.len() > 256 {
        return Err(INVALID_ARGUMENT);
    }

    let mut idx = 0;
    while idx < arr.len() {
        let entries = match arr[idx].as_object() {
            Some(e) => e,
            None => return Err(INVALID_ARGUMENT),
        };

        if arr[idx].get("role").and_then(JsonValue::as_str) == Some("assistant") {
            break;
        }
        if entries.len() == 2 {
            // Check prefix message
            let mut role_val: Option<&str> = None;
            let mut content_val: Option<&str> = None;

            for (k, v) in entries {
                match k.as_str() {
                    "role" => {
                        if role_val.is_some() {
                            return Err(INVALID_ARGUMENT);
                        }
                        let r = match v.as_str() {
                            Some(s) => s,
                            None => return Err(INVALID_ARGUMENT),
                        };
                        if r != "system" && r != "user" {
                            return Err(INVALID_ARGUMENT);
                        }
                        role_val = Some(r);
                    }
                    "content" => {
                        if content_val.is_some() {
                            return Err(INVALID_ARGUMENT);
                        }
                        let c = match v.as_str() {
                            Some(s) => s,
                            None => return Err(INVALID_ARGUMENT),
                        };
                        if c.is_empty() || c.len() > MAX_HISTORY_BYTES {
                            return Err(INVALID_ARGUMENT);
                        }
                        content_val = Some(c);
                    }
                    _ => return Err(INVALID_ARGUMENT),
                }
            }

            if role_val.is_none() || content_val.is_none() {
                return Err(INVALID_ARGUMENT);
            }

            idx += 1;
            if idx > 66 {
                return Err(INVALID_ARGUMENT);
            }
        } else {
            break;
        }
    }

    let prefix_len = idx;
    if !(1..=66).contains(&prefix_len) {
        return Err(INVALID_ARGUMENT);
    }

    // Now check tail pairs
    let mut total_calls: usize = 0;
    let mut seen_ids: Vec<&str> = Vec::new();

    while idx < arr.len() {
        // Assistant message
        let entries = match arr[idx].as_object() {
            Some(e) => e,
            None => return Err(INVALID_ARGUMENT),
        };
        if entries.len() == 2 && arr[idx].get("role").and_then(JsonValue::as_str) == Some("user") {
            if !entries.iter().all(|(k, _)| k == "role" || k == "content")
                || arr[idx]
                    .get("content")
                    .and_then(JsonValue::as_str)
                    .is_none_or(|s| s.is_empty() || s.len() > MAX_HISTORY_BYTES)
            {
                return Err(INVALID_ARGUMENT);
            }
            idx += 1;
            continue;
        }
        if !(2..=4).contains(&entries.len()) {
            return Err(INVALID_ARGUMENT);
        }
        let mut reasoning_seen = false;
        let mut role_seen = false;
        let mut content_seen = false;
        let mut tool_calls_val: Option<&Vec<JsonValue>> = None;

        for (k, v) in entries {
            match k.as_str() {
                "role" => {
                    if role_seen {
                        return Err(INVALID_ARGUMENT);
                    }
                    match v.as_str() {
                        Some("assistant") => role_seen = true,
                        _ => return Err(INVALID_ARGUMENT),
                    }
                }
                "content" => {
                    if content_seen {
                        return Err(INVALID_ARGUMENT);
                    }
                    match v {
                        JsonValue::Null => content_seen = true,
                        JsonValue::String(s) => {
                            if s.len() > MAX_HISTORY_BYTES {
                                return Err(INVALID_ARGUMENT);
                            }
                            content_seen = true;
                        }
                        _ => return Err(INVALID_ARGUMENT),
                    }
                }
                "reasoning_content" => {
                    if reasoning_seen || v.as_str().is_none_or(|s| s.len() > MAX_HISTORY_BYTES) {
                        return Err(INVALID_ARGUMENT);
                    }
                    reasoning_seen = true;
                }
                "tool_calls" => {
                    if tool_calls_val.is_some() {
                        return Err(INVALID_ARGUMENT);
                    }
                    let tc_arr = match v.as_array() {
                        Some(a) => a,
                        None => return Err(INVALID_ARGUMENT),
                    };
                    if tc_arr.is_empty() || tc_arr.len() > 128 {
                        return Err(INVALID_ARGUMENT);
                    }
                    tool_calls_val = Some(tc_arr);
                }
                _ => return Err(INVALID_ARGUMENT),
            }
        }

        if !role_seen || !content_seen {
            return Err(INVALID_ARGUMENT);
        }

        let tool_calls = match tool_calls_val {
            Some(tc) => tc,
            None => {
                idx += 1;
                continue;
            }
        };

        let group_calls_len = tool_calls.len();
        if max_tool_calls != usize::MAX
            && (total_calls + group_calls_len > 128
                || total_calls + group_calls_len > max_tool_calls)
        {
            return Err(INVALID_ARGUMENT);
        }

        let group_start_call_idx = total_calls;

        for call in tool_calls {
            let call_entries = match call.as_object() {
                Some(e) => e,
                None => return Err(INVALID_ARGUMENT),
            };
            if call_entries.len() != 3 {
                return Err(INVALID_ARGUMENT);
            }

            let mut id_val: Option<&str> = None;
            let mut type_seen = false;
            let mut function_val: Option<&Vec<(String, JsonValue)>> = None;

            for (k, v) in call_entries {
                match k.as_str() {
                    "id" => {
                        if id_val.is_some() {
                            return Err(INVALID_ARGUMENT);
                        }
                        let id_str = match v.as_str() {
                            Some(s) => s,
                            None => return Err(INVALID_ARGUMENT),
                        };
                        if id_str.len() > 256 {
                            return Err(INVALID_ARGUMENT);
                        }
                        if crate::tool_call_id::validate(id_str).is_err() {
                            return Err(INVALID_ARGUMENT);
                        }
                        id_val = Some(id_str);
                    }
                    "type" => {
                        if type_seen {
                            return Err(INVALID_ARGUMENT);
                        }
                        match v.as_str() {
                            Some("function") => type_seen = true,
                            _ => return Err(INVALID_ARGUMENT),
                        }
                    }
                    "function" => {
                        if function_val.is_some() {
                            return Err(INVALID_ARGUMENT);
                        }
                        let f_entries = match v.as_object() {
                            Some(e) => e,
                            None => return Err(INVALID_ARGUMENT),
                        };
                        if f_entries.len() != 2 {
                            return Err(INVALID_ARGUMENT);
                        }
                        function_val = Some(f_entries);
                    }
                    _ => return Err(INVALID_ARGUMENT),
                }
            }

            let id_str = match id_val {
                Some(id) => id,
                None => return Err(INVALID_ARGUMENT),
            };
            if !type_seen {
                return Err(INVALID_ARGUMENT);
            }
            let f_entries = match function_val {
                Some(f) => f,
                None => return Err(INVALID_ARGUMENT),
            };

            let mut name_seen = false;
            let mut args_seen = false;

            for (k, v) in f_entries {
                match k.as_str() {
                    "name" => {
                        if name_seen {
                            return Err(INVALID_ARGUMENT);
                        }
                        let n = match v.as_str() {
                            Some(s) => s,
                            None => return Err(INVALID_ARGUMENT),
                        };
                        match n {
                            "code_read" | "code_search" | "code_change" | "code_write"
                            | "code_run" | "code_verify" | "code_task" | "code_browser"
                            | "code_computer" | "code_tools" | "code_compute" => name_seen = true,
                            _ => return Err(INVALID_ARGUMENT),
                        }
                    }
                    "arguments" => {
                        if args_seen {
                            return Err(INVALID_ARGUMENT);
                        }
                        let a = match v.as_str() {
                            Some(s) => s,
                            None => return Err(INVALID_ARGUMENT),
                        };
                        if a.len() > MAX_HISTORY_BYTES {
                            return Err(INVALID_ARGUMENT);
                        }
                        args_seen = true;
                    }
                    _ => return Err(INVALID_ARGUMENT),
                }
            }

            if !name_seen || !args_seen {
                return Err(INVALID_ARGUMENT);
            }

            // Check global ID uniqueness
            for prev_id in &seen_ids {
                if *prev_id == id_str {
                    return Err(INVALID_ARGUMENT);
                }
            }

            seen_ids.push(id_str);
            total_calls += 1;
        }

        idx += 1;

        // Exactly group_calls_len tool messages must follow in order
        if idx + group_calls_len > arr.len() {
            return Err(INVALID_ARGUMENT);
        }

        for call_i in 0..group_calls_len {
            let expected_id = seen_ids[group_start_call_idx + call_i];
            let tool_entries = match arr[idx + call_i].as_object() {
                Some(e) => e,
                None => return Err(INVALID_ARGUMENT),
            };
            if tool_entries.len() != 3 {
                return Err(INVALID_ARGUMENT);
            }

            let mut role_seen = false;
            let mut tool_call_id_seen = false;
            let mut content_seen = false;

            for (k, v) in tool_entries {
                match k.as_str() {
                    "role" => {
                        if role_seen {
                            return Err(INVALID_ARGUMENT);
                        }
                        match v.as_str() {
                            Some("tool") => role_seen = true,
                            _ => return Err(INVALID_ARGUMENT),
                        }
                    }
                    "tool_call_id" => {
                        if tool_call_id_seen {
                            return Err(INVALID_ARGUMENT);
                        }
                        let tid = match v.as_str() {
                            Some(s) => s,
                            None => return Err(INVALID_ARGUMENT),
                        };
                        if tid != expected_id {
                            return Err(INVALID_ARGUMENT);
                        }
                        tool_call_id_seen = true;
                    }
                    "content" => {
                        if content_seen {
                            return Err(INVALID_ARGUMENT);
                        }
                        let c = match v.as_str() {
                            Some(s) => s,
                            None => return Err(INVALID_ARGUMENT),
                        };
                        if c.len() > MAX_HISTORY_BYTES {
                            return Err(INVALID_ARGUMENT);
                        }
                        content_seen = true;
                    }
                    _ => return Err(INVALID_ARGUMENT),
                }
            }

            if !role_seen || !tool_call_id_seen || !content_seen {
                return Err(INVALID_ARGUMENT);
            }
        }

        idx += group_calls_len;
    }

    Ok(())
}

#[derive(Clone, Copy)]
enum LexVal<'a> {
    Str(&'a str, usize),
    Num(u64),
}

fn parse_lex_key(bytes: &[u8], pos: &mut usize) -> Result<&'static str, &'static str> {
    if *pos >= bytes.len() || bytes[*pos] != b'"' {
        return Err(INVALID_ARGUMENT);
    }
    *pos += 1;
    let start = *pos;
    while *pos < bytes.len() && bytes[*pos] != b'"' {
        let b = bytes[*pos];
        if b <= 0x1f || b == b'\\' {
            return Err(INVALID_ARGUMENT);
        }
        *pos += 1;
    }
    if *pos >= bytes.len() {
        return Err(INVALID_ARGUMENT);
    }
    let key_bytes = &bytes[start..*pos];
    *pos += 1;
    match key_bytes {
        b"action" => Ok("action"),
        b"content" => Ok("content"),
        b"cursor" => Ok("cursor"),
        b"end" => Ok("end"),
        b"id" => Ok("id"),
        b"new" => Ok("new"),
        b"old" => Ok("old"),
        b"path" => Ok("path"),
        b"query" => Ok("query"),
        b"start" => Ok("start"),
        b"text" => Ok("text"),
        _ => Err(INVALID_ARGUMENT),
    }
}

fn parse_lex_string<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
) -> Result<(&'a str, usize), &'static str> {
    if *pos >= bytes.len() || bytes[*pos] != b'"' {
        return Err(INVALID_ARGUMENT);
    }
    *pos += 1;
    let start = *pos;
    let mut i = *pos;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            let s_bytes = &bytes[start..i];
            let s = std::str::from_utf8(s_bytes).map_err(|_| INVALID_ARGUMENT)?;
            *pos = i + 1;
            return Ok((s, i - start));
        } else if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return Err(INVALID_ARGUMENT);
            }
            match bytes[i] {
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {
                    i += 1;
                }
                b'u' => {
                    i += 1;
                    if i + 4 > bytes.len() {
                        return Err(INVALID_ARGUMENT);
                    }
                    let mut hex = 0u16;
                    for _ in 0..4 {
                        let c = bytes[i];
                        i += 1;
                        let digit = match c {
                            b'0'..=b'9' => (c - b'0') as u16,
                            b'a'..=b'f' => (c - b'a' + 10) as u16,
                            b'A'..=b'F' => (c - b'A' + 10) as u16,
                            _ => return Err(INVALID_ARGUMENT),
                        };
                        hex = (hex << 4) | digit;
                    }
                    if (0xd800..=0xdbff).contains(&hex) {
                        // High surrogate, must be followed immediately by \uDC00..\uDFFF
                        if i + 6 > bytes.len() || bytes[i] != b'\\' || bytes[i + 1] != b'u' {
                            return Err(INVALID_ARGUMENT);
                        }
                        i += 2;
                        let mut low = 0u16;
                        for _ in 0..4 {
                            let c = bytes[i];
                            i += 1;
                            let digit = match c {
                                b'0'..=b'9' => (c - b'0') as u16,
                                b'a'..=b'f' => (c - b'a' + 10) as u16,
                                b'A'..=b'F' => (c - b'A' + 10) as u16,
                                _ => return Err(INVALID_ARGUMENT),
                            };
                            low = (low << 4) | digit;
                        }
                        if !(0xdc00..=0xdfff).contains(&low) {
                            return Err(INVALID_ARGUMENT);
                        }
                    } else if (0xdc00..=0xdfff).contains(&hex) {
                        return Err(INVALID_ARGUMENT);
                    }
                }
                _ => return Err(INVALID_ARGUMENT),
            }
        } else if b <= 0x1f {
            return Err(INVALID_ARGUMENT);
        } else {
            i += 1;
        }
    }
    Err(INVALID_ARGUMENT)
}

fn parse_lex_positive_u64(bytes: &[u8], pos: &mut usize) -> Result<u64, &'static str> {
    if *pos >= bytes.len() {
        return Err(INVALID_ARGUMENT);
    }
    let first = bytes[*pos];
    if !first.is_ascii_digit() || first == b'0' {
        return Err(INVALID_ARGUMENT);
    }
    let mut val: u64 = 0;
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        let digit = (bytes[*pos] - b'0') as u64;
        val = val
            .checked_mul(10)
            .and_then(|v| v.checked_add(digit))
            .ok_or(INVALID_ARGUMENT)?;
        *pos += 1;
    }
    Ok(val)
}

pub fn validate_resume_arguments(
    name: &str,
    arguments: &str,
    max_bytes: usize,
) -> Result<(), &'static str> {
    if !(1..=MAX_HISTORY_BYTES).contains(&max_bytes) {
        return Err(INVALID_ARGUMENT);
    }
    if arguments.len() > max_bytes {
        return Err(CONTEXT_LIMIT);
    }

    #[cfg(feature = "study-atomic-edits")]
    if name == "code_change" {
        let parsed = crate::json::parse(arguments).map_err(|_| INVALID_ARGUMENT)?;
        if parsed
            .get("action")
            .and_then(crate::json::JsonValue::as_str)
            == Some("batch_replace")
        {
            if crate::json::stringify(&parsed) != arguments {
                return Err(INVALID_ARGUMENT);
            }
            crate::atomic_edits::parse(&parsed).map_err(|_| INVALID_ARGUMENT)?;
            return Ok(());
        }
        if parsed.get("sha256").is_some() {
            if crate::json::stringify(&parsed) != arguments {
                return Err(INVALID_ARGUMENT);
            }
            let (single, _) =
                crate::atomic_edits::single_with_hash(&parsed).map_err(|_| INVALID_ARGUMENT)?;
            return validate_resume_arguments(name, &crate::json::stringify(&single), max_bytes);
        }
    }

    if name == "code_compute" {
        let parsed = crate::json::parse(arguments).map_err(|_| INVALID_ARGUMENT)?;
        if crate::json::stringify(&parsed) != arguments {
            return Err(INVALID_ARGUMENT);
        }
        return crate::model_compute::arguments(&parsed)
            .map(|_| ())
            .map_err(|_| INVALID_ARGUMENT);
    }

    if name == "code_tools" {
        let parsed = crate::json::parse(arguments).map_err(|_| INVALID_ARGUMENT)?;
        if crate::json::stringify(&parsed) != arguments {
            return Err(INVALID_ARGUMENT);
        }
        return crate::model_economy::validate_load_arguments(&parsed)
            .map_err(|_| INVALID_ARGUMENT);
    }

    if let Some(kind) = match name {
        "code_browser" => Some(crate::ui_guard::UiKind::Browser),
        "code_computer" => Some(crate::ui_guard::UiKind::Computer),
        _ => None,
    } {
        let parsed = crate::json::parse(arguments).map_err(|_| INVALID_ARGUMENT)?;
        if crate::json::stringify(&parsed) != arguments {
            return Err(INVALID_ARGUMENT);
        }
        return crate::ui_guard::validate_tool_arguments(kind, &parsed)
            .map_err(|_| INVALID_ARGUMENT);
    }

    match name {
        "code_read" | "code_search" | "code_change" | "code_write" | "code_run" | "code_verify"
        | "code_task" => {}
        _ => return Err(INVALID_ARGUMENT),
    }

    let bytes = arguments.as_bytes();
    if bytes.is_empty() || bytes[0] != b'{' {
        return Err(INVALID_ARGUMENT);
    }

    let mut pos = 1;
    if pos < bytes.len() && bytes[pos] == b'}' {
        pos += 1;
        if pos != bytes.len() {
            return Err(INVALID_ARGUMENT);
        }
        return match name {
            "code_verify" => Ok(()),
            _ => Err(INVALID_ARGUMENT),
        };
    }

    let mut count = 0usize;
    let mut keys: [&'static str; 4] = ["", "", "", ""];
    let mut vals: [Option<LexVal>; 4] = [None, None, None, None];

    loop {
        if count >= 4 {
            return Err(INVALID_ARGUMENT);
        }
        let key = parse_lex_key(bytes, &mut pos)?;
        // Check strict ascending unique order
        if count > 0 && key <= keys[count - 1] {
            return Err(INVALID_ARGUMENT);
        }
        if pos >= bytes.len() || bytes[pos] != b':' {
            return Err(INVALID_ARGUMENT);
        }
        pos += 1;
        if pos >= bytes.len() {
            return Err(INVALID_ARGUMENT);
        }
        let val = if bytes[pos] == b'"' {
            let (s, raw_len) = parse_lex_string(bytes, &mut pos)?;
            LexVal::Str(s, raw_len)
        } else if bytes[pos].is_ascii_digit() {
            let num = parse_lex_positive_u64(bytes, &mut pos)?;
            LexVal::Num(num)
        } else {
            return Err(INVALID_ARGUMENT);
        };
        keys[count] = key;
        vals[count] = Some(val);
        count += 1;

        if pos >= bytes.len() {
            return Err(INVALID_ARGUMENT);
        }
        if bytes[pos] == b',' {
            pos += 1;
            continue;
        } else if bytes[pos] == b'}' {
            pos += 1;
            break;
        } else {
            return Err(INVALID_ARGUMENT);
        }
    }

    if pos != bytes.len() {
        return Err(INVALID_ARGUMENT);
    }

    let get_val = |k: &str| -> Option<LexVal> {
        for i in 0..count {
            if keys[i] == k {
                return vals[i];
            }
        }
        None
    };

    match name {
        "code_read" => {
            // path plus either a bounded continuation or optional line range.
            for &key in &keys[..count] {
                match key {
                    "cursor" | "end" | "path" | "start" => {}
                    _ => return Err(INVALID_ARGUMENT),
                }
            }
            let path_val = get_val("path").ok_or(INVALID_ARGUMENT)?;
            match path_val {
                LexVal::Str(_, _) => {}
                _ => return Err(INVALID_ARGUMENT),
            }
            if let Some(value) = get_val("cursor") {
                match value {
                    LexVal::Str(raw, _)
                        if crate::tool_text::ReadCursor::parse(raw).is_ok()
                            && get_val("start").is_none()
                            && get_val("end").is_none() => {}
                    _ => return Err(INVALID_ARGUMENT),
                }
            }
            let start_val = get_val("start");
            let end_val = get_val("end");
            let s_num = match start_val {
                Some(LexVal::Num(n)) => Some(n),
                Some(_) => return Err(INVALID_ARGUMENT),
                None => None,
            };
            let e_num = match end_val {
                Some(LexVal::Num(n)) => Some(n),
                Some(_) => return Err(INVALID_ARGUMENT),
                None => None,
            };
            if let (Some(s), Some(e)) = (s_num, e_num)
                && e < s
            {
                return Err(INVALID_ARGUMENT);
            }
            Ok(())
        }
        "code_search" => {
            // query required nonempty string, conservatively <=4000 raw encoded value bytes; path optional string; ONLY query/path.
            for &key in &keys[..count] {
                match key {
                    "path" | "query" => {}
                    _ => return Err(INVALID_ARGUMENT),
                }
            }
            let q_val = get_val("query").ok_or(INVALID_ARGUMENT)?;
            match q_val {
                LexVal::Str(s, raw_len) => {
                    if s.is_empty() || raw_len > 4000 {
                        return Err(INVALID_ARGUMENT);
                    }
                }
                _ => return Err(INVALID_ARGUMENT),
            }
            if let Some(p_val) = get_val("path") {
                match p_val {
                    LexVal::Str(_, _) => {}
                    _ => return Err(INVALID_ARGUMENT),
                }
            }
            Ok(())
        }
        "code_write" => {
            if count != 2 || keys[0] != "content" || keys[1] != "path" {
                return Err(INVALID_ARGUMENT);
            }
            match (get_val("content"), get_val("path")) {
                (Some(LexVal::Str(_, _)), Some(LexVal::Str(_, _))) => Ok(()),
                _ => Err(INVALID_ARGUMENT),
            }
        }
        "code_change" => {
            // action create|replace|delete; path and new REQUIRED strings; old optional create/delete, REQUIRED nonempty replace; delete new exactly empty. ONLY action/new/old/path.
            for &key in &keys[..count] {
                match key {
                    "action" | "new" | "old" | "path" => {}
                    _ => return Err(INVALID_ARGUMENT),
                }
            }
            let act_val = get_val("action").ok_or(INVALID_ARGUMENT)?;
            let action = match act_val {
                LexVal::Str(s, _) => s,
                _ => return Err(INVALID_ARGUMENT),
            };
            if matches!(action, "gltf_track" | "zip" | "sha256sums") {
                return match (count, get_val("path"), get_val("new")) {
                    (3, Some(LexVal::Str(_, _)), Some(LexVal::Str(_, _))) => Ok(()),
                    _ => Err(INVALID_ARGUMENT),
                };
            }
            if action != "create" && action != "replace" && action != "delete" {
                return Err(INVALID_ARGUMENT);
            }
            let new_val = get_val("new").ok_or(INVALID_ARGUMENT)?;
            let new_str = match new_val {
                LexVal::Str(s, _) => s,
                _ => return Err(INVALID_ARGUMENT),
            };
            let path_val = get_val("path").ok_or(INVALID_ARGUMENT)?;
            match path_val {
                LexVal::Str(_, _) => {}
                _ => return Err(INVALID_ARGUMENT),
            }
            let old_val = get_val("old");
            let old_str = match old_val {
                Some(LexVal::Str(s, _)) => Some(s),
                Some(_) => return Err(INVALID_ARGUMENT),
                None => None,
            };

            match action {
                "create" => Ok(()),
                "replace" => match old_str {
                    Some(s) if !s.is_empty() => Ok(()),
                    _ => Err(INVALID_ARGUMENT),
                },
                "delete" => {
                    if !new_str.is_empty() {
                        return Err(INVALID_ARGUMENT);
                    }
                    Ok(())
                }
                _ => Err(INVALID_ARGUMENT),
            }
        }
        "code_run" => {
            // id required string, ONLY id.
            if count != 1 || keys[0] != "id" {
                return Err(INVALID_ARGUMENT);
            }
            match vals[0] {
                Some(LexVal::Str(_, _)) => Ok(()),
                _ => Err(INVALID_ARGUMENT),
            }
        }
        "code_verify" => {
            // exact {} -> handled above, if count > 0 it's invalid.
            Err(INVALID_ARGUMENT)
        }
        "code_task" => {
            // action status|diff|finish|request_context|blocked; text optional status/diff/finish, required nonempty handoffs; ONLY action/text, no offset.
            for &key in &keys[..count] {
                match key {
                    "action" | "text" => {}
                    _ => return Err(INVALID_ARGUMENT),
                }
            }
            let act_val = get_val("action").ok_or(INVALID_ARGUMENT)?;
            let action = match act_val {
                LexVal::Str(s, _) => s,
                _ => return Err(INVALID_ARGUMENT),
            };
            let text_val = get_val("text");
            let text_str = match text_val {
                Some(LexVal::Str(s, _)) => Some(s),
                Some(_) => return Err(INVALID_ARGUMENT),
                None => None,
            };

            match action {
                "status" | "diff" | "finish" => Ok(()),
                "request_context" | "blocked" => match text_str {
                    Some(s) if !s.is_empty() => Ok(()),
                    _ => Err(INVALID_ARGUMENT),
                },
                _ => Err(INVALID_ARGUMENT),
            }
        }
        _ => Err(INVALID_ARGUMENT),
    }
}

mod rejected;

pub fn validate_resume(
    messages: &JsonValue,
    max_bytes: usize,
    max_tool_calls: usize,
) -> Result<(), &'static str> {
    if !(1..=MAX_HISTORY_BYTES).contains(&max_bytes) {
        return Err(INVALID_ARGUMENT);
    }
    if max_tool_calls > 128 && max_tool_calls != usize::MAX {
        return Err(INVALID_ARGUMENT);
    }

    let arr = match messages.as_array() {
        Some(a) => a,
        None => return Err(INVALID_ARGUMENT),
    };

    if arr.is_empty() || arr.len() > 256 {
        return Err(INVALID_ARGUMENT);
    }

    validate_resume_layout(messages, max_tool_calls)?;

    let mut total_bytes: usize = 2;
    if total_bytes > max_bytes {
        return Err(CONTEXT_LIMIT);
    }

    let mut is_first = true;
    for item in arr {
        if !is_first {
            total_bytes = total_bytes.checked_add(1).ok_or(CONTEXT_LIMIT)?;
            if total_bytes > max_bytes {
                return Err(CONTEXT_LIMIT);
            }
        } else {
            is_first = false;
        }

        let role = item
            .get("role")
            .and_then(JsonValue::as_str)
            .ok_or(INVALID_ARGUMENT)?;
        let msg_bytes = match role {
            "assistant" => assistant_message_bytes(item)?,
            "tool" => tool_message_bytes(item)?,
            "system" | "user" => simple_message_bytes(item)?,
            _ => return Err(INVALID_ARGUMENT),
        };

        total_bytes = total_bytes.checked_add(msg_bytes).ok_or(CONTEXT_LIMIT)?;
        if total_bytes > max_bytes {
            return Err(CONTEXT_LIMIT);
        }
    }

    // Byte validation completed and fits within max_bytes.
    // Now validate arguments for each assistant tool call.
    let mut i = 0usize;
    while i < arr.len() {
        let item = &arr[i];
        if item.get("role").and_then(|v| v.as_str()) == Some("assistant")
            && let Some(tool_calls) = item.get("tool_calls").and_then(|v| v.as_array())
        {
            let call_count = tool_calls.len();
            for (call_idx, tc) in tool_calls.iter().enumerate() {
                let tc_id = tc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or(INVALID_ARGUMENT)?;
                let func_obj = tc.get("function").ok_or(INVALID_ARGUMENT)?;
                let fn_name = func_obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or(INVALID_ARGUMENT)?;
                let fn_args = func_obj
                    .get("arguments")
                    .and_then(|v| v.as_str())
                    .ok_or(INVALID_ARGUMENT)?;

                let mut rejected_valid = false;
                let ui_kind = match fn_name {
                    "code_browser" => Some(crate::ui_guard::UiKind::Browser),
                    "code_computer" => Some(crate::ui_guard::UiKind::Computer),
                    _ => None,
                };

                if let Some(kind) = ui_kind {
                    let result_idx = i + 1 + call_idx;
                    if result_idx < arr.len() {
                        let res_msg = &arr[result_idx];
                        if res_msg.get("role").and_then(|v| v.as_str()) == Some("tool")
                            && res_msg.get("tool_call_id").and_then(|v| v.as_str()) == Some(tc_id)
                            && let Some(content_str) =
                                res_msg.get("content").and_then(|v| v.as_str())
                            && let Ok(res_val) = crate::json::parse(content_str)
                            && crate::json::stringify(&res_val) == content_str
                            && crate::ui_guard::validate_tool_result(tc_id, kind, &res_val).is_ok()
                            && res_val.get("ok") == Some(&JsonValue::Bool(false))
                            && res_val.get("code").and_then(|v| v.as_str())
                                == Some("INVALID_ARGUMENTS")
                            && let Ok(arg_val) = crate::json::parse(fn_args)
                            && crate::json::stringify(&arg_val) == fn_args
                            && let Some(obj) = arg_val.as_object()
                        {
                            let mut unique = true;
                            for j in 1..obj.len() {
                                if obj[j].0 <= obj[j - 1].0 {
                                    unique = false;
                                    break;
                                }
                            }
                            if unique {
                                rejected_valid = true;
                            }
                        }
                    }
                }

                // Keep a rejected call in history so its arguments can be corrected.
                rejected_valid = rejected_valid
                    || rejected::rejected_call_kept(
                        fn_name,
                        fn_args,
                        tc_id,
                        call_idx,
                        arr.get(i + 1 + call_idx),
                        max_bytes,
                    );
                if !rejected_valid {
                    validate_resume_arguments(fn_name, fn_args, max_bytes)?;
                }
            }
            i += 1 + call_count;
            continue;
        }
        i += 1;
    }

    Ok(())
}

#[cfg(test)]
mod review_history_tests {
    use super::*;
    #[test]
    fn retains_reasoning_and_parent_review_without_permitting_orphan_tools() {
        let parse = |s| crate::json::Parser::new(s).unwrap().parse().unwrap();
        let valid = parse(
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":"partial","reasoning_content":"plan"},{"role":"user","content":"Continue"}]"#,
        );
        assert!(validate_resume_layout(&valid, 96).is_ok());
        let orphan = parse(
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":"partial","reasoning_content":"plan"},{"role":"tool","tool_call_id":"x","content":"{}"}]"#,
        );
        assert!(validate_resume_layout(&orphan, 96).is_err());
    }

    #[test]
    fn validate_resume_accepts_every_layout_permitted_reasoning_shape_at_exact_bytes() {
        let parse = |s| crate::json::Parser::new(s).unwrap().parse().unwrap();
        let cases = [
            // Two fields: role plus content; null content is valid for a tool-less assistant.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":null},{"role":"user","content":"continue"}]"#,
            // Three fields without tool calls: reasoning_content is the optional third field.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":"partial","reasoning_content":"plan"},{"role":"user","content":"continue"}]"#,
            // Three fields with tool calls and no reasoning remain valid.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"code_read","arguments":"{\"path\":\"x\"}"}}]},{"role":"tool","tool_call_id":"call_1","content":"{}"}]"#,
            // Four fields are the live reasoning-model tool shape, followed by a reasoning-only turn.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"code_read","arguments":"{\"path\":\"x\"}"}}],"reasoning_content":"plan"},{"role":"tool","tool_call_id":"call_1","content":"{}"},{"role":"assistant","content":"done","reasoning_content":"final"},{"role":"user","content":"continue"}]"#,
        ];
        for raw in cases {
            let value = parse(raw);
            assert!(validate_resume_layout(&value, 96).is_ok(), "{raw}");
            let exact = crate::json::stringify(&value).len();
            assert!(validate_resume(&value, exact, 96).is_ok(), "{raw}");
            assert_eq!(
                validate_resume(&value, exact - 1, 96),
                Err(CONTEXT_LIMIT),
                "{raw}"
            );
        }
    }

    #[test]
    fn validate_resume_still_rejects_malformed_reasoning_and_tool_shapes() {
        let parse = |s| crate::json::Parser::new(s).unwrap().parse().unwrap();
        let cases = [
            // reasoning_content must be a string.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":"partial","reasoning_content":3},{"role":"user","content":"continue"}]"#,
            // role/content plus an unknown third key is not a permitted assistant shape.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":"partial","chain_of_thought":"plan"},{"role":"user","content":"continue"}]"#,
            // A reasoning-only assistant cannot authorize an orphan tool result.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":"partial","reasoning_content":"plan"},{"role":"tool","tool_call_id":"call_1","content":"{}"}]"#,
            // The four-field tool shape still requires every ordered tool result.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"code_read","arguments":"{\"path\":\"x\"}"}}],"reasoning_content":"plan"}]"#,
            // Content is required even when reasoning and calls are present.
            r#"[{"role":"user","content":"task"},{"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"code_read","arguments":"{\"path\":\"x\"}"}}],"reasoning_content":"plan"},{"role":"tool","tool_call_id":"call_1","content":"{}"},{"role":"user","content":"continue"}]"#,
            // Layout-valid reasoning does not make semantically malformed call arguments valid.
            r#"[{"role":"user","content":"task"},{"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function","function":{"name":"code_read","arguments":"{}"}}],"reasoning_content":"plan"},{"role":"tool","tool_call_id":"call_1","content":"{}"},{"role":"user","content":"continue"}]"#,
        ];
        for raw in cases {
            let value = parse(raw);
            assert_eq!(
                validate_resume(&value, 192000, 96),
                Err(INVALID_ARGUMENT),
                "{raw}"
            );
        }
    }
}
