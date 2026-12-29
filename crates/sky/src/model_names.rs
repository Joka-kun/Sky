// Sky by NEXCORE - Created by Teo
// SPDX-License-Identifier: MPL-2.0

use crate::json::JsonValue as J;

fn field<'a>(value: &'a mut J, key: &str) -> Option<&'a mut J> {
    let J::Object(fields) = value else {
        return None;
    };
    fields
        .iter_mut()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn outward(name: &str) -> &str {
    match name {
        "code_read" => "read",
        "code_change" => "edit",
        "code_write" => "write",
        other => other,
    }
}

fn inward(name: &str) -> &str {
    match name {
        "read" => "code_read",
        "edit" => "code_change",
        "write" => "code_write",
        other => other,
    }
}

fn trusted_description(text: &str) -> String {
    // Match complete tool names only. Do not change longer identifiers or their prefixes.
    let mut renamed = String::with_capacity(text.len());
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        if ch != '_' && !ch.is_alphanumeric() {
            renamed.push_str(outward(&text[start..index]));
            renamed.push(ch);
            start = index + ch.len_utf8();
        }
    }
    renamed.push_str(outward(&text[start..]));
    renamed
}

fn rename_function(function: &mut J) {
    if let Some(J::String(name)) = field(function, "name") {
        *name = outward(name).to_string();
    }
}

pub(crate) fn tools(tools: &J) -> J {
    let mut view = tools.clone();
    if let J::Array(items) = &mut view {
        for tool in items {
            if let Some(function) = field(tool, "function") {
                rename_function(function);
                if let Some(J::String(description)) = field(function, "description") {
                    *description = trusted_description(description);
                }
                #[cfg(feature = "study-fused-verify")]
                crate::fused_verify::advertise(function);
            }
        }
    }
    view
}

#[cfg(test)]
pub(crate) fn messages(messages: &J) -> J {
    let mut view = messages.clone();
    rename_messages(&mut view);
    view
}

pub(crate) fn rename_messages(view: &mut J) {
    let J::Array(items) = view else { return };
    for (index, message) in items.iter_mut().enumerate() {
        let role = message.get("role").and_then(J::as_str);
        if index == 0 && role == Some("system") {
            if let Some(J::String(content)) = field(message, "content") {
                *content = trusted_description(content);
            }
        } else if role == Some("assistant")
            && let Some(J::Array(calls)) = field(message, "tool_calls")
        {
            for call in calls {
                if let Some(function) = field(call, "function") {
                    rename_function(function);
                }
            }
        }
    }
}

// Validate the complete wire batch before restoring canonical names. The optional
// study adapter expands explicit completion before budget/authority dispatch.
pub(crate) fn restore(turn: &mut crate::stream_turn::Turn, schema: &J) -> Result<(), &'static str> {
    let schema = schema.as_array().ok_or("INVALID_TURN")?;
    if !turn.tool_calls.iter().all(|call| {
        schema.iter().any(|entry| {
            entry
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(J::as_str)
                == Some(call.name.as_str())
        })
    }) {
        return Err("INVALID_TURN");
    }
    #[cfg(feature = "study-fused-verify")]
    {
        let mut restored = turn.clone();
        for call in &mut restored.tool_calls {
            call.name = inward(&call.name).to_string();
        }
        crate::fused_verify::expand(&mut restored, schema)?;
        *turn = restored;
    }
    #[cfg(not(feature = "study-fused-verify"))]
    for call in &mut turn.tool_calls {
        call.name = inward(&call.name).to_string();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        json,
        stream_turn::{ToolCall, Turn},
    };

    #[test]
    fn schema_changes_only_names_and_trusted_descriptions() {
        let original = json::parse(r#"[{"type":"function","function":{"name":"code_change","description":"Use code_read before code_change","parameters":{"type":"object","properties":{"new":{"type":"string"}}}}}]"#).unwrap();
        let mut expected = original.clone();
        if let J::Array(items) = &mut expected {
            let function = field(&mut items[0], "function").unwrap();
            *field(function, "name").unwrap() = J::String("edit".into());
            *field(function, "description").unwrap() = J::String("Use read before edit".into());
        }
        #[cfg(feature = "study-fused-verify")]
        if let J::Array(items) = &mut expected {
            crate::fused_verify::advertise(field(&mut items[0], "function").unwrap());
        }
        assert_eq!(tools(&original), expected);
        assert_eq!(
            original.as_array().unwrap()[0]
                .get("function")
                .unwrap()
                .get("name")
                .and_then(J::as_str),
            Some("code_change")
        );
    }

    #[test]
    fn untrusted_text_and_arguments_are_not_rewritten() {
        let original = json::parse(r#"[{"role":"system","content":"Use code_read then code_change"},{"role":"user","content":"code_read code_change"},{"role":"assistant","content":"code_change","tool_calls":[{"id":"x","type":"function","function":{"name":"code_change","arguments":"{\"new\":\"code_read\\\\n\"}"}}]},{"role":"tool","tool_call_id":"x","content":"code_change code_read"}]"#).unwrap();
        let view = messages(&original);
        let a = original.as_array().unwrap();
        let b = view.as_array().unwrap();
        assert_eq!(
            b[0].get("content").and_then(J::as_str),
            Some("Use read then edit")
        );
        assert_eq!(a[1], b[1]);
        assert_eq!(a[3], b[3]);
        assert_eq!(a[2].get("content"), b[2].get("content"));
        let old = &a[2].get("tool_calls").unwrap().as_array().unwrap()[0];
        let new = &b[2].get("tool_calls").unwrap().as_array().unwrap()[0];
        assert_eq!(old.get("id"), new.get("id"));
        assert_eq!(
            old.get("function").unwrap().get("arguments"),
            new.get("function").unwrap().get("arguments")
        );
        assert_eq!(
            new.get("function").unwrap().get("name").and_then(J::as_str),
            Some("edit")
        );
    }

    fn turn(names: &[&str]) -> Turn {
        Turn {
            reasoning_content: None,
            content: String::new(),
            finish_reason: "tool_calls".into(),
            usage: None,
            tool_calls: names
                .iter()
                .enumerate()
                .map(|(index, name)| ToolCall {
                    index: index as u64,
                    id: format!("call-{index}"),
                    name: name.to_string(),
                    arguments: json::parse(r#"{"path":"a","new":"literal\\n"}"#).unwrap(),
                })
                .collect(),
        }
    }

    #[test]
    fn incoming_names_restore_without_changing_arguments() {
        let schema = json::parse(r#"[{"function":{"name":"read"}},{"function":{"name":"edit"}},{"function":{"name":"write"}},{"function":{"name":"code_verify"}}]"#).unwrap();
        let mut actual = turn(&["read", "edit", "write", "code_verify"]);
        let expected = turn(&["code_read", "code_change", "code_write", "code_verify"]);
        restore(&mut actual, &schema).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn unadvertised_originals_and_mixed_batches_are_rejected_atomically() {
        let schema =
            json::parse(r#"[{"function":{"name":"read"}},{"function":{"name":"edit"}}]"#).unwrap();
        for names in [
            &["code_read"][..],
            &["read", "code_change"],
            &["read", "code_browser"],
            &["read", "unknown"],
        ] {
            let mut actual = turn(names);
            let before = actual.clone();
            assert_eq!(restore(&mut actual, &schema), Err("INVALID_TURN"));
            assert_eq!(actual, before);
        }
    }

    #[cfg(all(feature = "study-atomic-edits", feature = "study-post-write-receipt"))]
    #[test]
    fn actual_wire_edit_schema_preserves_receipts_and_expands_atomic_completion() {
        let schema = tools(&crate::one_turn::tool_schema());
        let edit = schema
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("function"))
            .find(|f| f.get("name").and_then(J::as_str) == Some("edit"))
            .unwrap();
        let description = edit.get("description").and_then(J::as_str).unwrap();
        assert!(description.contains("current write_verified receipt"));
        assert!(description.contains("batch_replace"));
        let properties = edit.get("parameters").unwrap().get("properties").unwrap();
        let required = edit
            .get("parameters")
            .unwrap()
            .get("required")
            .unwrap()
            .as_array()
            .unwrap();
        assert!(required.iter().any(|key| key.as_str() == Some("new")));
        assert_eq!(
            properties.get("new").unwrap().get("type"),
            Some(&json::parse(r#"["string","null"]"#).unwrap())
        );
        assert!(properties.get("edits").is_some());
        assert!(properties.get("sha256").is_none());
        let complete = properties
            .get("complete")
            .unwrap()
            .get("description")
            .unwrap()
            .as_str()
            .unwrap();
        assert!(complete.contains("every call and check succeeds"));
        assert!(!description.contains("complete:true"));
        let write = schema
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.get("function"))
            .find(|f| f.get("name").and_then(J::as_str) == Some("write"))
            .unwrap();
        assert!(
            !write
                .get("description")
                .unwrap()
                .as_str()
                .unwrap()
                .contains("consume the read freshness")
        );
        assert!(
            write
                .get("description")
                .unwrap()
                .as_str()
                .unwrap()
                .contains("Empty content cannot erase an existing nonempty file")
        );
        let mut actual = turn(&["edit"]);
        actual.tool_calls[0].arguments = json::parse(
            r#"{"action":"batch_replace","path":"a","edits":[{"old":"A","new":"B"}],"complete":true}"#).unwrap();
        restore(&mut actual, &schema).unwrap();
        assert_eq!(actual.tool_calls.len(), 2);
        assert_eq!(actual.tool_calls[0].name, "code_change");
        assert!(actual.tool_calls[0].arguments.get("complete").is_none());
        crate::atomic_edits::parse(&actual.tool_calls[0].arguments).unwrap();
        assert_eq!(actual.tool_calls[1].name, "code_verify");
        assert_eq!(
            actual.tool_calls[1].arguments.get("complete"),
            Some(&J::Bool(true))
        );
        // The expanded mutation is not itself a successful completion. The
        // unchanged completion gate must still receive every selected receipt.
        let mut outcome = crate::one_turn::Outcome {
            rejected_tool_turn: None,
            reasoning_content: None,
            content: None,
            finish_reason: Some("tool_calls".into()),
            usage: None,
            error: None,
            tool_calls: actual.tool_calls.clone(),
            tool_results: vec![json::parse(r#"{"ok":true}"#).unwrap(), J::Null],
        };
        let id = &actual.tool_calls[1].id;
        for passed in [false, true] {
            outcome.tool_results[1] = json::parse(&format!(
                r#"{{"id":"{}","ok":true,"checks":[{{"id":"qa","passed":{}}}]}}"#,
                id, passed
            ))
            .unwrap();
            assert_eq!(
                crate::model_completion::verified(&outcome, &["qa".into()]),
                passed
            );
            assert!(!crate::model_completion::verified(
                &outcome,
                &["other".into()]
            ));
        }
    }
}

#[cfg(test)]
mod description_alias_tests {
    use super::*;
    #[test]
    fn descriptions_translate_only_complete_tool_identifiers() {
        let cases = [
            ("code_read,code_change;code_write", "read,edit;write"),
            (
                "code_read_file code_reader кодcode_write mycode_read",
                "code_read_file code_reader кодcode_write mycode_read",
            ),
            (
                "вызови (code_change) или code_read",
                "вызови (edit) или read",
            ),
            ("", ""),
        ];
        for (src, expected) in cases {
            assert_eq!(trusted_description(src), expected);
        }
        let source = crate::json::parse(r#"[{"role":"system","content":"Use code_read on code_reader.py"},{"role":"user","content":"code_read"}]"#).unwrap();
        let view = messages(&source);
        let rows = view.as_array().unwrap();
        assert_eq!(
            rows[0].get("content").and_then(J::as_str),
            Some("Use read on code_reader.py")
        );
        assert_eq!(rows[1], source.as_array().unwrap()[1]);
    }
}
