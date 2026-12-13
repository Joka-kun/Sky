// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::budget::{CONTEXT_LIMIT, PROTOCOL_ERROR, admit_raw_len, validate_budget};

use crate::json::JsonValue;
fn pr_is_hex_lower(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}
fn pr_is_check_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-'
}
pub fn pr_object<'a>(
    value: &'a crate::json::JsonValue,
    fields: &[&str],
    max_bytes: usize,
) -> Result<&'a [(String, crate::json::JsonValue)], &'static str> {
    validate_budget(max_bytes)?;
    if fields.len() > 8 {
        return Err(PROTOCOL_ERROR);
    }
    for i in 0..fields.len() {
        for j in (i + 1)..fields.len() {
            if fields[i] == fields[j] {
                return Err(PROTOCOL_ERROR);
            }
        }
    }
    let entries = match value {
        JsonValue::Object(v) => v.as_slice(),
        _ => return Err(PROTOCOL_ERROR),
    };
    if entries.len() != fields.len() {
        return Err(PROTOCOL_ERROR);
    }
    for (k, _) in entries {
        admit_raw_len(k.len(), max_bytes)?;
    }
    for i in 0..entries.len() {
        let k1 = entries[i].0.as_str();
        let mut found = false;
        for &f in fields {
            if k1 == f {
                found = true;
                break;
            }
        }
        if !found {
            return Err(PROTOCOL_ERROR);
        }
        for other in &entries[i + 1..] {
            if k1 == other.0.as_str() {
                return Err(PROTOCOL_ERROR);
            }
        }
    }
    for (_, v) in entries {
        match v {
            JsonValue::String(s) => admit_raw_len(s.len(), max_bytes)?,
            JsonValue::Number(n) => admit_raw_len(n.len(), max_bytes)?,
            _ => {}
        }
    }
    Ok(entries)
}
pub fn pr_field<'a>(
    object: &'a [(String, crate::json::JsonValue)],
    name: &str,
) -> Result<&'a crate::json::JsonValue, &'static str> {
    if object.len() > 8 {
        return Err(PROTOCOL_ERROR);
    }
    for (k, v) in object {
        if k.as_str() == name {
            return Ok(v);
        }
    }
    Err(PROTOCOL_ERROR)
}
pub fn pr_string(
    value: &crate::json::JsonValue,
    max_raw: usize,
    max_bytes: usize,
) -> Result<&str, &'static str> {
    validate_budget(max_bytes)?;
    let s = match value {
        JsonValue::String(s) => s.as_str(),
        _ => return Err(PROTOCOL_ERROR),
    };
    admit_raw_len(s.len(), max_bytes)?;
    if s.len() > max_raw {
        return Err(PROTOCOL_ERROR);
    }
    Ok(s)
}
pub fn pr_hex(value: &crate::json::JsonValue, max_bytes: usize) -> Result<&str, &'static str> {
    let s = pr_string(value, 64, max_bytes)?;
    if s.len() != 64 {
        return Err(PROTOCOL_ERROR);
    }
    for b in s.as_bytes() {
        if !pr_is_hex_lower(*b) {
            return Err(PROTOCOL_ERROR);
        }
    }
    Ok(s)
}
pub fn pr_id(value: &crate::json::JsonValue, max_bytes: usize) -> Result<&str, &'static str> {
    let s = pr_string(value, 256, max_bytes)?;
    match crate::tool_call_id::validate(s) {
        Ok(()) => Ok(s),
        Err(e) => {
            if e == CONTEXT_LIMIT {
                Err(CONTEXT_LIMIT)
            } else {
                Err(PROTOCOL_ERROR)
            }
        }
    }
}
pub fn pr_bool(value: &crate::json::JsonValue) -> Result<bool, &'static str> {
    match value {
        JsonValue::Bool(b) => Ok(*b),
        _ => Err(PROTOCOL_ERROR),
    }
}
pub fn pr_public_checks(public_checks: &[String], max_bytes: usize) -> Result<(), &'static str> {
    validate_budget(max_bytes)?;
    if public_checks.len() > 64 {
        return Err(PROTOCOL_ERROR);
    }
    for check in public_checks {
        let len = check.len();
        admit_raw_len(len, max_bytes)?;
        if len == 0 || len > 128 {
            return Err(PROTOCOL_ERROR);
        }
    }
    for i in 0..public_checks.len() {
        let c1 = public_checks[i].as_str();
        for b in c1.as_bytes() {
            if !pr_is_check_char(*b) {
                return Err(PROTOCOL_ERROR);
            }
        }
        for other in &public_checks[i + 1..] {
            if c1 == other.as_str() {
                return Err(PROTOCOL_ERROR);
            }
        }
    }
    Ok(())
}
