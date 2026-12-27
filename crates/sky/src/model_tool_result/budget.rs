// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub const PROTOCOL_ERROR: &str = "PROTOCOL_ERROR";
pub const CONTEXT_LIMIT: &str = "CONTEXT_LIMIT";
pub(super) const HARD_MAX_BYTES: usize = crate::sealed::MAX_CONTEXT_BUDGET as usize;
const MAX_DEPTH: usize = 64;
#[inline]
pub(super) fn validate_budget(max_bytes: usize) -> Result<(), &'static str> {
    if (1..=HARD_MAX_BYTES).contains(&max_bytes) {
        Ok(())
    } else {
        Err(PROTOCOL_ERROR)
    }
}
#[inline]
pub(super) fn admit_raw_len(len: usize, remaining: usize) -> Result<(), &'static str> {
    if len > remaining || len > HARD_MAX_BYTES {
        Err(CONTEXT_LIMIT)
    } else {
        Ok(())
    }
}
pub fn json_number(text: &str, max_bytes: usize) -> Result<(), &'static str> {
    validate_budget(max_bytes)?;
    admit_raw_len(text.len(), max_bytes)?;
    validate_number_grammar(text.as_bytes())
}
fn validate_number_grammar(bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.is_empty() {
        return Err(PROTOCOL_ERROR);
    }
    let mut i = 0;
    if bytes[0] == b'-' {
        i += 1;
        if i >= bytes.len() {
            return Err(PROTOCOL_ERROR);
        }
    }
    if bytes[i] == b'0' {
        i += 1;
    } else if bytes[i].is_ascii_digit() {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    } else {
        return Err(PROTOCOL_ERROR);
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        if i >= bytes.len() || !bytes[i].is_ascii_digit() {
            return Err(PROTOCOL_ERROR);
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        if i >= bytes.len() || !bytes[i].is_ascii_digit() {
            return Err(PROTOCOL_ERROR);
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i == bytes.len() {
        Ok(())
    } else {
        Err(PROTOCOL_ERROR)
    }
}
pub fn i32_exit(
    value: &crate::json::JsonValue,
    max_bytes: usize,
) -> Result<Option<i32>, &'static str> {
    validate_budget(max_bytes)?;
    match value {
        crate::json::JsonValue::Null => Ok(None),
        crate::json::JsonValue::Number(s) => {
            admit_raw_len(s.len(), max_bytes)?;
            let bytes = s.as_bytes();
            if bytes.is_empty() {
                return Err(PROTOCOL_ERROR);
            }
            let (is_neg, digits) = if bytes[0] == b'-' {
                (true, &bytes[1..])
            } else {
                (false, bytes)
            };
            if digits.is_empty() {
                return Err(PROTOCOL_ERROR);
            }
            if digits[0] == b'0' {
                if digits.len() != 1 {
                    return Err(PROTOCOL_ERROR);
                }
                return Ok(Some(0));
            }
            if !digits[0].is_ascii_digit() {
                return Err(PROTOCOL_ERROR);
            }
            let mut acc: i32 = 0;
            for &b in digits {
                if !b.is_ascii_digit() {
                    return Err(PROTOCOL_ERROR);
                }
                let d = (b - b'0') as i32;
                if is_neg {
                    acc = acc
                        .checked_mul(10)
                        .and_then(|v| v.checked_sub(d))
                        .ok_or(PROTOCOL_ERROR)?;
                } else {
                    acc = acc
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(d))
                        .ok_or(PROTOCOL_ERROR)?;
                }
            }
            Ok(Some(acc))
        }
        _ => Err(PROTOCOL_ERROR),
    }
}
pub fn counter(
    value: &crate::json::JsonValue,
    max: u64,
    max_bytes: usize,
) -> Result<u64, &'static str> {
    validate_budget(max_bytes)?;
    match value {
        crate::json::JsonValue::Number(s) => {
            admit_raw_len(s.len(), max_bytes)?;
            let bytes = s.as_bytes();
            if bytes.is_empty() {
                return Err(PROTOCOL_ERROR);
            }
            if bytes[0] == b'0' {
                if bytes.len() != 1 {
                    return Err(PROTOCOL_ERROR);
                }
                return Ok(0);
            }
            if !bytes[0].is_ascii_digit() {
                return Err(PROTOCOL_ERROR);
            }
            let mut acc: u64 = 0;
            for &b in bytes {
                if !b.is_ascii_digit() {
                    return Err(PROTOCOL_ERROR);
                }
                let d = (b - b'0') as u64;
                acc = acc
                    .checked_mul(10)
                    .and_then(|v| v.checked_add(d))
                    .ok_or(PROTOCOL_ERROR)?;
            }
            if acc <= max {
                Ok(acc)
            } else {
                Err(PROTOCOL_ERROR)
            }
        }
        _ => Err(PROTOCOL_ERROR),
    }
}
pub fn wall_seconds(value: &crate::json::JsonValue, max_bytes: usize) -> Result<(), &'static str> {
    validate_budget(max_bytes)?;
    match value {
        crate::json::JsonValue::Number(s) => {
            admit_raw_len(s.len(), max_bytes)?;
            validate_number_grammar(s.as_bytes())?;
            let v: f64 = s.parse().map_err(|_| PROTOCOL_ERROR)?;
            // Very small negative durations round to -0.0 in f64. Distinguish
            // them from an exact signed zero before accepting the value.
            let negative_underflow = v == 0.0
                && s.starts_with('-')
                && s.bytes()
                    .take_while(|b| !matches!(b, b'e' | b'E'))
                    .any(|b| matches!(b, b'1'..=b'9'));
            if v.is_finite() && v >= 0.0 && !negative_underflow {
                Ok(())
            } else {
                Err(PROTOCOL_ERROR)
            }
        }
        _ => Err(PROTOCOL_ERROR),
    }
}
pub fn escaped_len(text: &str, max_bytes: usize) -> Result<usize, &'static str> {
    validate_budget(max_bytes)?;
    admit_raw_len(text.len(), max_bytes)?;
    compute_escaped_len(text, max_bytes)
}
fn compute_escaped_len(s: &str, remaining: usize) -> Result<usize, &'static str> {
    crate::json::escaped_len(s, remaining).ok_or(CONTEXT_LIMIT)
}

pub fn canonical_len(
    value: &crate::json::JsonValue,
    max_bytes: usize,
) -> Result<usize, &'static str> {
    validate_budget(max_bytes)?;
    compute_canonical_len(value, 0, max_bytes)
}
fn compute_canonical_len(
    value: &crate::json::JsonValue,
    depth: usize,
    budget: usize,
) -> Result<usize, &'static str> {
    if depth > MAX_DEPTH {
        return Err(CONTEXT_LIMIT);
    }
    match value {
        crate::json::JsonValue::Null => {
            if budget < 4 {
                Err(CONTEXT_LIMIT)
            } else {
                Ok(4)
            }
        }
        crate::json::JsonValue::Bool(b) => {
            let cost = if *b { 4 } else { 5 };
            if budget < cost {
                Err(CONTEXT_LIMIT)
            } else {
                Ok(cost)
            }
        }
        crate::json::JsonValue::Number(s) => {
            admit_raw_len(s.len(), budget)?;
            validate_number_grammar(s.as_bytes())?;
            let cost = s.len();
            if budget < cost {
                Err(CONTEXT_LIMIT)
            } else {
                Ok(cost)
            }
        }
        crate::json::JsonValue::String(s) => {
            admit_raw_len(s.len(), budget)?;
            compute_escaped_len(s, budget)
        }
        crate::json::JsonValue::Array(items) => {
            let n = items.len();
            let min_cost = if n == 0 {
                2
            } else {
                2usize
                    .checked_add(2usize.checked_mul(n).ok_or(CONTEXT_LIMIT)?)
                    .and_then(|v| v.checked_sub(1))
                    .ok_or(CONTEXT_LIMIT)?
            };
            if min_cost > budget {
                return Err(CONTEXT_LIMIT);
            }
            if n == 0 {
                return Ok(2);
            }
            let mut total: usize = 1;
            let mut rem = budget.checked_sub(1).ok_or(CONTEXT_LIMIT)?;
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    total = total.checked_add(1).ok_or(CONTEXT_LIMIT)?;
                    rem = rem.checked_sub(1).ok_or(CONTEXT_LIMIT)?;
                }
                let cost = compute_canonical_len(item, depth + 1, rem)?;
                total = total.checked_add(cost).ok_or(CONTEXT_LIMIT)?;
                rem = rem.checked_sub(cost).ok_or(CONTEXT_LIMIT)?;
            }
            total = total.checked_add(1).ok_or(CONTEXT_LIMIT)?;
            if total > budget {
                Err(CONTEXT_LIMIT)
            } else {
                Ok(total)
            }
        }
        crate::json::JsonValue::Object(entries) => {
            let n = entries.len();
            let min_cost = if n == 0 {
                2
            } else {
                2usize
                    .checked_add(5usize.checked_mul(n).ok_or(CONTEXT_LIMIT)?)
                    .and_then(|v| v.checked_sub(1))
                    .ok_or(CONTEXT_LIMIT)?
            };
            if min_cost > budget {
                return Err(CONTEXT_LIMIT);
            }
            if n == 0 {
                return Ok(2);
            }
            let mut total: usize = 1;
            let mut rem = budget.checked_sub(1).ok_or(CONTEXT_LIMIT)?;
            for (idx, (key, val)) in entries.iter().enumerate() {
                if idx > 0 {
                    total = total.checked_add(1).ok_or(CONTEXT_LIMIT)?;
                    rem = rem.checked_sub(1).ok_or(CONTEXT_LIMIT)?;
                }
                admit_raw_len(key.len(), rem)?;
                let k_cost = compute_escaped_len(key, rem)?;
                total = total.checked_add(k_cost).ok_or(CONTEXT_LIMIT)?;
                rem = rem.checked_sub(k_cost).ok_or(CONTEXT_LIMIT)?;
                total = total.checked_add(1).ok_or(CONTEXT_LIMIT)?;
                rem = rem.checked_sub(1).ok_or(CONTEXT_LIMIT)?;
                let v_cost = compute_canonical_len(val, depth + 1, rem)?;
                total = total.checked_add(v_cost).ok_or(CONTEXT_LIMIT)?;
                rem = rem.checked_sub(v_cost).ok_or(CONTEXT_LIMIT)?;
            }
            total = total.checked_add(1).ok_or(CONTEXT_LIMIT)?;
            if total > budget {
                Err(CONTEXT_LIMIT)
            } else {
                Ok(total)
            }
        }
    }
}

#[cfg(test)]
mod duration_input_tests {
    use super::*;
    #[test]
    fn negative_underflow_is_not_an_exact_zero_duration() {
        let validate =
            |s: &str| wall_seconds(&crate::json::JsonValue::Number(s.into()), HARD_MAX_BYTES);
        for text in ["0", "-0", "-0.00E-400", "1e-400", "0.001", "1e3"] {
            assert_eq!(validate(text), Ok(()), "{text}");
        }
        for text in ["-0.01", "-1e-400", "-0.00001E-999", "1e400"] {
            assert_eq!(validate(text), Err(PROTOCOL_ERROR), "{text}");
        }
    }
}
