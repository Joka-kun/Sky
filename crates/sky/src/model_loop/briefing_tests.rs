// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{MAX_INLINE_INPUT_BYTES, compile_briefing_messages};

#[test]
fn long_input_catalog_keeps_task_and_writable_paths_in_bounded_prompt() {
    let mut repository = draft();
    repository
        .inputs
        .extend((0..2000).map(|n| format!("generated/{n:04}-{}.txt", "fixture".repeat(21))));
    repository
        .inputs
        .extend(["zz-task.md", "zz-edit.md"].map(str::to_owned));
    repository.requirements[0].source = "zz-task.md".into();
    repository.write_scope = vec!["zz-edit.md".into()];
    let caller = J::Array(vec![]);
    let policy = crate::model_economy::Policy::default();
    let compiled = compile_briefing_messages(&repository, &caller, false, &policy);
    let messages = compiled.as_array().unwrap();
    let system = messages[0].get("content").and_then(J::as_str).unwrap();
    let task = messages[1].get("content").and_then(J::as_str).unwrap();
    assert!(system.contains("paths_only:true"));
    let payload = json::parse(task.strip_prefix("Task contract data:\n").unwrap()).unwrap();
    let inputs = payload.get("inputs").unwrap();
    assert!(json::stringify(inputs).len() <= MAX_INLINE_INPUT_BYTES);
    let entries = inputs.as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|path| path.as_str() == Some("zz-task.md"))
    );
    assert!(
        entries
            .iter()
            .any(|path| path.as_str() == Some("zz-edit.md"))
    );
    assert!(entries.len() < repository.inputs.len());
}
use crate::json::{self, JsonValue as J};
use crate::sealed::{Budgets, Draft, DraftContext, Requirement};

fn draft() -> Draft {
    Draft {
        schema_version: 2,
        task_id: "selective-language-regression".into(),
        goal: "Implement the literal TASK.md requirements".into(),
        inputs: vec![
            "TASK.md".into(),
            "src/solution.py".into(),
            "archive/old.md".into(),
        ],
        write_scope: vec!["src/solution.py".into()],
        checks: vec!["unit".into()],
        commands: vec!["test".into()],
        context: DraftContext {
            summary: "Literal project data stays exact".into(),
        },
        requirements: vec![Requirement {
            text: "Preserve café and 🙂 exactly".into(),
            source: "TASK.md".into(),
            checks: vec!["unit".into()],
        }],
        budgets: Budgets {
            model_calls: 16,
            tool_calls: 64,
            seconds: 210,
            context_chars: 128000,
        },
        raw_json: J::Null,
    }
}

#[test]
fn initial_message_count() {
    let msg = json::parse(r#"{"role":"user","content":"x"}"#).unwrap();
    let mut observed = vec![];
    for n in [62, 63, 64] {
        let input = J::Array(vec![msg.clone(); n]);
        assert_eq!(
            crate::model_history::validate_initial(&input, 192000),
            Ok(())
        );
        let compiled = compile_briefing_messages(&draft(), &input, false, &Default::default());
        observed.push((
            n,
            crate::model_history::validate_compiled(&compiled, 192000),
        ));
    }
    assert_eq!(observed, [(62, Ok(())), (63, Ok(())), (64, Ok(()))]);
}

#[test]
fn only_a_declared_readonly_input_can_recover_one_refused_edit_turn() {
    let d = draft();
    let mut recovery = None;
    let mut call = crate::stream_turn::ToolCall {
        name: "code_change".into(),
        index: 0,
        id: "edit1".into(),
        arguments: json::parse(r#"{"path":"archive/old.md"}"#).unwrap(),
    };
    assert!(!super::super::recovery::recover_readonly_edit(
        &d,
        &call,
        Some("INTEGRITY_ERROR"),
        1,
        &mut recovery
    ));
    assert!(super::super::recovery::recover_readonly_edit(
        &d,
        &call,
        Some("DENIED"),
        2,
        &mut recovery
    ));
    assert!(!super::super::recovery::recover_readonly_edit(
        &d,
        &call,
        Some("DENIED"),
        3,
        &mut recovery
    ));
    for path in ["src/solution.py", "undeclared.txt"] {
        call.arguments = J::Object(vec![("path".into(), J::String(path.into()))]);
        assert!(!super::super::recovery::recover_readonly_edit(
            &d,
            &call,
            Some("DENIED"),
            2,
            &mut recovery
        ));
    }
}

fn check(language: &str) {
    let caller = json::parse(
        r#"[{"role":"user","content":"Keep literal café and 🙂; do not translate paths."}]"#,
    )
    .unwrap();
    let selected = crate::model_economy::Policy::parse(
        &json::parse(&format!(
            r#"{{"workflow_language":"{}","selective_inputs":true}}"#,
            language
        ))
        .unwrap(),
    )
    .unwrap();
    let ordinary = crate::model_economy::Policy::parse(
        &json::parse(&format!(
            r#"{{"workflow_language":"{}","selective_inputs":false}}"#,
            language
        ))
        .unwrap(),
    )
    .unwrap();
    let result = compile_briefing_messages(&draft(), &caller, false, &selected);
    let control = compile_briefing_messages(&draft(), &caller, false, &ordinary);
    let messages = result.as_array().unwrap();
    let system = messages[0].get("content").and_then(J::as_str).unwrap();
    assert!(
        system.contains("inputs list readable permissions, not a required reading list"),
        "workflow translation discarded selective input policy: {}",
        language
    );
    assert!(system.contains("Follow the supplied task specification"));
    assert!(system.contains("STALE_READ"));
    assert!(system.contains("complete:true"));
    assert!(system.contains("verify the value with code_compute"));
    assert!(system.contains("existing files you will change, even empty ones"));
    for stale in [
        "conclude with concise ordinary text",
        "用简短普通文本结束",
        "заверши кратким обычным текстом",
    ] {
        assert!(
            !system.contains(stale),
            "conflicting completion guidance in {language}"
        );
    }
    assert_eq!(
        &messages[1..],
        &control.as_array().unwrap()[1..],
        "translation policy changed literal task/caller data"
    );
}

#[test]
fn selective_policy_survives_english_workflow() {
    check("en");
}
#[test]
fn selective_policy_survives_chinese_workflow() {
    check("zh");
}
#[test]
fn selective_policy_survives_russian_workflow() {
    check("ru");
}

#[cfg(all(feature = "study-atomic-edits", feature = "study-post-write-receipt"))]
#[test]
fn final_wire_guidance_has_no_obsolete_freshness_rule_in_any_language() {
    for language in [None, Some("en"), Some("ru"), Some("zh")] {
        let policy = match language {
            Some(language) => crate::model_economy::Policy::parse(
                &json::parse(&format!(r#"{{"workflow_language":"{}"}}"#, language)).unwrap(),
            )
            .unwrap(),
            None => crate::model_economy::Policy::default(),
        };
        let compiled = compile_briefing_messages(&draft(), &J::Array(vec![]), false, &policy);
        let wire = crate::model_names::messages(&compiled);
        let system = wire.as_array().unwrap()[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap();
        for obsolete in [
            "invalidates that file read",
            "A mutation invalidates the file read",
            "Изменение делает чтение этого файла устаревшим",
            "修改会使该文件的读取失效",
            "Read before replace or delete.",
            "Перед заменой или удалением прочитай файл.",
            "替换或删除前必须读取。",
        ] {
            assert!(!system.contains(obsolete), "{language:?}: {obsolete}");
        }
        assert!(system.contains("write_verified"));
        assert!(system.contains("batch_replace"));
        assert!(system.contains("continuation arguments exactly"));
        assert!(system.contains("selected checks"));
    }
}

#[test]
fn archived_task_file_does_not_override_supplied_goal() {
    let mut repository = draft();
    repository.goal = "Fix the repository regression".into();
    repository.requirements[0].source = "user".into();
    let caller =
        json::parse(r#"[{"role":"user","content":"Fix the repository regression"}]"#).unwrap();
    for language in ["en", "zh", "ru"] {
        let selected = crate::model_economy::Policy::parse(
            &json::parse(&format!(
                r#"{{"workflow_language":"{}","selective_inputs":true}}"#,
                language,
            ))
            .unwrap(),
        )
        .unwrap();
        let result = compile_briefing_messages(&repository, &caller, false, &selected);
        let system = result.as_array().unwrap()[0]
            .get("content")
            .and_then(J::as_str)
            .unwrap();
        assert!(!system.contains("Read TASK.md first"));
        assert!(system.contains("Follow the supplied task specification"));
        assert!(system.contains("STALE_READ"));
        assert!(system.contains("complete:true"));
    }
}

#[test]
fn exact_user_brief_is_sent_once_and_followup_is_kept() {
    let mut d = draft();
    let task = "Preserve café and 🙂 exactly, including the final newline.";
    d.goal = format!("{task}\nVerify the candidate.");
    d.requirements[0].source = "user".into();
    d.requirements[0].text = task.into();
    let input = |text| {
        J::Object(vec![
            ("role".into(), J::String("user".into())),
            ("content".into(), J::String(String::from(text))),
        ])
    };
    let followup = input("Keep the log.");
    let compiled = compile_briefing_messages(
        &d,
        &J::Array(vec![input(task), followup.clone()]),
        false,
        &Default::default(),
    );
    let items = compiled.as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[2], input(task));
    assert_eq!(items[3], followup);
    let brief = items[1].get("content").unwrap().as_str().unwrap();
    assert_eq!(json::stringify(&compiled).matches(task).count(), 1);
    assert!(brief.contains(super::USER_TASK));
    assert_eq!(d.requirements[0].text, task);
    assert_eq!(d.goal, format!("{task}\nVerify the candidate."));
    assert!(brief.contains("Verify the candidate."));
    let other = compile_briefing_messages(
        &d,
        &J::Array(vec![input("Different request")]),
        false,
        &Default::default(),
    );
    assert_eq!(other.as_array().unwrap()[2], input("Different request"));
    let mut annotated = input(task);
    if let J::Object(fields) = &mut annotated {
        fields.push(("name".into(), J::String("reviewer".into())));
    }
    let raw = [annotated];
    assert!(super::scoped_goal(&d, &raw).is_none());
    d.goal = format!("{task} with more detail");
    let raw = [input(task)];
    assert!(super::scoped_goal(&d, &raw).is_none());
    d.goal = task.into();
    d.requirements[0].source = "TASK.md".into();
    assert!(super::scoped_goal(&d, &raw).is_none());
    d.requirements[0].source = "user".into();
    d.requirements.push(d.requirements[0].clone());
    assert!(super::scoped_goal(&d, &raw).is_none());
}
