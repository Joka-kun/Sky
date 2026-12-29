// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

fn write_result(mut out: impl Write, result: &JsonValue, stdio: bool) -> std::io::Result<()> {
    let line = if stdio {
        sky::json::stringify(&obj(vec![
            ("v", n(1)),
            ("type", s("result")),
            ("result", result.clone()),
        ]))
    } else {
        sky::json::stringify(result)
    };
    writeln!(out, "{line}")?;
    out.flush()
}

pub(super) fn print_result(result: &JsonValue, stdio: bool) -> std::io::Result<()> {
    write_result(std::io::stdout().lock(), result, stdio)
}

#[cfg(test)]
#[test]
fn terminal_output_handles_disconnected_readers_and_preserves_framing() {
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let result = obj(vec![("ok", JsonValue::Bool(true))]);
    for framed in [false, true] {
        let mut bytes = Vec::new();
        write_result(&mut bytes, &result, framed).unwrap();
        let line = std::str::from_utf8(&bytes).unwrap();
        assert!(line.ends_with('\n'));
        assert_eq!(line.lines().count(), 1);
        let value = sky::json::parse(line).unwrap();
        if framed {
            assert_eq!(value.get("type"), Some(&s("result")));
            assert_eq!(value.get("v"), Some(&n(1)));
            assert_eq!(value.get("result"), Some(&result));
        } else {
            assert_eq!(value, result);
        }
        let error = write_result(Closed, &result, framed).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }
}

fn terminal_error_code(error: &str) -> Option<&str> {
    ((1..=64).contains(&error.len())
        && error
            .bytes()
            .all(|byte| byte == b'_' || byte.is_ascii_uppercase() || byte.is_ascii_digit()))
    .then_some(error)
}

pub(super) fn recovery_hint(code: &str, result: &JsonValue) -> Option<&'static str> {
    let http = result
        .get("worker_telemetry")
        .and_then(|v| v.get("diagnostic"))
        .and_then(|v| v.get("http_status"))
        .and_then(JsonValue::as_u64);
    Some(match code {
        "CHECK_BACKEND_FAILED" => {
            "Run sky-rs doctor in the launch environment and inspect check_start, check_error and check_done in the local run events."
        }
        sky::model_loop::NATIVE_SUBPROCESS_DENIED => {
            "The native macOS sandbox blocked a Python child process during verification. Run the same checks in a configured Podman or Docker engine. Keep the checks intact."
        }
        sky::model_loop::NO_VERIFY_PROGRESS => {
            "Repeated check failure. Inspect last_failed_check and the affected inputs. Change the approach or supply missing fixtures before retrying. Keep the checks intact."
        }
        sky::model_loop::SESSION_TERMINAL => {
            "Worker session ended before checks passed. Inspect evidence_directory or split the task into a smaller module scope with focused checks before retrying."
        }
        "MODEL_AUTH_ERROR" => {
            "Check the selected provider, credential and model access in the launch environment. Run sky-rs doctor before retrying. Keep keys private."
        }
        "MODEL_RATE_LIMITED" => {
            "Check provider quota and rate limits. Wait for the provider's retry window before starting another run."
        }
        "MODEL_PROVIDER_UNAVAILABLE" if http == Some(504) => {
            "Gateway timeout. Check upstream latency and request status before retrying. The provider may already have processed the request."
        }
        "MODEL_PROVIDER_UNAVAILABLE" if http == Some(502) => {
            "Bad gateway or invalid upstream response. Check the endpoint, provider health and request status before retrying."
        }
        "MODEL_PROVIDER_UNAVAILABLE" => {
            "Check provider availability and request status before retrying."
        }
        "PROTOCOL_ERROR" => {
            "Inspect the local diagnostic stage and reason. Check that the selected API mode matches the endpoint and the stream completed."
        }
        "CONTEXT_LIMIT" => {
            "Reduce the input scope and use targeted reads. Keep required check inputs and verification intact."
        }
        "TURN_BUDGET_EXCEEDED" | "TOOL_BUDGET_EXCEEDED" => {
            "Inspect the last tool results and any failed check. Split the work into smaller verified changes and reserve a final call for code_verify with complete:true."
        }
        "TOOL_FAILED" => {
            "Inspect the last failed tool and its arguments in the local run. Check declared paths and required inputs before retrying."
        }
        _ => return None,
    })
}

pub(super) fn terminal_failure_result(
    run: &Path,
    config: &config::ConfigFile,
    check_backend: &str,
    check_image: Option<&str>,
    started: Instant,
    error: &str,
) -> JsonValue {
    let (attempts, worker_telemetry) =
        worker_observations(&run.join("stderr.log"), Some(error), |_| {});
    let usage = run_usage(run, &JsonValue::Null, attempts);
    let seconds = started.elapsed().as_secs_f64();
    let mut result = obj(vec![
        ("ok", JsonValue::Bool(false)),
        ("version", s(VERSION)),
        ("submitted", JsonValue::Bool(false)),
        ("applied", JsonValue::Bool(false)),
        ("candidate", JsonValue::Null),
        ("artifacts", s(run.display().to_string())),
        ("seconds", JsonValue::Number(format!("{seconds:.3}"))),
        ("error", s(error)),
        ("model", s(config.model.clone())),
        ("model_source", s(config.model_source)),
        ("model_provider", s(&config.provider_name)),
        (
            "run_id",
            s(run.file_name().unwrap_or_default().to_string_lossy()),
        ),
        ("check_backend", s(check_backend)),
        ("telemetry_file", s("events.jsonl")),
        ("worker_telemetry", worker_telemetry),
        ("source_changed_without_apply", JsonValue::Null),
        ("usage", usage),
        ("status", s("FAILED")),
    ]);
    if let Some(image_id) = check_image {
        util::set_field(&mut result, "check_image", s(image_id));
    }
    if let Some(code) = terminal_error_code(error) {
        util::set_field(&mut result, "error_code", s(code));
    }
    result
}

pub(super) fn write_terminal_failure(
    run: &Path,
    trace: &Path,
    result: &JsonValue,
    stdio: bool,
) -> Result<(), String> {
    let written = persist_terminal_failure(run, trace, result);
    if stdio {
        // Preserve the original failure and the outcome of persisting it even if the relay left.
        let _ = print_result(result, true);
    }
    written
}

pub(super) fn persist_terminal_failure(
    run: &Path,
    trace: &Path,
    result: &JsonValue,
) -> Result<(), String> {
    let written = save_json(&run.join("RESULT.json"), result);
    let elapsed_ms = match result.get("seconds") {
        Some(JsonValue::Number(seconds)) => seconds.parse::<f64>().unwrap_or_default(),
        _ => 0.0,
    } * 1000.0;
    run_event(
        trace,
        "run_done",
        vec![
            (
                "status",
                result.get("status").cloned().unwrap_or_else(|| s("FAILED")),
            ),
            (
                "error_code",
                result.get("error_code").cloned().unwrap_or(JsonValue::Null),
            ),
            ("submitted", JsonValue::Bool(false)),
            ("applied", JsonValue::Bool(false)),
            ("ok", JsonValue::Bool(false)),
            (
                "usage",
                result.get("usage").cloned().unwrap_or(JsonValue::Null),
            ),
            ("elapsed_ms", n(elapsed_ms.round().max(0.0) as u64)),
        ],
    );
    written
}

pub(super) fn record_cancel_source(result: &mut JsonValue, marker: Option<&Path>) {
    if result.get("status").and_then(JsonValue::as_str) != Some("CANCELLED") {
        return;
    }
    let source = marker
        .and_then(|path| {
            let root = sky::native_fs::Root::open(path.parent()?).ok()?;
            let data = root.read(path.file_name()?.to_str()?, 32).ok()??;
            match data.bytes.as_slice() {
                b"mcp_client" => Some("mcp_client"),
                b"server_shutdown" => Some("server_shutdown"),
                _ => None,
            }
        })
        .unwrap_or("unknown");
    util::set_field(result, "cancel_source", s(source));
}

pub(super) fn before_worker_usage() -> JsonValue {
    // At admission the worker has not been started. Zero use is known even
    // though there are no per-request usage receipts.
    let mut usage = super::usage::worker_usage(&JsonValue::Null, 0);
    util::set_field(&mut usage, "state", s("complete"));
    let mut known = Vec::new();
    for field in ["input_tokens", "output_tokens", "cached_input_tokens"] {
        util::set_field(&mut usage, field, n(0));
        known.push((field.to_owned(), n(0)));
    }
    util::set_field(&mut usage, "known_tokens", JsonValue::Object(known));
    usage
}

fn report_missing_tool(result: &mut JsonValue, checks: &[sky::sealed::PolicyRow], engine: Engine) {
    util::set_field(result, "next_step", s(MISSING_TOOL_HINT));
    let Some(diagnostic) = result
        .get("worker_telemetry")
        .and_then(|v| v.get("diagnostic"))
    else {
        return;
    };
    // Never choose a toolchain from an unverified worker diagnostic.
    let Some(executable) = util::get_str(diagnostic, "executable") else {
        return;
    };
    let Some(row) = checks.iter().find(|row| {
        util::get_str(diagnostic, "check_id") == Some(row.id.as_str())
            && row.argv.first().map(String::as_str) == Some(executable)
    }) else {
        return;
    };
    util::set_field(result, "check_id", s(&row.id));
    util::set_field(result, "executable", s(&row.argv[0]));
    refine_missing_tool_hint(result, engine);
}

#[cfg(test)]
#[test]
fn missing_tool_hint_requires_a_declared_check_and_executable_pair() {
    let checks = [sky::sealed::PolicyRow {
        id: "acceptance".into(),
        argv: vec!["cargo".into(), "test".into()],
        cwd: ".".into(),
        timeout: 10,
    }];
    for (id, executable, trusted) in [
        ("acceptance", "cargo", true),
        ("other", "cargo", false),
        ("acceptance", "node", false),
        ("acceptance", "untrusted-input", false),
    ] {
        let diagnostic = obj(vec![("check_id", s(id)), ("executable", s(executable))]);
        let telemetry = obj(vec![("diagnostic", diagnostic)]);
        let mut result = obj(vec![("worker_telemetry", telemetry)]);
        report_missing_tool(&mut result, &checks, Engine::Docker);
        assert_eq!(util::get_str(&result, "check_id"), trusted.then_some(id));
        assert_eq!(
            util::get_str(&result, "executable"),
            trusted.then_some(executable)
        );
        let hint = util::get_str(&result, "next_step").unwrap();
        if trusted {
            assert!(hint.contains("Rust toolchain"));
            assert!(hint.contains("original checks unchanged"));
        } else {
            assert_eq!(hint, MISSING_TOOL_HINT);
        }
    }
}

impl Run<'_> {
    pub(super) fn finish(
        &self,
        docs: &contract::Documents,
        response: &JsonValue,
        exit: WorkerExit,
        external: Option<&crate::antigravity::Report>,
    ) -> Result<Outcome, String> {
        let Self {
            run,
            trace,
            cancel_path,
            ..
        } = self;
        let Plan {
            project,
            base,
            config,
            selection,
            scope,
            baselines,
            ..
        } = &self.plan;
        let engine = self.plan.engine;
        let (opts, started, check_backend) = (self.opts, self.started, self.check_backend);
        let task_file = opts.one("task-file");
        let mut interruption = exit.interruption();
        let Assessment {
            candidate: accepted,
            error,
            mut error_code,
            mut status,
            handoff,
            checks_exceeded,
        } = self.assess(docs, response, &exit);
        let ok = accepted.is_some();
        let mut applied = false;
        let mut apply_error = None;
        if let Some(value) = &accepted
            && opts.flag("apply")
        {
            match receipt::apply(
                project,
                run,
                &value.snapshots,
                selection,
                &value.receipt,
                scope,
                receipt::ApplyWindow {
                    cancel_path: cancel_path.as_deref(),
                    deadline: self.deadline(),
                },
            ) {
                Ok(()) => {
                    applied = true;
                }
                Err(failure) => {
                    if failure == "CANCELLED" {
                        interruption = Some("CANCELLED");
                        status = Some("CANCELLED");
                    } else if failure == "DEADLINE_EXCEEDED" {
                        interruption = Some("DEADLINE_EXCEEDED");
                        status = Some("TIMEOUT");
                    }
                    apply_error = Some(failure);
                }
            }
        }

        let mut failed_checks = FailedChecks::new(&docs.check_ids);
        let (attempts, worker_telemetry) =
            worker_observations(&run.join("stderr.log"), error.as_deref(), |event| {
                if !ok {
                    failed_checks.observe_live(event);
                }
            });
        let usage = external
            .map(crate::antigravity::Report::tokens)
            .unwrap_or_else(|| run_usage(run, response, attempts));
        let source_changed = if applied {
            JsonValue::Bool(false)
        } else {
            sky::native_fs::Root::open(project)
                .and_then(|root| selection.source_change(project, &root, &scope.creates))
                .map(|change| JsonValue::Bool(change.is_some()))
                .unwrap_or(JsonValue::Null)
        };
        let seconds = started.elapsed().as_secs_f64();
        let candidate = run.join("state/prepared/workspace");
        let result_ok = ok && apply_error.is_none();
        let status = status.unwrap_or(if result_ok { "DONE" } else { "FAILED" });
        let mut result = obj(vec![
            ("ok", JsonValue::Bool(result_ok)),
            ("status", s(status)),
            ("version", s(VERSION)),
            ("submitted", JsonValue::Bool(ok)),
            ("applied", JsonValue::Bool(applied)),
            (
                "candidate",
                if ok {
                    s(candidate.display().to_string())
                } else {
                    JsonValue::Null
                },
            ),
            ("artifacts", s(run.display().to_string())),
            ("seconds", JsonValue::Number(format!("{seconds:.3}"))),
            ("error", opt_s(apply_error.as_deref().or(error.as_deref()))),
            ("model", s(config.model.clone())),
            ("model_source", s(config.model_source)),
            ("model_provider", s(&config.provider_name)),
            (
                "run_id",
                s(run.file_name().unwrap_or_default().to_string_lossy()),
            ),
            ("check_backend", s(check_backend)),
            ("telemetry_file", s("events.jsonl")),
            ("worker_telemetry", worker_telemetry),
            ("source_changed_without_apply", source_changed),
            ("usage", usage),
        ]);
        if let Some(agent) = external {
            util::set_field(&mut result, "external_agent", agent.json());
        }
        if let Some(image_id) = &self.plan.check_image {
            util::set_field(&mut result, "check_image", s(image_id));
        }
        if let Some((_, text)) = handoff {
            util::set_field(&mut result, "handoff_text", s(text));
        }
        if error.as_deref() == Some(sky::checks::CHECK_EXECUTABLE_MISSING) {
            error_code = Some(sky::checks::CHECK_EXECUTABLE_MISSING);
            report_missing_tool(&mut result, &docs.policy.checks, engine);
        }
        if ok
            && apply_error.is_none()
            && let Some(report) = opts.one("workspace-report")
            && accepted
                .as_ref()
                .is_some_and(|c| c.snapshots.contains_key(report))
        {
            let directory = if applied { project } else { &candidate };
            util::set_field(
                &mut result,
                "report",
                s(directory.join(report).display().to_string()),
            );
        }
        if let Some(code) = error_code.or_else(|| {
            apply_error
                .as_deref()
                .or(error.as_deref())
                .and_then(|message| terminal_error_code(message.split(':').next()?))
        }) {
            util::set_field(&mut result, "error_code", s(code));
            if let Some(hint) = recovery_hint(code, &result) {
                util::set_field(&mut result, "next_step", s(hint));
            }
        }
        if let Some(value) = &accepted {
            let receipt = &value.receipt;
            let writable_snaps = &value.snapshots;
            util::set_field(
                &mut result,
                "candidate_revision",
                s(receipt.revision.clone()),
            );
            util::set_field(
                &mut result,
                "candidate_receipt_sha256",
                s(receipt.sha256.clone()),
            );
            let changed =
                acceptance::changed_file_count(selection, &scope.writable, writable_snaps);
            util::set_field(&mut result, "changed_file_count", n(changed as u64));
            let rows = value
                .verification
                .get("checks")
                .and_then(JsonValue::as_array)
                .into_iter()
                .flatten()
                .map(|check| {
                    obj(vec![
                        ("id", check.get("id").cloned().unwrap_or(JsonValue::Null)),
                        (
                            "passed",
                            check.get("passed").cloned().unwrap_or(JsonValue::Null),
                        ),
                    ])
                })
                .collect();
            util::set_field(&mut result, "checks", JsonValue::Array(rows));
            util::set_field(&mut result, "checks_scope", s("verified_candidate"));
            if applied {
                let changes = writable_snaps
                    .iter()
                    .filter_map(|(name, snapshot)| {
                        let published = selection
                            .files
                            .get(name)
                            .map_or(sky::candidate_delivery::NEW_OUTPUT_MODE, |file| {
                                file.mode & 0o777
                            });
                        (published != snapshot.mode).then(|| {
                            (
                                name.clone(),
                                obj(vec![
                                    ("checked", n(snapshot.mode as u64)),
                                    ("published", n(published as u64)),
                                ]),
                            )
                        })
                    })
                    .collect();
                util::set_field(
                    &mut result,
                    "applied_mode_changes",
                    JsonValue::Object(changes),
                );
            }
        }
        if !ok && let Some(check) = failed_checks.last(response) {
            util::set_field(&mut result, "last_failed_check", check);
        }
        if !checks_exceeded.is_empty() {
            util::set_field(
                &mut result,
                "timed_out_checks",
                JsonValue::Array(checks_exceeded.iter().map(|id| s(id.clone())).collect()),
            );
        }
        if let Some(name) = task_file {
            util::set_field(&mut result, "task_input_sha256", s(baselines[name].clone()));
        }
        if result_ok
            && result.get("report").is_some()
            && let Some(key) =
                crate::work::record_key(opts, base, project, config, engine, selection, &result)
        {
            util::set_field(&mut result, "work_reuse_key_v1", s(key));
        }
        record_cancel_source(&mut result, cancel_path.as_deref());
        // Publishing the receipt is the last fallible step. Never let a late
        // write failure fall through to the pre-execution failure handler.
        let publication = save_json(&run.join("RESULT.json"), &result);
        let (status, result_ok) = if let Err(message) = &publication {
            util::set_field(&mut result, "execution_status", s(status));
            util::set_field(&mut result, "publication_error", s(message));
            util::set_field(&mut result, "status", s("FAILED"));
            util::set_field(&mut result, "ok", JsonValue::Bool(false));
            if result.get("error").and_then(JsonValue::as_str).is_none() {
                util::set_field(&mut result, "error", s(message));
                util::set_field(&mut result, "error_code", s("RESULT_WRITE_FAILED"));
            }
            if applied {
                util::set_field(
                    &mut result,
                    "next_step",
                    s(
                        "Changes were applied. Inspect APPLY-STATUS.json and the project before retrying.",
                    ),
                );
            }
            ("FAILED", false)
        } else {
            (status, result_ok)
        };
        run_event(
            trace,
            "run_done",
            vec![
                ("status", s(status)),
                (
                    "error_code",
                    result.get("error_code").cloned().unwrap_or(JsonValue::Null),
                ),
                ("submitted", JsonValue::Bool(ok)),
                ("applied", JsonValue::Bool(applied)),
                ("ok", JsonValue::Bool(result_ok)),
                (
                    "usage",
                    result.get("usage").cloned().unwrap_or(JsonValue::Null),
                ),
                ("elapsed_ms", n((seconds * 1000.0).round().max(0.0) as u64)),
            ],
        );
        let code = if publication.is_err() || interruption.is_some() {
            2
        } else if result.get("ok") == Some(&JsonValue::Bool(true)) {
            0
        } else {
            1
        };
        Ok((result, code))
    }
}
