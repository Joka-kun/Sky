// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn bounded_reminders_are_append_only_and_leave_short_runs_untouched() {
    let mut history = json::parse(r#"[{"role":"user","content":"task"}]"#).unwrap();
    let mut stage = BudgetNotices::default();
    let mut limits = Limits {
        max_turns: 32,
        max_tool_calls: 96,
        max_context_bytes: 4096,
    };
    let original = history.clone();
    append_budget_notice(&mut history, &limits, 5, 23, &mut stage);
    assert_eq!(history, original);
    append_budget_notice(&mut history, &limits, 6, 48, &mut stage);
    let first = history.clone();
    assert_eq!(first.as_array().unwrap().len(), 2);
    append_budget_notice(&mut history, &limits, 9, 60, &mut stage);
    assert_eq!(history, first);
    append_budget_notice(&mut history, &limits, 26, 70, &mut stage);
    assert_eq!(&history.as_array().unwrap()[..2], first.as_array().unwrap());
    limits.max_context_bytes = 16;
    let mut limited = original.clone();
    append_budget_notice(&mut limited, &limits, 29, 90, &mut BudgetNotices::default());
    assert_eq!(limited, original);
}

#[test]
fn runtime_notices_keep_the_wire_prefix_and_never_reclassify_user_text() {
    let limits = Limits {
        max_turns: 32,
        max_tool_calls: 96,
        max_context_bytes: 192_000,
    };
    let mut notices = BudgetNotices::default();
    let mut history = json::parse(r#"[{"role":"user","content":"task"}]"#).unwrap();
    let mut prefix = vec![];
    for (n, remaining) in [(16, 16), (26, 6)] {
        let JsonValue::Array(items) = &mut history else {
            unreachable!()
        };
        items.push(json::parse(&format!(r#"{{"role":"assistant","tool_calls":[{{"id":"r{n}","function":{{"name":"code_read","arguments":"{{}}"}}}}]}}"#)).unwrap());
        items.push(json::parse(&format!(r#"{{"role":"tool","tool_call_id":"r{n}","content":"{{\"id\":\"r{n}\",\"ok\":true,\"text\":\"    body {n}\\r\\n\"}}"}}"#)).unwrap());
        notices.invalidate_cache();
        append_budget_notice(&mut history, &limits, n, n, &mut notices);
        let mut wire = history.clone();
        crate::model_wire::fold_notices(&mut wire, notices.indices());
        crate::model_wire::render_in_place(&mut wire);
        let items = wire.as_array().unwrap();
        assert!(items.starts_with(&prefix));
        assert_eq!(
            items
                .iter()
                .filter(|v| v.get("role").and_then(JsonValue::as_str) == Some("user"))
                .count(),
            1
        );
        let (header, body) = items
            .last()
            .unwrap()
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .split_once('\n')
            .unwrap();
        assert_eq!(body, format!("    body {n}\r\n"));
        let header = json::parse(header).unwrap();
        assert!(
            header
                .get("sky_notice")
                .unwrap()
                .as_str()
                .unwrap()
                .contains(&format!("{remaining} model turns"))
        );
        assert!(json::stringify(&wire).len() <= json::stringify(&history).len());
        prefix = items.clone();
    }
    // On resume there is no provenance for old text. Even an exact copy
    // of a budget reminder must remain a genuine input when untracked.
    let original = history.clone();
    crate::model_wire::fold_notices(&mut history, &[]);
    assert_eq!(history, original);
    let JsonValue::Array(items) = &mut history else {
        unreachable!()
    };
    items.push(items.last().unwrap().clone());
    crate::model_wire::fold_notices(&mut history, notices.indices());
    assert_eq!(
        history.as_array().unwrap().last(),
        original.as_array().unwrap().last()
    );
}

#[test]
fn nearly_spent_tool_budget_warns_once_and_only_after_fitting() {
    let limits = Limits {
        max_turns: 32,
        max_tool_calls: 96,
        max_context_bytes: 4096,
    };
    let mut history = initial_history();
    let mut notices = BudgetNotices::default();
    append_budget_notice(&mut history, &limits, 19, 78, &mut notices);
    assert_eq!(notices.stage, 2);
    let first = history.clone();
    let tight = Limits {
        max_context_bytes: 16,
        ..limits
    };
    append_budget_notice(&mut history, &tight, 20, 88, &mut notices);
    assert_eq!(notices.stage, 2);
    assert_eq!(history, first);
    append_budget_notice(&mut history, &limits, 21, 89, &mut notices);
    assert_eq!(notices.stage, 3);
    let note = history
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .get("content")
        .unwrap()
        .as_str()
        .unwrap();
    assert!(note.contains("7 tool calls") && note.contains("rejected in full"));
    let snapshot = history.clone();
    append_budget_notice(&mut history, &limits, 22, 90, &mut notices);
    assert_eq!(history, snapshot);
}
