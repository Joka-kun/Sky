// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use sky::json::parse as parse_json;
use sky::json::{JsonValue, stringify};

const OUTPUT_LIMIT: &str = "OUTPUT_LIMIT";

fn output_escaped_str_len(s: &str, remaining: usize) -> Result<usize, &'static str> {
    sky::json::escaped_len(s, remaining).ok_or(OUTPUT_LIMIT)
}

fn output_canonical_json_len(
    val: &JsonValue,
    depth: usize,
    budget: usize,
) -> Result<usize, &'static str> {
    let remaining = 64usize.checked_sub(depth).ok_or(OUTPUT_LIMIT)?;
    sky::json::encoded_len(val, budget, remaining).ok_or(OUTPUT_LIMIT)
}

fn output_u64_len(mut val: u64) -> usize {
    if val == 0 {
        return 1;
    }
    let mut len = 0;
    while val > 0 {
        len += 1;
        val /= 10;
    }
    len
}

fn prescan_outcome(
    outcome: &sky::model_loop::Outcome,
    tools_used: u64,
    terminal: bool,
    max_bytes: usize,
) -> Result<usize, &'static str> {
    // Top-level object canonical keys in order:
    // "error", "ok", "terminal", "tools_used", "turns"
    // Base envelope:
    // {"error":...,"ok":...,"terminal":...,"tools_used":...,"turns":[...]}
    // Top-level depth is 1. Turns array is depth 2. Each turn object is depth 3.
    // Inner arrays (tool_calls, tool_results) are depth 4.
    // Each tool_call object is depth 5.
    // Arguments/results/usage are depth >= 4/5/6.
    // Depth constraint: depth <= 64 counting actual output envelopes.

    // Lower bound structural check:
    let min_turn_count = outcome.turns.len();
    let min_turns_overhead = 2usize
        .checked_add(if min_turn_count == 0 {
            0
        } else {
            min_turn_count.saturating_mul(10).saturating_sub(1)
        })
        .ok_or(OUTPUT_LIMIT)?;
    let base_overhead = 50usize
        .checked_add(min_turns_overhead)
        .ok_or(OUTPUT_LIMIT)?;
    if base_overhead > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    let mut total: usize = 2; // '{' + '}'
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    // 1. "error":
    let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
    let key_len = output_escaped_str_len("error", rem)?;
    total = total.checked_add(key_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }
    let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
    let err_len = match &outcome.error {
        Some(s) => output_escaped_str_len(s, rem)?,
        None => {
            if rem < 4 {
                return Err(OUTPUT_LIMIT);
            }
            4
        }
    };
    total = total.checked_add(err_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    // 2. "ok":
    let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
    let key_len = output_escaped_str_len("ok", rem)?;
    total = total.checked_add(key_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }
    let ok_len = if outcome.error.is_none() { 4 } else { 5 };
    total = total.checked_add(ok_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    // 3. "terminal":
    let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
    let key_len = output_escaped_str_len("terminal", rem)?;
    total = total.checked_add(key_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }
    let term_len = if terminal { 4 } else { 5 };
    total = total.checked_add(term_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    // 4. "tools_used":
    let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
    let key_len = output_escaped_str_len("tools_used", rem)?;
    total = total.checked_add(key_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }
    let tools_len = output_u64_len(tools_used);
    total = total.checked_add(tools_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    // 5. "turns":
    let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
    let key_len = output_escaped_str_len("turns", rem)?;
    total = total.checked_add(key_len).ok_or(OUTPUT_LIMIT)?;
    total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    // turns array:
    total = total.checked_add(2).ok_or(OUTPUT_LIMIT)?; // '[' + ']'
    if total > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    for (turn_idx, turn) in outcome.turns.iter().enumerate() {
        if turn_idx > 0 {
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }
        }

        // Each turn object: depth 3
        // Keys: "content", "error", "finish_reason", "tool_calls", "tool_results", "usage"
        total = total.checked_add(2).ok_or(OUTPUT_LIMIT)?; // '{' + '}'
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }

        // Turn field 1: "content"
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let klen = output_escaped_str_len("content", rem)?;
        total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let vlen = match &turn.content {
            Some(s) => output_escaped_str_len(s, rem)?,
            None => {
                if rem < 4 {
                    return Err(OUTPUT_LIMIT);
                }
                4
            }
        };
        total = total.checked_add(vlen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }

        // Turn field 2: "error"
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let klen = output_escaped_str_len("error", rem)?;
        total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let vlen = match &turn.error {
            Some(s) => output_escaped_str_len(s, rem)?,
            None => {
                if rem < 4 {
                    return Err(OUTPUT_LIMIT);
                }
                4
            }
        };
        total = total.checked_add(vlen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }

        // Turn field 3: "finish_reason"
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let klen = output_escaped_str_len("finish_reason", rem)?;
        total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let vlen = match &turn.finish_reason {
            Some(s) => output_escaped_str_len(s, rem)?,
            None => {
                if rem < 4 {
                    return Err(OUTPUT_LIMIT);
                }
                4
            }
        };
        total = total.checked_add(vlen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }

        // Turn field 4: "tool_calls"
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let klen = output_escaped_str_len("tool_calls", rem)?;
        total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }
        // tool_calls array: depth 4
        let tc_min = 2usize
            .checked_add(if turn.tool_calls.is_empty() {
                0
            } else {
                turn.tool_calls.len().saturating_mul(10).saturating_sub(1)
            })
            .ok_or(OUTPUT_LIMIT)?;
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        if tc_min > rem {
            return Err(OUTPUT_LIMIT);
        }
        total = total.checked_add(2).ok_or(OUTPUT_LIMIT)?; // '[' + ']'
        for (call_idx, call) in turn.tool_calls.iter().enumerate() {
            if call_idx > 0 {
                total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
                if total > max_bytes {
                    return Err(OUTPUT_LIMIT);
                }
            }
            // ToolCall object: depth 5
            // Keys: "arguments", "id", "index", "name"
            total = total.checked_add(2).ok_or(OUTPUT_LIMIT)?; // '{' + '}'
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }

            // call field 1: "arguments"
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            let klen = output_escaped_str_len("arguments", rem)?;
            total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            let vlen = output_canonical_json_len(&call.arguments, 6, rem)?;
            total = total.checked_add(vlen).ok_or(OUTPUT_LIMIT)?;
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }

            // call field 2: "id"
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            let klen = output_escaped_str_len("id", rem)?;
            total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            let vlen = output_escaped_str_len(&call.id, rem)?;
            total = total.checked_add(vlen).ok_or(OUTPUT_LIMIT)?;
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }

            // call field 3: "index"
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            let klen = output_escaped_str_len("index", rem)?;
            total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }
            let vlen = output_u64_len(call.index);
            total = total.checked_add(vlen).ok_or(OUTPUT_LIMIT)?;
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }

            // call field 4: "name"
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            let klen = output_escaped_str_len("name", rem)?;
            total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            let vlen = output_escaped_str_len(&call.name, rem)?;
            total = total.checked_add(vlen).ok_or(OUTPUT_LIMIT)?;
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }
        }
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ',' after tool_calls
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }

        // Turn field 5: "tool_results"
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let klen = output_escaped_str_len("tool_results", rem)?;
        total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }
        // tool_results array: depth 4
        let tr_min = 2usize
            .checked_add(if turn.tool_results.is_empty() {
                0
            } else {
                turn.tool_results.len().saturating_sub(1)
            })
            .ok_or(OUTPUT_LIMIT)?;
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        if tr_min > rem {
            return Err(OUTPUT_LIMIT);
        }
        total = total.checked_add(2).ok_or(OUTPUT_LIMIT)?; // '[' + ']'
        for (res_idx, res) in turn.tool_results.iter().enumerate() {
            if res_idx > 0 {
                total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ','
                if total > max_bytes {
                    return Err(OUTPUT_LIMIT);
                }
            }
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            let rlen = output_canonical_json_len(res, 5, rem)?;
            total = total.checked_add(rlen).ok_or(OUTPUT_LIMIT)?;
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }
        }
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ',' after tool_results
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }

        // Turn field 6: "usage"
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let klen = output_escaped_str_len("usage", rem)?;
        total = total.checked_add(klen).ok_or(OUTPUT_LIMIT)?;
        total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?; // ':'
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }
        let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
        let ulen = match &turn.usage {
            Some(u) => output_canonical_json_len(u, 4, rem)?,
            None => {
                if rem < 4 {
                    return Err(OUTPUT_LIMIT);
                }
                4
            }
        };
        total = total.checked_add(ulen).ok_or(OUTPUT_LIMIT)?;
        if total > max_bytes {
            return Err(OUTPUT_LIMIT);
        }
        if let Some(record) = &turn.rejected_tool_turn {
            total = total.checked_add(1).ok_or(OUTPUT_LIMIT)?;
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            total = total
                .checked_add(output_escaped_str_len("rejected_tool_turn", rem)? + 1)
                .ok_or(OUTPUT_LIMIT)?;
            let rem = max_bytes.checked_sub(total).ok_or(OUTPUT_LIMIT)?;
            total = total
                .checked_add(output_canonical_json_len(record.raw_assistant(), 4, rem)?)
                .ok_or(OUTPUT_LIMIT)?;
            if total > max_bytes {
                return Err(OUTPUT_LIMIT);
            }
        }
    }

    Ok(total)
}

pub(super) fn model_cli_encode(
    mut outcome: sky::model_loop::Outcome,
    tools_used: u64,
    terminal: bool,
    max_bytes: usize,
) -> Result<String, &'static str> {
    outcome.messages = JsonValue::Null;

    let total_len = prescan_outcome(&outcome, tools_used, terminal, max_bytes)?;
    if total_len > max_bytes {
        return Err(OUTPUT_LIMIT);
    }

    let ok = outcome.error.is_none();
    let error_val = outcome
        .error
        .map(JsonValue::String)
        .unwrap_or(JsonValue::Null);

    let turns_vec = outcome
        .turns
        .into_iter()
        .map(|turn| {
            let content_val = turn
                .content
                .map(JsonValue::String)
                .unwrap_or(JsonValue::Null);
            let finish_reason_val = turn
                .finish_reason
                .map(JsonValue::String)
                .unwrap_or(JsonValue::Null);
            let usage_val = turn.usage.unwrap_or(JsonValue::Null);
            let tool_calls_val = JsonValue::Array(
                turn.tool_calls
                    .into_iter()
                    .map(|call| {
                        JsonValue::Object(vec![
                            (
                                "index".to_string(),
                                JsonValue::Number(call.index.to_string()),
                            ),
                            ("id".to_string(), JsonValue::String(call.id)),
                            ("name".to_string(), JsonValue::String(call.name)),
                            ("arguments".to_string(), call.arguments),
                        ])
                    })
                    .collect(),
            );
            let tool_results_val = JsonValue::Array(turn.tool_results);
            let err_val = turn.error.map(JsonValue::String).unwrap_or(JsonValue::Null);

            let mut fields = vec![
                ("content".to_string(), content_val),
                ("finish_reason".to_string(), finish_reason_val),
                ("usage".to_string(), usage_val),
                ("tool_calls".to_string(), tool_calls_val),
                ("tool_results".to_string(), tool_results_val),
                ("error".to_string(), err_val),
            ];
            if let Some(record) = turn.rejected_tool_turn {
                fields.push(("rejected_tool_turn".into(), record.raw_assistant().clone()));
            }
            JsonValue::Object(fields)
        })
        .collect();

    let root = JsonValue::Object(vec![
        ("ok".to_string(), JsonValue::Bool(ok)),
        ("error".to_string(), error_val),
        ("turns".to_string(), JsonValue::Array(turns_vec)),
        (
            "tools_used".to_string(),
            JsonValue::Number(tools_used.to_string()),
        ),
        ("terminal".to_string(), JsonValue::Bool(terminal)),
    ]);

    let serialized = stringify(&root);
    if serialized.len() > max_bytes {
        return Err(OUTPUT_LIMIT);
    }
    Ok(serialized)
}
pub(super) fn model_cli_encode_delivery(
    outcome: sky::model_loop::Outcome,
    tools_used: u64,
    terminal: bool,
    delivery: Option<JsonValue>,
    delivery_error: Option<String>,
    max_bytes: usize,
) -> Result<String, &'static str> {
    const OUTPUT_LIMIT: &str = "OUTPUT_LIMIT";

    let model_ok = outcome.error.is_none();
    let receipt_applied = delivery
        .as_ref()
        .and_then(|d| match d {
            JsonValue::Object(fields) => {
                let mut status_applied = false;
                let mut err_null = false;
                for (k, v) in fields {
                    if k == "status" && v == &JsonValue::String("applied".to_string()) {
                        status_applied = true;
                    }
                    if k == "error" && v == &JsonValue::Null {
                        err_null = true;
                    }
                }
                Some(status_applied && err_null)
            }
            _ => None,
        })
        .unwrap_or(false);

    let overall_ok = model_ok && delivery_error.is_none() && receipt_applied;

    // The base encoder already budgets the original boolean, now called
    // "model_ok". The extra boolean is the final delivery status.
    let ok_len = if overall_ok {
        "true".len()
    } else {
        "false".len()
    };
    let delivery_len = match &delivery {
        Some(val) => output_canonical_json_len(val, 0, max_bytes)?,
        None => "null".len(),
    };
    let error_len = match &delivery_error {
        Some(err) => output_escaped_str_len(err, max_bytes)?,
        None => "null".len(),
    };
    let keys_len =
        r#","model_ok":"#.len() + r#","delivery":"#.len() + r#","delivery_error":"#.len();
    let extras_len = keys_len
        .checked_add(ok_len)
        .and_then(|n| n.checked_add(delivery_len))
        .and_then(|n| n.checked_add(error_len))
        .ok_or(OUTPUT_LIMIT)?;
    let model_budget = max_bytes.checked_sub(extras_len).ok_or(OUTPUT_LIMIT)?;

    let model_json = model_cli_encode(outcome, tools_used, terminal, model_budget)?;

    let parsed = match parse_json(&model_json) {
        Ok(JsonValue::Object(fields)) => fields,
        _ => return Err(OUTPUT_LIMIT),
    };

    let delivery_val = delivery.unwrap_or(JsonValue::Null);
    let delivery_err_val = delivery_error
        .map(JsonValue::String)
        .unwrap_or(JsonValue::Null);

    let mut new_fields = Vec::with_capacity(parsed.len() + 3);
    for (k, v) in parsed {
        if k == "ok" {
            new_fields.push(("ok".to_string(), JsonValue::Bool(overall_ok)));
            new_fields.push(("model_ok".to_string(), JsonValue::Bool(model_ok)));
            new_fields.push(("delivery".to_string(), delivery_val.clone()));
            new_fields.push(("delivery_error".to_string(), delivery_err_val.clone()));
        } else {
            new_fields.push((k, v));
        }
    }

    let combined = JsonValue::Object(new_fields);
    let serialized = stringify(&combined);
    if serialized.len() > max_bytes {
        return Err(OUTPUT_LIMIT);
    }
    Ok(serialized)
}

#[cfg(test)]
mod delivery_size_tests {
    use super::*;
    #[test]
    fn delivery_exact_limit_includes_short_values_and_escaped_errors() {
        let applied = JsonValue::Object(vec![
            ("status".into(), JsonValue::String("applied".into())),
            ("error".into(), JsonValue::Null),
        ]);
        for delivery in [
            Some(applied),
            None,
            Some(JsonValue::Number("0".into())),
            Some(JsonValue::String(String::new())),
        ] {
            for error in [None, Some("model failed")] {
                for delivery_error in [None, Some(""), Some("a\"\nß")] {
                    let encode = |limit| {
                        model_cli_encode_delivery(
                            sky::model_loop::Outcome {
                                error: error.map(String::from),
                                turns: Vec::new(),
                                messages: JsonValue::Null,
                            },
                            0,
                            true,
                            delivery.clone(),
                            delivery_error.map(String::from),
                            limit,
                        )
                    };
                    let full = encode(4096).unwrap();
                    let n = full.len();
                    assert_eq!(
                        encode(n),
                        Ok(full),
                        "{delivery:?} {error:?} {delivery_error:?}"
                    );
                    assert_eq!(encode(n - 1), Err("OUTPUT_LIMIT"));
                }
            }
        }
    }
}
