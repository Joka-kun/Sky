// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Internal `__model-worker` entry point.
//!
//! The parent launcher spawns this child with a bounded environment. The child
//! is the only place that runs the model loop, so engine-specific environment
//! (for example `SKY_NATIVE_SANDBOX=1`) is set without touching the parent.

use std::path::{Path, PathBuf};

use sky::json::JsonValue;
use sky::model_cli_input;
use sky::sealed::{Policy, parse_policy};

use super::Opts;
use super::util::{n, obj, opt_s, s};

const WORKER_OUTPUT_LIMIT: usize = 4_194_304;
const OUTPUT_LIMIT_JSON: &str = concat!(
    "{\"ok\":false,",
    "\"error\":\"OUTPUT_LIMIT\",",
    "\"turns\":[],",
    "\"tools_used\":0,",
    "\"terminal\":false}"
);

fn json_encoded_len(value: &JsonValue) -> usize {
    sky::json::encoded_len(value, WORKER_OUTPUT_LIMIT, usize::MAX).unwrap_or(usize::MAX)
}

fn encode(outcome: sky::model_loop::Outcome, tools_used: u64, terminal: bool) -> JsonValue {
    let ok = outcome.error.is_none();
    let turns = outcome
        .turns
        .into_iter()
        .map(|turn| {
            let calls = JsonValue::Array(
                turn.tool_calls
                    .into_iter()
                    .map(|call| {
                        obj(vec![
                            ("index", n(call.index)),
                            ("id", s(call.id)),
                            ("name", s(call.name)),
                            ("arguments", call.arguments),
                        ])
                    })
                    .collect(),
            );
            let mut fields: Vec<(String, JsonValue)> = vec![
                ("content".into(), opt_s(turn.content.as_deref())),
                ("finish_reason".into(), opt_s(turn.finish_reason.as_deref())),
                ("usage".into(), turn.usage.unwrap_or(JsonValue::Null)),
                ("tool_calls".into(), calls),
                ("tool_results".into(), JsonValue::Array(turn.tool_results)),
                ("error".into(), opt_s(turn.error.as_deref())),
            ];
            if let Some(record) = turn.rejected_tool_turn {
                fields.push(("rejected_tool_turn".into(), record.raw_assistant().clone()));
            }
            JsonValue::Object(fields)
        })
        .collect();
    obj(vec![
        ("ok", JsonValue::Bool(ok)),
        ("error", opt_s(outcome.error.as_deref())),
        ("turns", JsonValue::Array(turns)),
        ("tools_used", n(tools_used)),
        ("terminal", JsonValue::Bool(terminal)),
    ])
}

fn encode_limited(
    outcome: sky::model_loop::Outcome,
    tools_used: u64,
    terminal: bool,
) -> Result<String, ()> {
    let value = encode(outcome, tools_used, terminal);
    if json_encoded_len(&value) > WORKER_OUTPUT_LIMIT {
        return Err(());
    }
    Ok(sky::json::stringify(&value))
}

fn print_output(
    outcome: sky::model_loop::Outcome,
    tools_used: u64,
    terminal: bool,
    exit_code: i32,
) -> i32 {
    match encode_limited(outcome, tools_used, terminal) {
        Ok(json) => {
            println!("{json}");
            exit_code
        }
        Err(()) => {
            println!("{OUTPUT_LIMIT_JSON}");
            1
        }
    }
}

fn startup_outcome(error: &str) -> sky::model_loop::Outcome {
    sky::model_loop::Outcome {
        messages: JsonValue::Null,
        turns: Vec::new(),
        error: Some(error.to_string()),
    }
}

fn prepare(run: &Path) -> Result<(PathBuf, String, Policy, model_cli_input::Inputs), &'static str> {
    let project = run.join("project");
    let contract_text = sky::contract::read_control_file(&run.join("task.contract"))
        .map_err(|error| sky::model_cli_runtime::report_startup_failure("read_contract", &error))?;
    let operator_text = sky::contract::read_control_file(&run.join("operator.json"))
        .map_err(|error| sky::model_cli_runtime::report_startup_failure("read_operator", &error))?;
    let policy = parse_policy(&operator_text).map_err(|error| {
        sky::model_cli_runtime::report_startup_failure("parse_operator", &error)
    })?;
    let validated =
        sky::envelope::validate(&project, &contract_text, &policy).map_err(|error| {
            sky::model_cli_runtime::report_startup_failure("validate_envelope", &error)
        })?;
    let root = sky::native_fs::Root::open(run)
        .map_err(|error| sky::model_cli_runtime::report_startup_failure("open_run_root", &error))?;
    let inputs = model_cli_input::load(
        &root,
        "config.json",
        "request.json",
        &validated.draft.budgets,
        &policy.budgets,
    )
    .map_err(|error| {
        sky::model_cli_runtime::report_startup_failure("load_route_and_request", error)
    })?;
    Ok((project, contract_text, policy, inputs))
}

pub fn run(opts: &Opts) -> i32 {
    let run = match opts.one("run") {
        Some(path) => PathBuf::from(path),
        None => {
            eprintln!("__model-worker requires --run");
            return 2;
        }
    };
    let (project, contract, policy, inputs) = match prepare(&run) {
        Ok(value) => value,
        Err(error) => return print_output(startup_outcome(error), 0, false, 2),
    };
    let state = run.join("state");
    let output = if let Some(digest) = opts.one("import-sha256") {
        let patch = match sky::native_fs::Root::open(&run)
            .and_then(|r| r.read("AGENT-PATCH.json", 4 << 20))
        {
            Ok(Some(patch)) if patch.sha256 == digest => patch,
            _ => return print_output(startup_outcome("AGY_PATCH_CHANGED"), 0, false, 2),
        };
        sky::model_cli_runtime::verify_import(&project, &contract, &policy, &state, &patch.bytes)
    } else {
        sky::model_cli_runtime::run(&project, &contract, &policy, inputs, &state)
    };
    match output {
        Ok(result) => {
            let code = if result.outcome.error.is_some() { 1 } else { 0 };
            print_output(result.outcome, result.tools_used, result.terminal, code)
        }
        Err(error) => print_output(startup_outcome(error), 0, false, 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_len_matches_the_json_writer() {
        let value = obj(vec![
            ("text", s("unicode 😀 escapes \"\\\"\n\u{0001}")),
            (
                "nested",
                JsonValue::Array(vec![
                    JsonValue::Null,
                    JsonValue::Bool(false),
                    JsonValue::Number("123".into()),
                ]),
            ),
        ]);
        assert_eq!(json_encoded_len(&value), sky::json::stringify(&value).len());
    }

    #[test]
    fn worker_output_uses_the_core_byte_cap() {
        let small = startup_outcome("INVALID_INPUT");
        assert!(encode_limited(small, 0, false).is_ok());
        let large = startup_outcome(&"x".repeat(WORKER_OUTPUT_LIMIT));
        assert!(encode_limited(large, 0, false).is_err());
    }

    #[test]
    fn prepare_errors_are_sanitized_before_stdout() {
        let missing =
            std::env::temp_dir().join(format!("sky-rs-worker-missing-{}", std::process::id()));
        let error = match prepare(&missing) {
            Ok(_) => panic!("missing run unexpectedly prepared"),
            Err(error) => error,
        };
        assert_eq!(error, sky::model_cli_runtime::INVALID_INPUT);
    }
}
