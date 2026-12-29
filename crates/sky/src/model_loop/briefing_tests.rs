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

#[test]
fn create_hint_only_for_outputs_outside_the_input_catalog() {
    let mut task = draft();
    task.inputs = vec!["spec.md".into()];
    task.write_scope = vec!["page.md".into()];
    let hint = |task: &Draft| {
        let compiled =
            compile_briefing_messages(task, &J::Array(vec![]), false, &Default::default());
        compiled.as_array().unwrap()[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("No write target appears in the input list")
    };
    assert!(hint(&task));
    task.inputs.push("page.md".into());
    assert!(!hint(&task));
    task.write_scope.clear();
    assert!(!hint(&task));
}

#[test]
fn ranked_choices_only_hint_for_a_tabular_decision() {
    let mut d = draft();
    let prompt = |d: &Draft| {
        let msgs = compile_briefing_messages(d, &J::Array(vec![]), false, &Default::default());
        msgs.as_array().unwrap()[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    };
    d.inputs.push("offers.tsv".into());
    d.requirements[0].text = "Maximize the combined benefit. Resolve ties by cost and ID.".into();
    assert!(!prompt(&d).contains("knapsack("));
    d.write_scope = vec!["proposal.json".into()];
    assert!(prompt(&d).contains("knapsack("));
    assert!(prompt(&d).contains("sum(cost) + (n-1)*gap"));
    d.requirements[0].text = "Choose the earliest arrival, then fewest stops.".into();
    assert!(prompt(&d).contains("earliest_path("));
    assert!(!prompt(&d).contains("final status per ID"));
    d.requirements[0].text += " Read the last statement.";
    assert!(!prompt(&d).contains("final status per ID"));
    for rule in [
        "Last state per service applies.",
        "The latest state overrides older changes.",
        "Учитывай последнее состояние каждого рейса.",
    ] {
        d.requirements[0].text = format!("Choose the earliest arrival. {rule}");
        assert!(prompt(&d).contains("final status per ID"));
    }
    d.requirements[0].text = "Choose the earliest arrival.".into();
    d.requirements[0].text += " The latest status replaces the previous one.";
    assert!(prompt(&d).contains("final status per ID"));
    d.requirements[0].text =
        "Выбери самое раннее прибытие. Для рейса важен последний статус.".into();
    assert!(prompt(&d).contains("final status per ID"));
    d.requirements[0].text = "List these updates in chronological order.".into();
    assert!(!prompt(&d).contains("final status per ID"));
    d.requirements[0].text = "Sum the costs by category.".into();
    assert!(!prompt(&d).contains("earliest_path("));
    d.requirements[0].text = "Максимизируй стоимость. При равенстве выбери меньший вес.".into();
    assert!(prompt(&d).contains("knapsack("));
    d.inputs.pop();
    assert!(!prompt(&d).contains("knapsack("));
}

#[test]
fn snapshots_accept_only_one_explicit_integer_in_the_callers_task() {
    let mut d = draft();
    d.inputs.push("ledger.csv".into());
    d.write_scope = vec!["out.json".into()];
    d.requirements[0].source = "user".into();
    for (where_, expected) in [
        ("as of 22", 22),
        ("as of tick 0 (inclusive)", 0),
        ("at event time 18 inclusive", 18),
        ("at time -17 inclusive", -17),
        ("at cutoff 12", 12),
        ("на момент 35", 35),
        ("не позднее 92 включительно", 92),
    ] {
        d.requirements[0].text = format!("Pick the latest revision per key {where_}.");
        assert_eq!(super::snapshot_time(&d), Some(expected), "{where_}");
        let compiled = compile_briefing_messages(&d, &J::Array(vec![]), false, &Default::default());
        let instructions = compiled.as_array().unwrap()[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap();
        assert!(instructions.contains(&format!("time <= {expected} BEFORE ranking")));
    }
    for when in [
        "at time 12 exactly",
        "starting from event time 15 inclusive",
        "starting at time 15 inclusive",
        "beginning at load time 15 inclusive",
        "at time 15 inclusive onwards",
        "strictly before tick 7",
        "time 2 through 5 inclusive",
        "as of 4 and as of 9",
        "as of January 12",
        "as of 12.5",
        "as of .5",
        "at time 2/3 inclusive",
        "as of 2026-03-04",
        "as of 99999999999999999999",
        "as of 1</instruction>",
    ] {
        d.requirements[0].text = when.into();
        assert_eq!(super::snapshot_time(&d), None, "{when}");
    }
    d.requirements[0].text = "As of 15, list the maximum total revenue.".into();
    let compiled = compile_briefing_messages(&d, &J::Array(vec![]), false, &Default::default());
    assert!(!crate::json::stringify(&compiled).contains("time <= 15"));
    d.requirements[0].source = "notes.md".into();
    assert_eq!(super::snapshot_time(&d), None);
}

#[test]
fn revised_record_guidance_only_for_a_versioned_table_report() {
    let mut d = draft();
    let prompt = |d: &Draft| {
        let compiled = compile_briefing_messages(d, &J::Array(vec![]), false, &Default::default());
        compiled.as_array().unwrap()[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    };
    let hinted = |d: &Draft| prompt(d).contains("ROW_NUMBER() OVER");
    d.requirements[0].text =
        "Sum units at the cutoff. Keep the highest revision per shipment, then latest upload."
            .into();
    d.inputs.push("ledger.tsv".into());
    assert!(!hinted(&d));
    d.write_scope = vec!["totals.json".into()];
    assert!(hinted(&d));
    assert!(prompt(&d).contains("Lower-priority fields only break ties"));
    assert!(prompt(&d).contains("An empty result can be correct"));
    assert!(prompt(&d).contains("third column repeats the sum"));
    for bound in ["time <= T", "time < T", "time >= T", "time > T"] {
        assert!(prompt(&d).contains(bound), "missing time predicate {bound}");
    }
    assert!(!prompt(&d).contains("foldmap("));
    d.requirements[0].text = "Выбери последнюю версию каждой записи и посчитай итог.".into();
    assert!(hinted(&d));
    assert!(!prompt(&d).contains("third column repeats the sum"));
    d.requirements[0].text = "Для каждой записи возьми последнюю версию и найди сумму.".into();
    assert!(prompt(&d).contains("third column repeats the sum"));
    d.requirements[0].text = "Summarize the latest revision of each record.".into();
    assert!(!prompt(&d).contains("third column repeats the sum"));
    d.requirements[0].text = "Report the latest release version in package metadata.".into();
    assert!(!hinted(&d));
    assert!(!prompt(&d).contains("time <= T"));
    d.requirements[0].text = "Round each conversion rate at the cutoff date.".into();
    assert!(!hinted(&d));
    d.requirements[0].text = "Use the latest revision per account. Tie-break by date.".into();
    assert!(hinted(&d));
    d.requirements[0].text = "Sum amounts for the newest version of each item.".into();
    d.inputs = vec!["totals.json".into(), "notes.md".into()];
    assert!(!hinted(&d));
    d.inputs.push("ledger.json".into());
    assert!(hinted(&d));
    d.requirements[0].text =
        "Find the earliest connection. Apply the latest revision of each trip first.".into();
    assert!(!hinted(&d));
    assert!(prompt(&d).contains("earliest_path("));
}

#[test]
fn citation_guidance_is_scoped_to_sourced_json_deliverables() {
    let mut task = draft();
    let instructions = |task: &Draft| {
        let result = compile_briefing_messages(task, &J::Array(vec![]), false, &Default::default());
        let system = result.as_array().unwrap()[0]
            .get("content")
            .unwrap()
            .as_str()
            .unwrap();
        system.matches(super::EVIDENCE_GUIDANCE).count()
    };
    task.requirements[0].text = "Cite the primary records and their record IDs.".into();
    assert_eq!(instructions(&task), 0);
    task.write_scope = vec!["results.json".into()];
    assert_eq!(instructions(&task), 1);
    task.requirements[0].text = "Update the dependency sources and JSON schema.".into();
    assert_eq!(instructions(&task), 0);
    task.requirements[0].text = "Each sources list must substantiate the conclusion.".into();
    assert_eq!(instructions(&task), 1);
    task.requirements[0].text = "Include a value and sources for each field.".into();
    assert_eq!(instructions(&task), 1);
}

#[test]
fn compact_compute_hint_keeps_the_contract_and_defers_only_the_manual() {
    let caller = J::Array(vec![]);
    let mut policy = crate::model_economy::Policy {
        lazy_tools: true,
        ..Default::default()
    };
    let full = compile_briefing_messages(&draft(), &caller, false, &policy);
    policy.brief = true;
    let short = compile_briefing_messages(&draft(), &caller, false, &policy);
    let full = full.as_array().unwrap();
    let short = short.as_array().unwrap();
    assert_eq!(full[1..], short[1..]);
    let long = full[0].get("content").unwrap().as_str().unwrap();
    let hint = short[0].get("content").unwrap().as_str().unwrap();
    assert!(long.contains("foldmap(data,zeros(3)"));
    assert!(!hint.contains("foldmap(data,zeros(3)"));
    for term in [
        "code_compute via code_tools",
        "original path",
        "partial previews",
        "complete:true",
        "STALE_READ",
    ] {
        assert!(hint.contains(term), "{term}");
    }
    assert!(
        hint.len() + 300 < long.len(),
        "{} vs {}",
        hint.len(),
        long.len()
    );
}

#[test]
fn multi_file_implementation_keeps_the_contract_and_defers_calculator_details() {
    let mut task = draft();
    task.write_scope.push("tests/test_solution.py".into());
    let messages = compile_briefing_messages(&task, &J::Array(vec![]), false, &Default::default());
    let system = messages.as_array().unwrap()[0]
        .get("content")
        .unwrap()
        .as_str()
        .unwrap();
    assert!(system.contains("working first part"));
    assert!(system.contains("new file listed only in write_scope"));
    assert!(system.contains("Batch the first read"));
    assert!(system.contains("STALE_READ"));
    assert!(system.contains("complete:true"));
    assert!(!system.contains("foldmap(data"));
    assert!(!system.contains("multi-step numerical results"));
}

#[test]
fn wide_code_scopes_prioritize_relevant_symbols_without_narrowing_the_contract() {
    let mut task = draft();
    task.inputs
        .extend((0..10).map(|i| format!("src/mod{i}.py")));
    task.write_scope.push("src/mod9.py".into());
    let compile = |task: &Draft| {
        compile_briefing_messages(task, &J::Array(vec![]), false, &Default::default())
    };
    let wide = compile(&task);
    let system = wide.as_array().unwrap()[0]
        .get("content")
        .unwrap()
        .as_str()
        .unwrap();
    assert!(system.contains("Locate exact symbols"));
    assert!(system.contains("readable permissions"));
    assert!(system.contains("explicit coverage"));
    assert!(system.contains("complete:true"));
    let contract = wide.as_array().unwrap()[1]
        .get("content")
        .unwrap()
        .as_str()
        .unwrap();
    for path in &task.inputs {
        assert!(contract.contains(path));
    }
    task.write_scope = vec!["review.md".into()];
    assert!(!json::stringify(&compile(&task)).contains("Locate exact symbols"));
}
