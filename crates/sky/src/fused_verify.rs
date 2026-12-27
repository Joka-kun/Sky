// Sky by NEXCORE - Created by Teo
// SPDX-License-Identifier: MPL-2.0
// Experimental wire macro: one explicit final mutation becomes the existing
// mutation and verification operations. This is runtime expansion, not an extra
// raw model proposal. All canonical calls still consume the ordinary tool budget.

use crate::{
    json::JsonValue as J,
    stream_turn::{ToolCall, Turn},
};

fn field<'a>(value: &'a mut J, key: &str) -> Option<&'a mut J> {
    let J::Object(fields) = value else {
        return None;
    };
    fields
        .iter_mut()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

pub(crate) fn advertise(function: &mut J) {
    if !matches!(
        function.get("name").and_then(J::as_str),
        Some("edit" | "write")
    ) {
        return;
    }
    let Some(J::Object(properties)) =
        field(function, "parameters").and_then(|parameters| field(parameters, "properties"))
    else {
        return;
    };
    // Never replace an existing parameter with different semantics.
    if properties.iter().any(|(name, _)| name == "complete") {
        return;
    }
    properties.push(("complete".into(), J::Object(vec![
        ("type".into(), J::String("boolean".into())),
        ("description".into(), J::String("Set true only on the LAST call when this mutation fulfills all task requirements. The mutation and verification cost two tool calls. Runs all selected checks and completes only if every call and check succeeds. Omit or false for intermediate work.".into())),
    ])));
}

fn advertises(schema: &[J], name: &str, complete: bool) -> bool {
    schema
        .iter()
        .filter_map(|entry| entry.get("function"))
        .any(|function| {
            function.get("name").and_then(J::as_str) == Some(name)
                && (!complete
                    || function
                        .get("parameters")
                        .and_then(|p| p.get("properties"))
                        .and_then(|p| p.get("complete"))
                        .and_then(|p| p.get("type"))
                        .and_then(J::as_str)
                        == Some("boolean"))
        })
}

// Called only on a private clone by model_names::restore. Failed expansion cannot
// alter the caller's original turn or dispatch even an earlier valid mutation.
pub(crate) fn expand(turn: &mut Turn, schema: &[J]) -> Result<(), &'static str> {
    // Validate BEFORE removing flags or adding calls, so expansion cannot hide a
    // duplicate key, broken index/ID, oversized original payload or invalid turn.
    crate::turn_gate::validate(turn)?;
    let count = turn.tool_calls.len();
    // A redundant completion request on an earlier mutation is harmless when
    // the final mutation explicitly requests completion too. Coalesce those
    // requests into the one existing verification AFTER the entire batch.
    // Never infer completion from an earlier flag when the final call lacks it.
    let final_mutation_requests = cfg!(feature = "study-batch-complete")
        && turn.tool_calls.last().is_some_and(|call| {
            matches!(call.name.as_str(), "code_change" | "code_write")
                && call.arguments.get("complete") == Some(&J::Bool(true))
        });
    let mut requested = false;
    for (index, call) in turn.tool_calls.iter_mut().enumerate() {
        let wire_name = match call.name.as_str() {
            "code_change" => "edit",
            "code_write" => "write",
            _ => continue,
        };
        let J::Object(arguments) = &mut call.arguments else {
            return Err("INVALID_TURN");
        };
        let Some(position) = arguments.iter().position(|(key, _)| key == "complete") else {
            continue;
        };
        if !advertises(schema, wire_name, true) {
            return Err("INVALID_TURN");
        }
        let J::Bool(complete) = arguments[position].1 else {
            return Err("INVALID_TURN");
        };
        if complete
            && ((index + 1 != count && !final_mutation_requests)
                || !advertises(schema, "code_verify", false))
        {
            return Err("INVALID_TURN");
        }
        arguments.remove(position);
        requested |= complete;
    }
    if requested {
        let last = turn.tool_calls.last().ok_or("INVALID_TURN")?;
        let seed = crate::json::stringify(&J::Array(vec![
            J::String(last.id.clone()),
            J::String(last.name.clone()),
            last.arguments.clone(),
        ]));
        let digest = crate::sha256::hex(seed.as_bytes());
        // At most count IDs are occupied; count+1 distinct candidates suffice.
        let id = (0..=count)
            .map(|n| format!("sky_verify_{}_{n}", &digest[..40]))
            .find(|id| turn.tool_calls.iter().all(|call| call.id != *id))
            .ok_or("INVALID_TURN")?;
        turn.tool_calls.push(ToolCall {
            index: count as u64,
            id,
            name: "code_verify".into(),
            arguments: J::Object(vec![("complete".into(), J::Bool(true))]),
        });
    }
    // Counts the added call toward MAX_CALLS and checks the full expanded JSON.
    // one_turn's remaining-tool budget is checked again before any dispatch.
    crate::turn_gate::validate(turn)
}

// Recognition only: the repaired clone is NEVER dispatched. The original
// batch remains rejected and must be reissued explicitly by the model.
#[cfg(all(feature = "study-json-recovery", feature = "study-batch-complete"))]
pub(crate) fn misplaced_completion(turn: &Turn, tools: &J) -> bool {
    if turn.finish_reason != "tool_calls" || turn.tool_calls.len() < 2 {
        return false;
    }
    let mut original = turn.clone();
    for call in &mut original.tool_calls {
        call.name = match call.name.as_str() {
            "read" => "code_read",
            "write" => "code_write",
            "edit" => "code_change",
            other => other,
        }
        .to_string();
    }
    if crate::turn_gate::validate(&original).is_err() {
        return false;
    }
    let Some(schema) = tools.as_array() else {
        return false;
    };
    if !advertises(schema, "code_verify", false) {
        return false;
    }
    let last = turn.tool_calls.last().unwrap();
    if matches!(last.name.as_str(), "write" | "edit")
        && last.arguments.get("complete") == Some(&J::Bool(true))
    {
        return false;
    }
    let mut probe = turn.clone();
    let count = probe.tool_calls.len();
    let mut found = false;
    for (index, call) in probe.tool_calls.iter_mut().enumerate() {
        if index + 1 == count
            || !matches!(call.name.as_str(), "write" | "edit")
            || call.arguments.get("complete") != Some(&J::Bool(true))
        {
            continue;
        }
        if !advertises(schema, &call.name, true) {
            return false;
        }
        let J::Object(fields) = &mut call.arguments else {
            return false;
        };
        fields.retain(|(name, _)| name != "complete");
        found = true;
    }
    found && crate::model_names::restore(&mut probe, tools).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{json, model_names};

    fn schema() -> J {
        model_names::tools(&json::parse(r#"[
            {"function":{"name":"code_read","parameters":{"properties":{}}}},
            {"function":{"name":"code_change","description":"Edit","parameters":{"properties":{"path":{"type":"string"},"old":{"type":"string"},"new":{"type":"string"}},"required":["path","old","new"]}}},
            {"function":{"name":"code_write","description":"Write","parameters":{"properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}}},
            {"function":{"name":"code_verify","parameters":{"properties":{"complete":{"type":"boolean"}}}}}
        ]"#).unwrap())
    }

    fn turn(names: &[&str]) -> Turn {
        Turn {
            reasoning_content: None,
            content: "literal code_change".into(),
            finish_reason: "tool_calls".into(),
            usage: None,
            tool_calls: names
                .iter()
                .enumerate()
                .map(|(index, name)| ToolCall {
                    index: index as u64,
                    id: format!("call-{index}"),
                    name: (*name).into(),
                    arguments: json::parse(
                        r#"{"path":"a","new":"literal\\n complete:true code_verify"}"#,
                    )
                    .unwrap(),
                })
                .collect(),
        }
    }

    fn flag(turn: &mut Turn, index: usize, value: J) {
        let J::Object(arguments) = &mut turn.tool_calls[index].arguments else {
            panic!()
        };
        arguments.push(("complete".into(), value));
    }

    fn reject_unchanged(mut actual: Turn, schema: &J) {
        let original = actual.clone();
        assert_eq!(
            model_names::restore(&mut actual, schema),
            Err("INVALID_TURN")
        );
        assert_eq!(actual, original);
    }

    #[test]
    fn schema_adds_only_optional_boolean_to_mutations() {
        let view = schema();
        let functions: Vec<_> = view
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.get("function").unwrap())
            .collect();
        assert!(
            functions[0]
                .get("parameters")
                .unwrap()
                .get("properties")
                .unwrap()
                .get("complete")
                .is_none()
        );
        for function in &functions[1..3] {
            let parameters = function.get("parameters").unwrap();
            assert_eq!(
                parameters
                    .get("properties")
                    .unwrap()
                    .get("complete")
                    .unwrap()
                    .get("type")
                    .and_then(J::as_str),
                Some("boolean")
            );
            assert!(
                !parameters
                    .get("required")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v.as_str() == Some("complete"))
            );
        }
    }

    #[test]
    fn explicit_final_edit_and_write_expand_into_existing_operations() {
        for name in ["edit", "write"] {
            let mut actual = turn(&["read", name]);
            let literal = actual.tool_calls[1].arguments.clone();
            flag(&mut actual, 1, J::Bool(true));
            model_names::restore(&mut actual, &schema()).unwrap();
            assert_eq!(actual.tool_calls.len(), 3);
            assert_eq!(actual.tool_calls[0].id, "call-0");
            assert_eq!(actual.tool_calls[1].id, "call-1");
            assert_eq!(actual.tool_calls[1].arguments, literal);
            assert_eq!(actual.content, "literal code_change");
            let verification = &actual.tool_calls[2];
            assert_eq!(verification.index, 2);
            assert_eq!(verification.name, "code_verify");
            assert_eq!(
                verification.arguments,
                json::parse(r#"{"complete":true}"#).unwrap()
            );
            assert!(crate::tool_call_id::validate(&verification.id).is_ok());
            assert_ne!(verification.id, "call-1");
            assert!(crate::turn_gate::validate(&actual).is_ok());
        }
    }

    #[test]
    fn absent_or_false_does_not_verify_and_preserves_literal_arguments() {
        let mut plain = turn(&["edit", "write"]);
        let mut false_flag = plain.clone();
        flag(&mut false_flag, 0, J::Bool(false));
        flag(&mut false_flag, 1, J::Bool(false));
        model_names::restore(&mut plain, &schema()).unwrap();
        model_names::restore(&mut false_flag, &schema()).unwrap();
        assert_eq!(false_flag, plain);
        assert_eq!(plain.tool_calls.len(), 2);
        let mut verify = turn(&["code_verify"]);
        verify.tool_calls[0].arguments = json::parse(r#"{"complete":true}"#).unwrap();
        let before = verify.clone();
        model_names::restore(&mut verify, &schema()).unwrap();
        assert_eq!(verify, before);
    }

    #[test]
    fn repeated_completion_requires_explicit_final_mutation_and_one_final_check() {
        for names in [&["edit", "edit"][..], &["write", "edit", "write"]] {
            let mut actual = turn(names);
            let original = actual.clone();
            for index in 0..actual.tool_calls.len() {
                flag(&mut actual, index, J::Bool(true));
            }
            if !cfg!(feature = "study-batch-complete") {
                reject_unchanged(actual, &schema());
                continue;
            }
            model_names::restore(&mut actual, &schema()).unwrap();
            assert_eq!(actual.tool_calls.len(), names.len() + 1);
            for (expected, restored) in original.tool_calls.iter().zip(&actual.tool_calls) {
                assert_eq!(expected.arguments, restored.arguments);
                assert_eq!(expected.id, restored.id);
            }
            assert_eq!(actual.tool_calls.last().unwrap().name, "code_verify");
            assert_eq!(
                actual
                    .tool_calls
                    .iter()
                    .filter(|call| call.name == "code_verify")
                    .count(),
                1
            );
        }
        for last in [J::Bool(false), J::Null, J::String("true".into())] {
            let mut actual = turn(&["edit", "write"]);
            flag(&mut actual, 0, J::Bool(true));
            flag(&mut actual, 1, last);
            reject_unchanged(actual, &schema());
        }
    }

    #[test]
    fn nonfinal_flags_and_unadvertised_verification_fail_atomically() {
        for names in [
            &["edit", "read"][..],
            &["write", "edit"],
            &["write", "code_verify"],
        ] {
            let mut actual = turn(names);
            flag(&mut actual, 0, J::Bool(true));
            reject_unchanged(actual, &schema());
        }
        let mut actual = turn(&["write"]);
        flag(&mut actual, 0, J::Bool(true));
        let mut no_verify = schema();
        if let J::Array(tools) = &mut no_verify {
            tools.pop();
        }
        reject_unchanged(actual.clone(), &no_verify);
        let no_flag =
            json::parse(r#"[{"function":{"name":"write"}},{"function":{"name":"code_verify"}}]"#)
                .unwrap();
        reject_unchanged(actual, &no_flag);
    }

    #[test]
    fn nonboolean_and_duplicate_flags_fail_atomically() {
        for value in [
            J::Null,
            J::Number("1".into()),
            J::String("true".into()),
            J::Array(vec![]),
        ] {
            let mut actual = turn(&["edit"]);
            flag(&mut actual, 0, value);
            reject_unchanged(actual, &schema());
        }
        let mut actual = turn(&["write"]);
        flag(&mut actual, 0, J::Bool(true));
        flag(&mut actual, 0, J::Bool(false));
        reject_unchanged(actual, &schema());
    }

    #[test]
    fn malformed_original_indices_ids_and_oversized_arguments_are_not_repaired() {
        let mut valid = turn(&["read", "write"]);
        flag(&mut valid, 1, J::Bool(true));
        let mut actual = valid.clone();
        actual.tool_calls[1].index = 3;
        reject_unchanged(actual, &schema());
        let mut actual = valid.clone();
        actual.tool_calls[1].id = "call-0".into();
        reject_unchanged(actual, &schema());
        let mut actual = valid.clone();
        actual.tool_calls[1].id = "bad\nID".into();
        reject_unchanged(actual, &schema());
        let mut actual = valid.clone();
        actual.finish_reason = "stop".into();
        reject_unchanged(actual, &schema());
        let mut actual = valid;
        actual.tool_calls[1].arguments = J::Object(vec![
            ("content".into(), J::String("x".repeat(256_001))),
            ("complete".into(), J::Bool(true)),
        ]);
        reject_unchanged(actual, &schema());
    }

    #[test]
    fn expansion_counts_against_batch_limit_and_generated_ids_are_deterministic_unique() {
        let mut too_many = turn(&vec!["write"; 32]);
        flag(&mut too_many, 31, J::Bool(true));
        reject_unchanged(too_many, &schema());
        let mut first = turn(&["read", "write"]);
        flag(&mut first, 1, J::Bool(true));
        let mut second = first.clone();
        model_names::restore(&mut first, &schema()).unwrap();
        model_names::restore(&mut second, &schema()).unwrap();
        assert_eq!(first, second);
        let occupied = first.tool_calls[2].id.clone();
        let mut collision = turn(&["read", "write"]);
        collision.tool_calls[0].id = occupied.clone();
        flag(&mut collision, 1, J::Bool(true));
        model_names::restore(&mut collision, &schema()).unwrap();
        assert_eq!(collision.tool_calls[0].id, occupied);
        assert_ne!(collision.tool_calls[2].id, occupied);
    }
}
