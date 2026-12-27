// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::time::{Duration, Instant};

#[test]
fn compact_view_keeps_evidence_and_unabridged_failure_details() {
    let value = parse_json(r#"{"state":"SUCCEEDED","checks":[],"verified_artifact":{"untrusted_content":"ok"},"usage":{"cached_input_tokens":0},"evidence_directory":"job"}"#).unwrap();
    let reply = ReplyView::Receipt.render(&value);
    let visible = parse_json(
        reply.get("content").unwrap().as_array().unwrap()[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        visible.get("verified_artifact"),
        value.get("verified_artifact")
    );
    assert_eq!(
        visible.get("evidence_directory"),
        value.get("evidence_directory")
    );
    assert_eq!(visible.get("checks"), value.get("checks"));
    assert!(visible.get("usage").is_none());
    assert!(reply.get("_meta").is_none());
    assert_eq!(ReplyView::Full.render(&value), tool_value(&value));
    let failed = parse_json(r#"{"state":"FAILED","error":"missing input","usage":{}}"#).unwrap();
    assert_eq!(ReplyView::Receipt.render(&failed), tool_value(&failed));
    let policy = parse_json(r#"{"config_sha256":"pin","allow_apply":false,"write":["out"],"check_inputs":[{"path":"test","sha256":"required"}]}"#).unwrap();
    let reply = ReplyView::Policy.render(&policy);
    let visible = parse_json(
        reply.get("content").unwrap().as_array().unwrap()[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap(),
    )
    .unwrap();
    for field in ["allow_apply", "write", "check_inputs"] {
        assert_eq!(visible.get(field), policy.get(field));
    }
    assert!(visible.get("config_sha256").is_none());
    assert!(reply.get("_meta").is_none());
}

#[test]
fn native_catalog_preserves_tool_order_and_schemas_for_declared_clients() {
    let codex = tools_list_json();
    let other = tools_for_client(ClientGuide::Native);
    assert!(stringify(&codex).contains("functions.exec"));
    assert!(!stringify(&other).contains("functions.exec"));
    let a = codex.get("tools").unwrap().as_array().unwrap();
    let b = other.get("tools").unwrap().as_array().unwrap();
    assert_eq!(a.len(), b.len());
    for (lhs, rhs) in a.iter().zip(b) {
        assert_eq!(lhs.get("name"), rhs.get("name"));
        assert_eq!(lhs.get("inputSchema"), rhs.get("inputSchema"));
    }
    for (name, codex) in [
        ("pi", false),
        ("omp", false),
        ("hermes-agent", false),
        ("hermes-codex", false),
        ("@openai/codex", true),
        ("dsh", false),
        ("OpenCode", false),
        ("command-code", false),
        ("codex-mcp-client", true),
        ("codex_cli_rs", true),
    ] {
        let client = object(vec![(
            "clientInfo",
            object(vec![("name", JsonValue::String(name.into()))]),
        )]);
        assert_eq!(
            ClientGuide::from_initialize(&client) == ClientGuide::Codex,
            codex
        );
        for forced in [false, true] {
            let mut compact = forced;
            ClientGuide::negotiate(&client, &mut compact);
            assert_eq!(compact, forced || codex);
        }
    }
    let mut compact = false;
    ClientGuide::negotiate(&JsonValue::Null, &mut compact);
    assert!(!compact);
    assert!(ClientGuide::from_initialize(&JsonValue::Null) == ClientGuide::Codex);
}

#[test]
fn tools_list_contains_all_expected_tools() {
    let list = tools_list_json();
    let arr = list.get("tools").and_then(JsonValue::as_array).unwrap();
    let names: Vec<&str> = arr
        .iter()
        .filter_map(|t| t.get("name").and_then(JsonValue::as_str))
        .collect();
    assert_eq!(
        names,
        vec![
            "sky_policy",
            "sky_submit",
            "sky_status",
            "sky_cancel",
            "sky_result",
            "sky_run",
            "sky_run_plan",
        ]
    );
}

#[test]
fn request_id_and_task_validation() {
    assert!(valid_request_id("req-1_abc"));
    assert!(!valid_request_id(""));
    assert!(!valid_request_id("bad id with spaces"));
    assert!(valid_task("Fix bug in calc.py"));
    assert!(!valid_task("   "));
    assert!(valid_task(&"🚀".repeat(1000)));
    assert!(!valid_task(&"🚀".repeat(1001)));
}

#[test]
fn advertised_contract_includes_summary_only_and_exact_submission_properties() {
    let list = tools_list_json();
    let tools = list.get("tools").and_then(JsonValue::as_array).unwrap();
    let by_name = |name| {
        tools
            .iter()
            .find(|tool| tool.get("name").and_then(JsonValue::as_str) == Some(name))
            .unwrap()
    };
    let result_schema = by_name("sky_result").get("inputSchema").unwrap();
    assert!(
        result_schema
            .get("properties")
            .and_then(|p| p.get("summary_only"))
            .is_some()
    );
    assert_eq!(
        result_schema
            .get("additionalProperties")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let run_props = by_name("sky_run")
        .get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(JsonValue::as_object)
        .unwrap();
    assert_eq!(run_props.len(), 3);
    assert!(run_props.iter().any(|(key, _)| key == "summary_only"));
    assert!(run_props.iter().any(|(key, _)| key == "request_id"));
    assert!(run_props.iter().any(|(key, _)| key == "task"));
    let plan_props = by_name("sky_run_plan")
        .get("inputSchema")
        .and_then(|s| s.get("properties"))
        .and_then(JsonValue::as_object)
        .unwrap();
    assert_eq!(plan_props.len(), 3);
    assert!(plan_props.iter().any(|(key, _)| key == "summary_only"));
    assert!(plan_props.iter().any(|(key, _)| key == "steps"));
}

fn temp_dir(label: &str) -> PathBuf {
    let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "sky-mcp-unit-{label}-{}-{}",
        std::process::id(),
        live_log::now_ms()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn worker_binary_cache_checks_a_replaced_executable() {
    let root = temp_dir("worker-binary-cache");
    let binary = root.join("worker");
    let replacement = root.join("new-worker");
    fs::write(&binary, b"original").unwrap();
    assert_eq!(
        worker_binary_sha(&binary).unwrap(),
        sha256::hex(b"original")
    );
    assert_eq!(
        worker_binary_sha(&binary).unwrap(),
        sha256::hex(b"original")
    );
    fs::write(&replacement, b"replaced").unwrap();
    fs::rename(&replacement, &binary).unwrap();
    assert_eq!(
        worker_binary_sha(&binary).unwrap(),
        sha256::hex(b"replaced")
    );
    fs::remove_dir_all(root).unwrap();
}

fn fixture_policy(project: &Path, installation: &Path, raw: JsonValue) -> Policy {
    Policy {
        raw,
        project: project.display().to_string(),
        installation: installation.display().to_string(),
        engine: "host".into(),
        model: None,
        write: vec!["code.py".into()],
        create: vec![],
        checks: vec!["sky-file-check markdown code.py".into()],
        check_timeout: 10,
        max_context_bytes: None,
        max_changed_files: None,
        max_jobs: 1,
        max_parallel: 1,
    }
}

#[cfg(windows)]
#[test]
fn legacy_windows_host_policy_fails_before_job_registration() {
    let root = temp_dir("host-check");
    fs::write(root.join("code.py"), "pass").unwrap();
    let mut policy = fixture_policy(&root, &root, JsonValue::Object(vec![]));
    policy.checks = vec![r#"python3 -I -c "print(1)""#.into()];
    let error = preflight_job(&policy, "Update code.py").unwrap_err();
    assert!(error.contains("External Windows checks require"), "{error}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn invalid_preflight_does_not_create_or_spend_a_job() {
    let root = temp_dir("preflight");
    let project = root.join("project");
    let install = root.join("install");
    let runs = root.join("runs");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&install).unwrap();
    fs::create_dir_all(&runs).unwrap();
    fs::write(project.join("code.py"), "print(1)\n").unwrap();
    let policy = fixture_policy(&project, &install, JsonValue::Object(vec![]));
    preflight_job(&policy, "Update code.py").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(project.join("large.zip"))
        .unwrap()
        .set_len(crate::candidate_delivery::MAX_FILE + 1)
        .unwrap();
    let shared = Arc::new((
        Mutex::new(ServerState {
            launcher: Launcher::Standalone(PathBuf::from("/definitely/missing")),
            policy_path: root.join("policy.json"),
            policy_sha: "unused".into(),
            policy,
            root: runs.clone(),
            jobs: BTreeMap::new(),
            threads: Vec::new(),
            closing: false,
            seq: 0,
        }),
        Condvar::new(),
    ));
    let mut guard = shared.0.lock().unwrap();
    let error = submit_job(&shared, &mut guard, "oversize", "Update code.py").unwrap_err();
    assert!(error.contains("per-file limit"), "{error}");
    assert!(guard.jobs.is_empty());
    assert_eq!(fs::read_dir(&runs).unwrap().count(), 0);
    drop(guard);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn pre_spawn_failure_releases_budget_even_after_restart() {
    let root = temp_dir("spawn-error");
    let project = root.join("project");
    let runs = root.join("runs");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&runs).unwrap();
    fs::write(project.join("code.py"), "pass").unwrap();
    let state = |jobs| {
        Arc::new((
            Mutex::new(ServerState {
                launcher: Launcher::Standalone(root.join("absent-worker")),
                policy_path: root.join("policy.json"),
                policy_sha: "policy".into(),
                policy: fixture_policy(&project, &root, JsonValue::Object(vec![])),
                root: runs.clone(),
                jobs,
                threads: Vec::new(),
                closing: false,
                seq: 0,
            }),
            Condvar::new(),
        ))
    };
    let first = state(BTreeMap::new());
    let run = |server: &Arc<(Mutex<ServerState>, Condvar)>, id| {
        let handle = {
            let mut guard = server.0.lock().unwrap();
            submit_job(server, &mut guard, id, "Edit code.py").unwrap();
            guard.threads.pop().unwrap().1
        };
        handle.join().unwrap();
        let guard = server.0.lock().unwrap();
        let receipt = guard.jobs[id].final_receipt.as_ref().unwrap();
        assert_eq!(
            receipt.get("worker_started").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert!(
            receipt
                .get("error")
                .unwrap()
                .as_str()
                .unwrap()
                .contains("Spawn failed")
        );
    };
    run(&first, "first");
    drop(first);
    let (_lease, saved) = jobs::open(&runs, "policy").unwrap();
    let restarted = state(saved);
    {
        let mut guard = restarted.0.lock().unwrap();
        submit_job(&restarted, &mut guard, "first", "Edit code.py").unwrap();
        assert!(
            guard.threads.is_empty(),
            "replaying a failed request cannot spawn again"
        );
    }
    run(&restarted, "second");
    drop(_lease);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn changed_pinned_acceptance_input_fails_preflight() {
    let root = temp_dir("pins");
    let project = root.join("project");
    let install = root.join("install");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&install).unwrap();
    fs::write(project.join("code.py"), "print(1)\n").unwrap();
    fs::write(project.join("acceptance.py"), "assert True\n").unwrap();
    let raw = parse_json(
            r#"{"scoped_inputs":["acceptance.py","code.py"],"check_inputs":{"acceptance.py":"0000000000000000000000000000000000000000000000000000000000000000"}}"#,
        )
        .unwrap();
    let policy = fixture_policy(&project, &install, raw);
    let error = preflight_job(&policy, "valid").unwrap_err();
    assert!(
        error.contains("Pinned acceptance inputs have changed"),
        "{error}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn framing_and_envelope_validation_reject_malformed_shapes() {
    let mut cursor = io::Cursor::new(b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}\n".to_vec());
    let frame = read_frame(&mut cursor).unwrap().unwrap();
    assert_eq!(frame.bytes.last(), Some(&b'\n'));
    let mut eof = io::Cursor::new(b"{\"jsonrpc\":\"2.0\"}".to_vec());
    assert_ne!(
        read_frame(&mut eof).unwrap().unwrap().bytes.last(),
        Some(&b'\n')
    );
    assert!(
        validate_envelope(parse_json(r#"{"jsonrpc":"2.0","method":"ping","id":true}"#).unwrap())
            .is_err()
    );
    assert!(
        validate_envelope(parse_json(r#"{"jsonrpc":"2.0","method":"ping","params":[]}"#).unwrap())
            .is_err()
    );
    assert!(
        validate_envelope(parse_json(r#"[{"jsonrpc":"2.0","method":"ping","id":1}]"#).unwrap())
            .is_err()
    );
}

#[test]
fn cancellation_classification_prefers_child_status_over_late_cancel_file() {
    let timeout = parse_json(r#"{"ok":false,"status":"TIMEOUT","error":"CHECK_TIMEOUT"}"#).unwrap();
    assert_eq!(classify_state(1, &timeout, true), "FAILED");
    let cancelled = parse_json(r#"{"ok":false,"status":"CANCELLED"}"#).unwrap();
    assert_eq!(classify_state(1, &cancelled, false), "CANCELLED");
    let no_status = parse_json(r#"{"ok":false}"#).unwrap();
    assert_eq!(classify_state(1, &no_status, true), "CANCELLED");
}

#[test]
fn complete_job_adopts_the_worker_authored_receipt() {
    let folder = temp_dir("adopt");
    let worker_receipt = object(vec![
        ("state", JsonValue::String("SUCCEEDED".into())),
        ("exit_code", JsonValue::Number("0".into())),
        ("result", object(vec![("ok", JsonValue::Bool(true))])),
        ("finished_at", JsonValue::Number("1.0".into())),
        ("retries", JsonValue::Number("0".into())),
    ]);
    write_new_control(
        &folder,
        "FINAL.json",
        (stringify(&worker_receipt) + "\n").as_bytes(),
    )
    .unwrap();
    let shared = Arc::new((
        Mutex::new(ServerState {
            launcher: Launcher::Standalone(PathBuf::from("/definitely/missing")),
            policy_path: folder.join("policy.json"),
            policy_sha: "unused".into(),
            policy: fixture_policy(&folder, &folder, JsonValue::Object(vec![])),
            root: folder.clone(),
            jobs: BTreeMap::new(),
            threads: Vec::new(),
            closing: false,
            seq: 0,
        }),
        Condvar::new(),
    ));
    {
        let mut guard = shared.0.lock().unwrap();
        guard.jobs.insert(
            "job".into(),
            JobEntry {
                request_id: "job".into(),
                task: "task".into(),
                folder: folder.clone(),
                status_file: folder.join("status.json"),
                final_receipt: None,
                waiting: None,
                worker_owned: true,
            },
        );
    }
    let server_synthesis = object(vec![
        ("state", JsonValue::String("FAILED".into())),
        ("error", JsonValue::String("server would say this".into())),
    ]);
    complete_job(&shared, "job", &folder, server_synthesis);
    let guard = shared.0.lock().unwrap();
    let receipt = guard.jobs["job"].final_receipt.as_ref().unwrap();
    assert_eq!(
        receipt.get("state").and_then(JsonValue::as_str),
        Some("SUCCEEDED"),
        "the worker-authored receipt wins"
    );
    assert!(receipt.get("error").is_none());
    drop(guard);
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn eof_drain_detaches_started_workers_and_drains_owned_jobs() {
    let root = temp_dir("drain");
    let detached_folder = root.join("detached");
    let owned_folder = root.join("owned");
    fs::create_dir_all(&detached_folder).unwrap();
    fs::create_dir_all(&owned_folder).unwrap();
    let shared = Arc::new((
        Mutex::new(ServerState {
            launcher: Launcher::Standalone(PathBuf::from("/definitely/missing")),
            policy_path: root.join("policy.json"),
            policy_sha: "unused".into(),
            policy: fixture_policy(&root, &root, JsonValue::Object(vec![])),
            root: root.clone(),
            jobs: BTreeMap::new(),
            threads: Vec::new(),
            closing: false,
            seq: 0,
        }),
        Condvar::new(),
    ));
    {
        let mut guard = shared.0.lock().unwrap();
        for (id, folder, pid) in [
            ("detached", detached_folder.clone(), Some(1)),
            ("owned", owned_folder.clone(), None),
        ] {
            guard.jobs.insert(
                id.into(),
                JobEntry {
                    request_id: id.into(),
                    task: "task".into(),
                    status_file: folder.join("status.json"),
                    folder,
                    final_receipt: None,
                    waiting: None,
                    worker_owned: pid.is_some(),
                },
            );
        }
    }
    // The server-owned job completes shortly after the drain starts; the
    // detached job never does, and the drain must not wait for it.
    let completer = Arc::clone(&shared);
    let owned_folder_clone = owned_folder.clone();
    let handle = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        complete_job(
            &completer,
            "owned",
            &owned_folder_clone,
            object(vec![
                ("state", JsonValue::String("FAILED".into())),
                ("error", JsonValue::String("spawn failed".into())),
                ("worker_started", JsonValue::Bool(false)),
            ]),
        );
    });
    let started = Instant::now();
    drain_on_eof(&shared);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the drain returned without waiting for the detached worker"
    );
    handle.join().unwrap();
    let guard = shared.0.lock().unwrap();
    assert!(guard.jobs["detached"].final_receipt.is_none());
    assert!(
        !detached_folder.join("CANCEL").exists(),
        "detached work is not cancelled"
    );
    assert!(guard.jobs["owned"].final_receipt.is_some());
    drop(guard);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn terminal_result_has_python_summary_shape_without_final_in_summary_mode() {
    let folder = temp_dir("terminal");
    let final_receipt = parse_json(
            r#"{"state":"FAILED","result":{"usage":{"state":"unknown"},"status":"TIMEOUT","error":"CHECK_TIMEOUT","timed_out_checks":["acceptance"]}}"#,
        )
        .unwrap();
    let entry = JobEntry {
        request_id: "a".into(),
        task: "task".into(),
        folder: folder.clone(),
        status_file: folder.join("status.json"),
        final_receipt: Some(final_receipt),
        waiting: None,
        worker_owned: false,
    };
    let value = terminal_result(
        &entry,
        folder.parent().unwrap().to_str().unwrap(),
        false,
        None,
    );
    assert_eq!(
        value.get("state").and_then(JsonValue::as_str),
        Some("FAILED")
    );
    assert_eq!(
        value.get("error").and_then(JsonValue::as_str),
        Some("CHECK_TIMEOUT")
    );
    assert!(value.get("usage").is_some());
    assert!(
        value
            .get("summary_json_bytes")
            .and_then(JsonValue::as_u64)
            .unwrap()
            > 0
    );
    assert!(value.get("final").is_none());
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn failure_summary_omits_unrelated_or_invalid_http_status() {
    for detail in [
        r#"{"error_code":"TOOL_FAILED","worker_telemetry":{"diagnostic":{"http_status":502}}}"#,
        r#"{"error_code":"MODEL_PROVIDER_UNAVAILABLE","worker_telemetry":{"diagnostic":{"http_status":600}}}"#,
        r#"{"error_code":"MODEL_PROVIDER_UNAVAILABLE","worker_telemetry":{"diagnostic":{"http_status":"private"}}}"#,
    ] {
        let mut fields = vec![];
        append_failure_summary(&mut fields, &parse_json(detail).unwrap());
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].0, "error_code");
    }
}

#[test]
fn parent_status_and_result_project_only_terminal_check_evidence() {
    let folder = temp_dir("terminal-check");
    let installation = folder.parent().unwrap().to_str().unwrap();
    let mut entry = JobEntry {
        request_id: "a".into(),
        task: "task".into(),
        status_file: folder.join("status.json"),
        folder: folder.clone(),
        final_receipt: None,
        waiting: None,
        worker_owned: false,
    };
    for (detail, expected) in [
        (
            r#"{"error_code":"MODEL_PROVIDER_UNAVAILABLE","worker_telemetry":{"diagnostic":{"http_status":504}}}"#,
            r#"{"error_code":"MODEL_PROVIDER_UNAVAILABLE","http_status":504}"#,
        ),
        (
            r#"{"status":"NEEDS_CONTEXT","error":"NEEDS_CONTEXT","handoff_text":"Which price?"}"#,
            r#"{"status":"NEEDS_CONTEXT","error":"NEEDS_CONTEXT","handoff_text":"Which price?"}"#,
        ),
        (
            r#"{"status":"BLOCKED","error":"BLOCKED","handoff_text":"Waiting for pricing.txt."}"#,
            r#"{"status":"BLOCKED","error":"BLOCKED","handoff_text":"Waiting for pricing.txt."}"#,
        ),
        (
            r#"{"error":"CONTEXT_LIMIT","last_failed_check":{"id":"acceptance","exit_code":127,"stderr":"CHECK_STDERR_SENTINEL"}}"#,
            r#"{"error":"CONTEXT_LIMIT","last_failed_check":{"id":"acceptance","exit_code":127}}"#,
        ),
        (
            r#"{"error":"CHECK_EXECUTABLE_MISSING","error_code":"CHECK_EXECUTABLE_MISSING","check_id":"acceptance","executable":"npm","next_step":"Install npm","stderr":"CHECK_STDERR_SENTINEL"}"#,
            r#"{"error":"CHECK_EXECUTABLE_MISSING","error_code":"CHECK_EXECUTABLE_MISSING","check_id":"acceptance","executable":"npm","next_step":"Install npm"}"#,
        ),
    ] {
        entry.final_receipt = Some(object(vec![
            ("state", JsonValue::String("FAILED".into())),
            ("result", parse_json(detail).unwrap()),
        ]));
        let expected = parse_json(expected).unwrap();
        for reply in [
            job_status_json(&entry, installation),
            terminal_result(&entry, installation, false, None),
        ] {
            for (key, value) in expected.as_object().unwrap() {
                assert_eq!(reply.get(key), Some(value));
            }
            assert!(!stringify(&reply).contains("CHECK_STDERR_SENTINEL"));
        }
    }
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn stderr_redaction_crosses_chunk_boundaries_and_preserves_the_cap() {
    let mut writer = RedactingWriter::new(
        Vec::new(),
        vec![b"abcdef".to_vec()],
        JOB_STDERR_CAPTURE_BYTES,
    );
    writer.append(b"prefix abc").unwrap();
    writer.append(b"def suffix").unwrap();
    let output = writer.finish().unwrap();
    assert_eq!(output, b"prefix [redacted] suffix");

    let mut capped = RedactingWriter::new(Vec::new(), vec![b"abcdef".to_vec()], 12);
    capped.append(b"prefix abcdef suffix").unwrap();
    let output = capped.finish().unwrap();
    assert_eq!(output.len(), 12);
    assert!(!output.windows(6).any(|window| window == b"abcdef"));
}

#[test]
fn child_result_is_capped_and_redacts_stderr_secret() {
    let folder = temp_dir("child");
    unsafe {
        std::env::set_var("SKY_FIXTURE_KEY", "example-secret");
    }
    fs::write(
        folder.join("stderr.log"),
        r#"{"ok":false,"error":"Contract seal failed: example-secret","next_step":"Check input"}"#,
    )
    .unwrap();
    let result = child_result(&folder, 2, "SKY_FIXTURE_KEY");
    assert_eq!(
        result.get("error").and_then(JsonValue::as_str),
        Some("Contract seal failed: [redacted]")
    );
    assert_eq!(
        result.get("next_step").and_then(JsonValue::as_str),
        Some("Check input")
    );
    let big = folder.join("big");
    fs::write(&big, vec![b'x'; MAX_MESSAGE_BYTES + 20]).unwrap();
    assert_eq!(
        read_capped(&big, MAX_MESSAGE_BYTES).unwrap().len(),
        MAX_MESSAGE_BYTES + 1
    );
    unsafe {
        std::env::remove_var("SKY_FIXTURE_KEY");
    }
    fs::remove_dir_all(folder).unwrap();
}
