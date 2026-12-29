// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;
use super::{acceptance::*, finish::*, inputs::*, preflight::*, process::*, usage::*};

#[test]
fn failed_responses_retain_inconsistent_cache_evidence_once() {
    let temp = util::TempDir::new().unwrap();
    let row = r#"{"event":"responses_usage","request":1,"status":502,"input_tokens":100,"output_tokens":5,"cached_input_tokens":null,"inconsistent_cache":true,"usage_evidence":"reported"}"#;
    fs::write(temp.path().join("events.jsonl"), format!("{row}\n{row}\n")).unwrap();
    let recovered = run_usage(temp.path(), &JsonValue::Null, 1);
    assert_eq!(recovered.get("inconsistent_cache_attempts"), Some(&n(1)));
    assert_eq!(recovered.get("input_tokens"), Some(&n(100)));
    assert_eq!(recovered.get("cached_input_tokens"), Some(&JsonValue::Null));
}

#[test]
fn missing_final_json_recovers_receipts_once_and_keeps_unfinished_usage_unknown() {
    let temp = util::TempDir::new().unwrap();
    let log = temp.path().join("events.jsonl");
    let usage = r#"{"event":"responses_usage","request":1,"input_tokens":1200,"output_tokens":10,"cached_input_tokens":512,"cache_write_tokens":256,"cache_write_30m_tokens":256,"cache_write_12h_tokens":0,"reasoning_tokens":8,"usage_evidence":"reported"}"#;
    fs::write(
        &log,
        format!("{usage}\n{usage}\n{{\"event\":\"responses_prefix\",\"request\":2}}\n"),
    )
    .unwrap();
    let got = run_usage(temp.path(), &JsonValue::Null, 0);
    let known = got.get("known_tokens").unwrap();
    assert_eq!(got.get("observed_attempts"), Some(&n(2)));
    assert_eq!(got.get("input_tokens"), Some(&JsonValue::Null));
    assert_eq!(known.get("input_tokens"), Some(&n(1200)));
    assert_eq!(known.get("cache_write_30m_tokens"), Some(&n(256)));
    assert_eq!(known.get("cache_write_12h_tokens"), Some(&n(0)));
    assert_eq!(known.get("reasoning_tokens"), Some(&n(8)));
    assert_eq!(got.get("unknown_usage_attempts"), Some(&n(1)));
    let direct =
        util::parse_json(r#"{"turns":[{"usage":{"input_tokens":1234,"output_tokens":10}}]}"#)
            .unwrap();
    fs::write(&log, format!("{usage}\n")).unwrap();
    assert_eq!(
        run_usage(temp.path(), &direct, 1).get("input_tokens"),
        Some(&n(1234))
    );
    fs::write(
        &log,
        "{\"event\":\"model_response\",\"usage\":{\"input_tokens\":20,\"output_tokens\":5}}\n",
    )
    .unwrap();
    assert_eq!(
        run_usage(temp.path(), &JsonValue::Null, 2)
            .get("known_tokens")
            .unwrap()
            .get("input_tokens"),
        Some(&n(20))
    );
}

#[test]
fn handoff_requires_an_acknowledged_matching_terminal_call() {
    let valid = r#"{"turns":[{"tool_calls":[{"id":"t","name":"code_task","arguments":{"action":"request_context","text":"Which price?"}}],"tool_results":[{"id":"t","ok":true,"text":"Which price?","status":"needs_context"}]}]}"#;
    assert_eq!(
        accepted_handoff(&util::parse_json(valid).unwrap()),
        Some(("NEEDS_CONTEXT", "Which price?"))
    );
    for (old, new) in [
        ("\"ok\":true", "\"ok\":false"),
        ("\"status\":\"needs_context\"", "\"status\":\"blocked\""),
        ("\"action\":\"request_context\"", "\"action\":\"status\""),
        (
            "\"ok\":true,\"text\":\"Which price?\"",
            "\"ok\":true,\"text\":\"other text\"",
        ),
        ("\"id\":\"t\",\"ok\"", "\"id\":\"other\",\"ok\""),
    ] {
        assert_eq!(
            accepted_handoff(&util::parse_json(&valid.replace(old, new)).unwrap()),
            None
        );
    }
}

#[test]
fn failure_next_step_guides_terminal_and_budget_failures_without_leaking_output() {
    for code in [
        "CHECK_BACKEND_FAILED",
        sky::model_loop::NO_VERIFY_PROGRESS,
        sky::model_loop::NATIVE_SUBPROCESS_DENIED,
        sky::model_loop::SESSION_TERMINAL,
        "TURN_BUDGET_EXCEEDED",
        "TOOL_BUDGET_EXCEEDED",
    ] {
        let hint = recovery_hint(code, &JsonValue::Null)
            .unwrap_or_else(|| panic!("missing hint for {code}"));
        assert!(!hint.trim().is_empty());
    }
    assert_eq!(recovery_hint("UNKNOWN_ERROR", &JsonValue::Null), None);
}

#[test]
fn a_disappeared_configured_python_is_reported_by_path() {
    let temp = util::TempDir::new().unwrap();
    let runtime = temp.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    let python = temp.path().join("chosen-python");
    fs::write(&python, b"fixture").unwrap();
    util::set_mode(&python, 0o700).unwrap();
    fs::write(
        runtime.join("python.path"),
        format!("{}\n", python.display()),
    )
    .unwrap();
    assert_eq!(
        configured_python(temp.path()).unwrap().as_ref(),
        Some(&python)
    );
    fs::remove_file(&python).unwrap();
    assert!(
        configured_python(temp.path())
            .unwrap_err()
            .contains(python.to_str().unwrap())
    );
}

#[cfg(target_os = "macos")]
#[test]
fn native_python_probe_checks_the_configured_path_before_resolving_symlinks() {
    let temp = util::TempDir::new().unwrap();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let python = bin.join("python3");
    std::os::unix::fs::symlink("/usr/bin/true", &python).unwrap();
    let rows = [sky::sealed::PolicyRow {
        id: "check".into(),
        cwd: ".".into(),
        timeout: 1,
        argv: vec!["python3".into()],
    }];
    let unavailable = || {
        sky::command_spec::missing_check_executable(&rows, Some(&python))
            .unwrap()
            .is_some()
    };
    assert!(!unavailable());
    fs::write(temp.path().join("pyvenv.cfg"), b"").unwrap();
    assert!(unavailable());
}

#[test]
fn stale_python_does_not_block_unrelated_checks() {
    let temp = util::TempDir::new().unwrap();
    let runtime = temp.path().join("runtime");
    fs::create_dir(&runtime).unwrap();
    fs::write(
        runtime.join("python.path"),
        temp.path().join("missing-python").to_str().unwrap(),
    )
    .unwrap();
    let mut checks = vec![
        vec![
            "sky-file-check".into(),
            "markdown".into(),
            "report.md".into(),
        ],
        vec!["test".into(), "-s".into(), "python3".into()],
    ];
    assert_eq!(python_for_checks(temp.path(), &checks), Ok(None));
    checks.push(vec!["python3".into(), "-B".into(), "validate.py".into()]);
    assert!(python_for_checks(temp.path(), &checks).is_err());
}

#[test]
fn host_checks_require_python_shape() {
    let ok = vec![
        "python3".into(),
        "-I".into(),
        "-B".into(),
        "-c".into(),
        "print(1)".into(),
    ];
    assert_eq!(host_check_supported(&ok).is_ok(), !cfg!(windows));
    let bad = vec!["cargo".into(), "test".into()];
    assert!(host_check_supported(&bad).is_err());
    let extra = vec![
        "python3".into(),
        "-I".into(),
        "-c".into(),
        "print(1)".into(),
        "x".into(),
    ];
    assert!(host_check_supported(&extra).is_err());
}

#[test]
fn check_timeout_detection_follows_latest_matching_verify_result() {
    let response = util::parse_json(
            r#"{"turns":[{"tool_calls":[{"id":"v1","name":"code_verify"}],"tool_results":[{"id":"v1","ok":true,"checks":[{"id":"acceptance","passed":false,"command":{"timed_out":true}}]}]}]}"#,
        )
        .unwrap();
    assert_eq!(
        timed_out_checks(&response, &["acceptance".to_string()]),
        vec!["acceptance".to_string()]
    );
    assert!(timed_out_checks(&response, &["other".to_string()]).is_empty());
}

#[test]
fn last_failed_check_uses_live_completion_past_the_terminal_turn() {
    let ids = vec!["first".to_string(), "second".to_string()];
    let response = util::parse_json(r#"{"error":"CONTEXT_LIMIT","turns":[{"tool_calls":[{"id":"v","name":"code_verify"}],"tool_results":[{"id":"v","ok":true,"checks":[{"id":"first","passed":false,"command":{"exit_code":1,"stderr":"private"}}]}]}]}"#).unwrap();
    let fallback = FailedChecks::new(&ids).last(&response).unwrap();
    assert_eq!(fallback, obj(vec![("id", s("first")), ("exit_code", n(1))]));

    let temp = util::TempDir::new().unwrap();
    let log = temp.path().join("stderr.log");
    fs::write(
        &log,
        concat!(
            "{\"event\":\"check_done\",\"id\":\"first\",\"exit_code\":1}\n",
            "{\"event\":\"check_done\",\"id\":\"second\",\"exit_code\":127}\n",
            "{\"event\":\"check_done\",\"id\":\"first\",\"exit_code\":0}\n",
            "{\"event\":\"check_done\",\"id\":\"undeclared\",\"exit_code\":2}\n",
        ),
    )
    .unwrap();
    let mut live = FailedChecks::new(&ids);
    worker_observations(&log, Some("CONTEXT_LIMIT"), |event| {
        live.observe_live(event)
    });
    assert_eq!(
        live.last(&response),
        Some(obj(vec![("id", s("second")), ("exit_code", n(127))]))
    );

    let mut corrected = FailedChecks::new(&ids);
    worker_observations(&log, Some("CONTEXT_LIMIT"), |event| {
        corrected.observe_live(event)
    });
    corrected.observe_live(
        &util::parse_json(r#"{"event":"check_done","id":"second","exit_code":0}"#).unwrap(),
    );
    assert_eq!(corrected.last(&response), None);
}

#[test]
fn last_failed_check_from_turns_requires_a_matching_verify_and_clears_after_success() {
    let ids = vec!["acceptance".to_string()];
    let response = util::parse_json(r#"{"error":"SESSION_TERMINAL","turns":[
            {"tool_calls":[{"id":"v1","name":"code_verify"}],"tool_results":[{"id":"v1","ok":true,"checks":[{"id":"acceptance","passed":false,"command":{"exit_code":127}}]}]},
            {"tool_calls":[{"id":"v2","name":"code_verify"}],"tool_results":[{"id":"v2","ok":true,"checks":[{"id":"acceptance","passed":true,"command":{"exit_code":0}}]}]},
            {"tool_calls":[{"id":"v3","name":"code_verify"}],"tool_results":[{"id":"unmatched","ok":true,"checks":[{"id":"acceptance","passed":false,"command":{"exit_code":1}}]}]}
        ]}"#).unwrap();
    assert_eq!(FailedChecks::new(&ids).last(&response), None);
}

#[test]
fn bounded_edit_goal_requests_a_focused_batched_change() {
    let mut goal = "base".to_string();
    append_edit_limits(&mut goal, None);
    assert_eq!(goal, "base");
    append_edit_limits(&mut goal, Some(1));
    assert!(goal.contains("Change at most 1 file in write_scope"));
    assert!(goal.ends_with("batch that edit with code_verify(complete:true) in the same turn. Do not inspect unrelated files. Keep reasoning brief."));
    let mut two = "base".to_string();
    append_edit_limits(&mut two, Some(2));
    assert!(two.contains("Change at most 2 files in write_scope"));
}

#[test]
fn scoped_batch_guidance_applies_only_to_small_scoped_jobs_without_edit_limit() {
    let mut g1 = "base".to_string();
    append_scoped_batch_guidance(&mut g1, true, 1, None);
    assert!(g1.ends_with("code_verify(complete:true) in the same turn."));

    let mut g_unscoped = "base".to_string();
    append_scoped_batch_guidance(&mut g_unscoped, false, 1, None);
    assert_eq!(g_unscoped, "base");

    let mut g_limited = "base".to_string();
    append_scoped_batch_guidance(&mut g_limited, true, 1, Some(1));
    assert_eq!(g_limited, "base");

    let mut g_wide = "base".to_string();
    append_scoped_batch_guidance(&mut g_wide, true, 3, None);
    assert_eq!(g_wide, "base");
}

#[test]
fn changed_file_count_tracks_only_differing_writable_snapshots() {
    let temp = util::TempDir::new().unwrap();
    let project = temp.path();
    fs::write(project.join("a.txt"), "old a").unwrap();
    fs::write(project.join("b.txt"), "old b").unwrap();
    fs::write(project.join("readonly.txt"), "old r").unwrap();
    let names = vec!["a.txt".into(), "b.txt".into(), "readonly.txt".into()];
    let selected = selection::select(project, Some(&names)).unwrap();
    let writable = vec!["a.txt".into(), "b.txt".into()];
    let mut snaps = selected.files.clone();
    assert_eq!(changed_file_count(&selected, &writable, &snaps), 0);
    snaps.get_mut("readonly.txt").unwrap().sha256 = "changed".into();
    assert_eq!(changed_file_count(&selected, &writable, &snaps), 0);
    snaps.get_mut("a.txt").unwrap().sha256 = "changed".into();
    assert_eq!(changed_file_count(&selected, &writable, &snaps), 1);
    snaps.get_mut("b.txt").unwrap().sha256 = "changed".into();
    assert_eq!(changed_file_count(&selected, &writable, &snaps), 2);
}

#[test]
fn check_timeout_range_is_validated_upfront() {
    let mut opts = Opts::default();
    opts.values.insert("check-timeout".into(), vec!["0".into()]);
    assert_eq!(
        parse_check_timeout(&opts).unwrap_err(),
        "--check-timeout must be in 1..120"
    );
    opts.values
        .insert("check-timeout".into(), vec!["120".into()]);
    assert_eq!(parse_check_timeout(&opts).unwrap(), 120);
}

#[test]
fn preflight_preserves_cancellation_before_and_during_lookup() {
    use std::sync::atomic::Ordering;
    let temp = util::TempDir::new().unwrap();
    let root = temp.path();
    let external = root.join("external-cancel");
    let later = Instant::now() + Duration::from_secs(5);
    let expired =
        cancellable_preflight::<()>(root, None, Instant::now(), |_| panic!("probe was called"));
    assert_eq!(expired.unwrap_err(), "DEADLINE_EXCEEDED");
    fs::write(&external, b"1").unwrap();
    let before =
        cancellable_preflight::<()>(root, Some(&external), later, |_| panic!("probe was called"));
    assert_eq!(before.unwrap_err(), "CANCELLED");
    let during = cancellable_preflight(root, None, later, |cancel| {
        fs::write(root.join("cancel"), b"1").unwrap();
        while !cancel.load(Ordering::Acquire) && Instant::now() < later {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(cancel.load(Ordering::Acquire));
        Ok("missing")
    });
    assert_eq!(during.unwrap_err(), "CANCELLED");
    let usage = before_worker_usage();
    assert_eq!(
        usage.get("state").and_then(JsonValue::as_str),
        Some("complete")
    );
    for field in [
        "observed_attempts",
        "input_tokens",
        "output_tokens",
        "cached_input_tokens",
    ] {
        assert_eq!(usage.get(field).and_then(JsonValue::as_u64), Some(0));
    }
}

#[test]
fn generated_run_ids_match_the_python_shape() {
    let id = new_run_id().unwrap();
    assert_eq!(id.len(), 36);
    assert!(id.starts_with("run-"));
    assert!(
        id.as_bytes()[4..]
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
    );
}

#[test]
fn terminal_failure_writes_result_and_run_done() {
    let temp = util::TempDir::new().unwrap();
    let run = temp.path().join("run-0123456789abcdef0123456789abcdef");
    fs::create_dir(&run).unwrap();
    let trace = run.join("events.jsonl");
    fs::write(&trace, b"").unwrap();
    let config = config::parse_text(
            r#"{"base_url":"http://127.0.0.1:1/v1","model":"fixture","api_key_env":"SKY_TEST_KEY","max_output_tokens":1000,"reasoning_effort":"high"}"#,
        )
        .unwrap();

    let result = terminal_failure_result(
        &run,
        &config,
        "host",
        None,
        Instant::now(),
        "PARENT_FEEDBACK_INTEGRITY",
    );
    write_terminal_failure(&run, &trace, &result, false).unwrap();

    let result = util::read_json(&run.join("RESULT.json"), 8192).unwrap();
    assert_eq!(result.get("ok"), Some(&JsonValue::Bool(false)));
    assert_eq!(
        result.get("error").and_then(JsonValue::as_str),
        Some("PARENT_FEEDBACK_INTEGRITY")
    );
    assert_eq!(
        result.get("error_code").and_then(JsonValue::as_str),
        Some("PARENT_FEEDBACK_INTEGRITY")
    );
    assert_eq!(
        result.get("status").and_then(JsonValue::as_str),
        Some("FAILED")
    );
    let events = fs::read_to_string(&trace).unwrap();
    let done = events.lines().last().unwrap();
    assert!(done.contains(r#""event":"run_done""#), "{done}");
    assert!(done.contains(r#""status":"FAILED""#), "{done}");
}

#[test]
fn task_stdin_decode_checks_bytes_before_utf8_and_preserves_whitespace() {
    let mut too_long = vec![b'x'; 4001];
    too_long[4000] = 0xff;
    assert_eq!(
        decode_task_stdin(&too_long).unwrap_err(),
        "Task input exceeds 4000 UTF-8 bytes"
    );
    assert_eq!(
        decode_task_stdin(&[0xff]).unwrap_err(),
        "Task input must be valid UTF-8"
    );
    assert_eq!(
        decode_task_stdin("  task \n".as_bytes()).unwrap(),
        "  task \n"
    );
}

fn verification_response(checks: &str) -> JsonValue {
    let text = concat!(
        r#"{"error":null,"turns":[{"error":null,"#,
        r#""tool_calls":[{"id":"v","name":"code_verify","arguments":{"complete":true}}],"#,
        r#""tool_results":[{"id":"v","ok":true,"revision":"rev","checks":CHECKS}]}]}"#
    )
    .replace("CHECKS", checks);
    util::parse_json(&text).unwrap()
}

#[test]
fn submission_failure_requires_a_matched_failure_before_the_latest_complete_verify() {
    let mixed = util::parse_json(
        r#"{"turns":[{"tool_calls":[
            {"id":"edit","name":"code_change"},
            {"id":"verify","name":"code_verify","arguments":{"complete":true}}
        ],"tool_results":[
            {"id":"edit","ok":false},
            {"id":"verify","ok":true}
        ]}]}"#,
    )
    .unwrap();
    assert!(failed_submission_tool(&mixed));

    let later_clean_verify = util::parse_json(
        r#"{"turns":[
            {"tool_calls":[{"id":"edit","name":"code_change"},{"id":"verify1","name":"code_verify","arguments":{"complete":true}}],
             "tool_results":[{"id":"edit","ok":false},{"id":"verify1","ok":true}]},
            {"tool_calls":[{"id":"verify2","name":"code_verify","arguments":{"complete":true}}],
             "tool_results":[{"id":"verify2","ok":true}]}
        ]}"#,
    )
    .unwrap();
    assert!(!failed_submission_tool(&later_clean_verify));

    let mismatched_ids = util::parse_json(
        r#"{"turns":[{"tool_calls":[
            {"id":"edit","name":"code_change"},
            {"id":"verify","name":"code_verify","arguments":{"complete":true}}
        ],"tool_results":[
            {"id":"other","ok":false},
            {"id":"verify","ok":true}
        ]}]}"#,
    )
    .unwrap();
    assert!(!failed_submission_tool(&mismatched_ids));
}

#[test]
fn acceptance_validation_requires_a_complete_passing_final_verify() {
    let ids = vec!["acceptance".to_string()];
    let valid = verification_response(r#"[{"id":"acceptance","passed":true,"revision":"rev"}]"#);
    let verification = completed_verification(&valid, &ids).unwrap();
    assert!(verification_matches_receipt(verification, "rev"));

    let failed = verification_response(r#"[{"id":"acceptance","passed":false,"revision":"rev"}]"#);
    assert!(completed_verification(&failed, &ids).is_none());
    let wrong_ids = verification_response(concat!(
        r#"[{"id":"acceptance","passed":true,"revision":"rev"},"#,
        r#"{"id":"extra","passed":true,"revision":"rev"}]"#
    ));
    assert!(completed_verification(&wrong_ids, &ids).is_none());
    let mut top_level_error = valid.clone();
    util::set_field(&mut top_level_error, "error", s("TOOL_FAILED"));
    assert!(completed_verification(&top_level_error, &ids).is_none());
}

#[test]
fn receipt_revision_must_match_every_acceptance_check() {
    let ids = vec!["acceptance".to_string()];
    let response =
        verification_response(r#"[{"id":"acceptance","passed":true,"revision":"older"}]"#);
    let verification = completed_verification(&response, &ids).unwrap();
    assert!(!verification_matches_receipt(verification, "rev"));
}

#[test]
fn backend_failure_is_read_from_the_last_tool_results() {
    let response = util::parse_json(
        r#"{"turns":[{"tool_results":[{"ok":false,"code":"CHECK_BACKEND_FAILED"}]}]}"#,
    )
    .unwrap();
    assert!(check_backend_failed(&response));
    let response =
        util::parse_json(r#"{"turns":[{"tool_results":[{"ok":false,"code":"CHECK_FAILED"}]}]}"#)
            .unwrap();
    assert!(!check_backend_failed(&response));
}

#[test]
fn inconsistent_cache_is_not_an_exact_counter() {
    let response = util::parse_json(r#"{"turns":[{"usage":{"prompt_tokens":40,"completion_tokens":12,"cached_input_tokens":75}},{"usage":{"prompt_tokens":40,"completion_tokens":12,"prompt_tokens_details":{"cached_tokens":40}}}]}"#).unwrap();
    let usage = worker_usage(&response, 2);
    assert_eq!(usage.get("cached_input_tokens"), Some(&JsonValue::Null));
    assert_eq!(usage.get("input_tokens").unwrap().as_u64(), Some(80));
    assert_eq!(
        usage.get("inconsistent_cache_attempts").unwrap().as_u64(),
        Some(1)
    );
    assert_eq!(
        usage
            .get("known_tokens")
            .unwrap()
            .get("cached_input_tokens")
            .unwrap()
            .as_u64(),
        Some(40)
    );
}

#[test]
fn worker_usage_keeps_cache_alias_and_mixed_provenance() {
    let response = util::parse_json(r#"{"turns":[{"usage":{"prompt_tokens":100,"completion_tokens":20,"prompt_cache_hit_tokens":42,"prompt_cache_miss_tokens":58}},{"usage":{"prompt_tokens":100,"completion_tokens":20,"estimated":true,"prompt_tokens_details":{"cached_tokens":42}}}]}"#).unwrap();
    let usage = worker_usage(&response, 2);
    for (key, n) in [
        ("cached_input_tokens", 84),
        ("estimated_attempts", 1),
        ("reported_attempts", 1),
    ] {
        assert_eq!(usage.get(key).unwrap().as_u64(), Some(n));
    }
    assert_eq!(usage.get("state").unwrap().as_str(), Some("complete"));
    assert_eq!(usage.get("usage_evidence").unwrap().as_str(), Some("mixed"));
}

#[test]
fn worker_usage_preserves_unknown_origin_even_with_complete_counts() {
    let response = util::parse_json(
        r#"{"turns":[{"usage":{"prompt_tokens":3,"completion_tokens":2}},
            {"usage":{"prompt_tokens":3,"completion_tokens":2,"usage_evidence":"unrecognized"}}]}"#,
    )
    .unwrap();
    let usage = worker_usage(&response, 2);
    assert_eq!(usage.get("state").unwrap().as_str(), Some("complete"));
    assert_eq!(
        usage.get("usage_evidence").unwrap().as_str(),
        Some("unknown")
    );
    assert_eq!(
        usage.get("unknown_usage_attempts").unwrap().as_u64(),
        Some(1)
    );
}

#[test]
fn worker_usage_exposes_a_total_only_when_that_counter_covers_all_attempts() {
    for missing in [
        "prompt_tokens",
        "completion_tokens",
        "prompt_cache_hit_tokens",
    ] {
        let full = util::parse_json(
            r#"{"prompt_tokens":100,"completion_tokens":20,"prompt_cache_hit_tokens":13}"#,
        )
        .unwrap();
        let JsonValue::Object(mut partial) = full.clone() else {
            unreachable!()
        };
        partial.retain(|(field, _)| field != missing);
        let turns = vec![full.clone(), full, JsonValue::Object(partial)]
            .into_iter()
            .map(|usage| obj(vec![("usage", usage)]))
            .collect();
        let receipt = worker_usage(&obj(vec![("turns", JsonValue::Array(turns))]), 3);
        for (provider_field, counter, sum) in [
            ("prompt_tokens", "input_tokens", 300),
            ("completion_tokens", "output_tokens", 60),
            ("prompt_cache_hit_tokens", "cached_input_tokens", 39),
        ] {
            assert_eq!(
                receipt.get(counter).unwrap().as_u64(),
                (missing != provider_field).then_some(sum)
            );
            let known = if provider_field == missing {
                sum * 2 / 3
            } else {
                sum
            };
            assert_eq!(
                receipt
                    .get("known_tokens")
                    .unwrap()
                    .get(counter)
                    .unwrap()
                    .as_u64(),
                Some(known)
            );
        }
    }
}

#[test]
fn worker_usage_counts_route_attempts_and_omits_unmeasured_known_tokens() {
    let response =
        util::parse_json(r#"{"turns":[{"usage":{"prompt_tokens":10,"completion_tokens":20}}]}"#)
            .unwrap();
    let usage = worker_usage(&response, 2);
    assert_eq!(
        usage.get("observed_attempts").and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        usage.get("state").and_then(JsonValue::as_str),
        Some("partial")
    );
    assert_eq!(usage.get("input_tokens"), Some(&JsonValue::Null));
    let known = usage.get("known_tokens").unwrap();
    assert_eq!(
        known.get("input_tokens").and_then(JsonValue::as_u64),
        Some(10)
    );
    assert_eq!(
        known.get("output_tokens").and_then(JsonValue::as_u64),
        Some(20)
    );
    assert!(known.get("cached_input_tokens").is_none());
}

#[test]
fn protocol_diagnostic_keeps_utf8_code_without_accepting_arbitrary_digits() {
    let temp = super::util::TempDir::new().unwrap();
    let path = temp.path().join("worker.stderr");
    for reason in ["INVALID_UTF8", "CANARY_1234", "raw upstream text"] {
        fs::write(
            &path,
            format!(
                r#"{{"event":"model_protocol_failure","stage":"sse_decode","reason":"{reason}"}}"#
            ),
        )
        .unwrap();
        let (_, telemetry) = worker_observations(&path, Some("PROTOCOL_ERROR"), |_| {});
        let observed = telemetry
            .get("diagnostic")
            .and_then(|d| d.get("reason"))
            .and_then(JsonValue::as_str);
        assert_eq!(observed, (reason == "INVALID_UTF8").then_some(reason));
    }
}

#[test]
fn http_diagnostic_records_only_valid_numeric_status() {
    let temp = super::util::TempDir::new().unwrap();
    let path = temp.path().join("worker.stderr");
    for (status, error) in [
        (401, "MODEL_AUTH_ERROR"),
        (429, "MODEL_RATE_LIMITED"),
        (502, "MODEL_PROVIDER_UNAVAILABLE"),
        (504, "MODEL_PROVIDER_UNAVAILABLE"),
        (404, "MODEL_HTTP_ERROR"),
        (413, "MODEL_HTTP_ERROR"),
        (422, "MODEL_HTTP_ERROR"),
        (503, "MODEL_PROVIDER_UNAVAILABLE"),
    ] {
        fs::write(
            &path,
            format!(r#"{{"event":"model_http_status","status":{status},"body":"private"}}"#),
        )
        .unwrap();
        let (_, telemetry) = worker_observations(&path, Some(error), |_| {});
        assert_eq!(
            telemetry.get("diagnostic"),
            Some(&obj(vec![("http_status", n(status))]))
        );
    }
}

#[test]
fn reasoning_effort_receipts_preserve_omission_and_explicit_values() {
    let temp = util::TempDir::new().unwrap();
    let log = temp.path().join("stderr.log");
    fs::write(&log, concat!(
            "{\"event\":\"reasoning_route\",\"requested_effort\":\"none\",\"effective_effort\":null}\n",
            "{\"event\":\"reasoning_route\",\"effective_effort\":\"none\"}\n",
            "{\"event\":\"reasoning_route\",\"effective_effort\":\"high\"}\n",
            "{\"event\":\"reasoning_route\",\"effective_effort\":\"high\"}\n",
            "{\"event\":\"reasoning_route\"}\n",
            "{\"event\":\"reasoning_route\",\"effective_effort\":\"unexpected\"}\n",
        )).unwrap();
    let (attempts, telemetry) = worker_observations(&log, None, |_| {});
    assert_eq!(attempts, 6);
    assert_eq!(
        telemetry.get("reasoning_request_fields"),
        Some(&obj(vec![
            ("included", obj(vec![("high", n(2)), ("none", n(1))])),
            ("omitted", n(1)),
            ("unknown", n(2)),
        ]))
    );
    fs::write(&log, "").unwrap();
    assert!(
        worker_observations(&log, None, |_| {})
            .1
            .get("reasoning_request_fields")
            .is_none()
    );
}

#[test]
fn worker_observations_read_reasoning_routes_and_context_diagnostics() {
    let temp = util::TempDir::new().unwrap();
    let path = temp.path().join("stderr.log");
    std::fs::write(
        &path,
        concat!(
            "{\"event\":\"reasoning_route\",\"request_bytes\":100}\n",
            "noise\n",
            "{\"event\":\"reasoning_route\",\"request_bytes\":250}\n",
            "{\"event\":\"reasoning_route\",\"request_bytes\":0}\n",
            "{\"event\":\"context_limit\",\"stage\":\"append_tool_history\",",
            "\"limit_bytes\":192000,\"history_bytes\":1000}\n"
        ),
    )
    .unwrap();
    let (attempts, telemetry) = worker_observations(&path, Some("CONTEXT_LIMIT"), |_| {});
    assert_eq!(attempts, 3);
    assert_eq!(
        telemetry.get("request_bytes").and_then(JsonValue::as_u64),
        Some(350)
    );
    assert_eq!(
        telemetry
            .get("peak_request_bytes")
            .and_then(JsonValue::as_u64),
        Some(250)
    );
    assert_eq!(
        telemetry
            .get("measured_requests")
            .and_then(JsonValue::as_u64),
        Some(2)
    );
    let diagnostic = telemetry.get("diagnostic").unwrap();
    assert_eq!(
        diagnostic.get("history_bytes").and_then(JsonValue::as_u64),
        Some(1000)
    );
}

#[cfg(unix)]
#[test]
fn cancel_marker_requires_existing_ordinary_single_link_file() {
    use std::os::unix::fs::symlink;

    let temp = util::TempDir::new().unwrap();
    let cancel = temp.path().join("cancel");
    assert!(!write_cancel_marker(&cancel));
    assert!(!cancel.exists());

    std::fs::write(&cancel, b"0").unwrap();
    assert!(write_cancel_marker(&cancel));
    assert_eq!(std::fs::read(&cancel).unwrap(), b"1");

    let hardlinked = temp.path().join("hardlinked");
    std::fs::hard_link(&cancel, &hardlinked).unwrap();
    assert!(!write_cancel_marker(&cancel));
    std::fs::remove_file(&hardlinked).unwrap();

    std::fs::write(&cancel, b"0").unwrap();
    let linked = temp.path().join("linked");
    symlink(&cancel, &linked).unwrap();
    assert!(!write_cancel_marker(&linked));
    assert_eq!(std::fs::read(&cancel).unwrap(), b"0");
}
