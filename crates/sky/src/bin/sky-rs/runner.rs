// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! `run` orchestration for the draft launcher.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ring::rand::{SecureRandom, SystemRandom};
use sky::command::host_check_supported;
use sky::json::JsonValue;

use super::config;
use super::contract;
use super::engine::{self, Engine};
use super::receipt;
use super::selection::{self, Selection};
use super::util::{self, n, obj, opt_s, s, save_json};
use super::{Opts, VERSION};

const MAX_RUN_SECONDS: u64 = 630;

mod acceptance;
mod external;
mod finish;
mod inputs;
mod preflight;
mod process;
mod snapshot;
#[cfg(test)]
mod tests;
mod usage;

use crate::provider::Bridge;
use acceptance::{Assessment, FailedChecks};
use finish::{
    before_worker_usage, persist_terminal_failure, print_result, record_cancel_source,
    terminal_failure_result, write_terminal_failure,
};
pub(super) use inputs::{expand_mcp_inputs, parse_max_context_bytes};
use preflight::{MISSING_TOOL_HINT, refine_missing_tool_hint};
use process::WorkerExit;
use usage::{run_usage, worker_observations};

type Outcome = (JsonValue, i32);

struct Plan {
    base: PathBuf,
    project: PathBuf,
    engine: Engine,
    oci_profile: PathBuf,
    check_image: Option<String>,
    config: config::ConfigFile,
    commands: Vec<Vec<String>>,
    selection: Selection,
    scope: selection::Scope,
    baselines: BTreeMap<String, String>,
    check_only: BTreeSet<String>,
    prefix_read: Option<String>,
    task_text: String,
    goal: String,
    timeout: u64,
    max_context_bytes: u64,
    max_changed_files: Option<usize>,
}

enum Route {
    Antigravity,
    Relay,
    Provider(Box<config::ConfigFile>, Option<Bridge>),
}

struct Run<'a> {
    plan: Plan,
    opts: &'a Opts,
    started: Instant,
    run: PathBuf,
    public: PathBuf,
    trace: PathBuf,
    check_backend: &'static str,
    cancel_path: Option<PathBuf>,
    telemetry_ticket: Option<String>,
}

pub fn run(base: &Path, opts: &Opts) -> Result<(JsonValue, i32), String> {
    if cfg!(windows) && opts.flag("apply") {
        return Err("Windows supports verified candidates only. Rerun without --apply and review the candidate.".into());
    }
    let started = Instant::now();

    let plan = Plan::prepare(base, opts)?;
    // Resolve credentials before run_start. From run_start onward every error
    // must leave a terminal result, including errors during snapshot and seal.
    let route = if plan.config.provider_name == "antigravity" {
        Route::Antigravity
    } else if opts.flag("stdio") {
        Route::Relay
    } else {
        let (worker, bridge) = plan.config.worker_route(&plan.base)?;
        Route::Provider(Box::new(worker), bridge)
    };
    let active = Run::start(plan, opts, started)?;
    let outcome = active.execute(route);
    let delivered = match outcome {
        Ok((result, code)) => {
            // The run is committed. A disconnected reader must not rewrite its evidence
            // as a failed execution, or trigger a second run_done event.
            let delivered = print_result(&result, opts.flag("stdio"));
            Ok((result, if delivered.is_ok() { code } else { 2 }))
        }
        Err(error) => {
            // beta/sky.py can orphan a run when provider setup or another
            // mid-run operation fails after run_start. This port intentionally
            // improves on Python: once run_start exists, a fallible exit still
            // writes the same terminal RESULT.json/run_done shape before the
            // caller receives the error.
            let result = terminal_failure_result(
                &active.run,
                &active.plan.config,
                active.check_backend,
                active.plan.check_image.as_deref(),
                started,
                &error,
            );
            if let Err(terminal) =
                write_terminal_failure(&active.run, &active.trace, &result, opts.flag("stdio"))
            {
                return Err(format!(
                    "{error}; terminal evidence could not be written: {terminal}"
                ));
            }
            Err(error)
        }
    };
    super::telemetry::schedule(
        &active.plan.base,
        &active.run,
        active.telemetry_ticket.as_deref(),
    );
    delivered
}

impl<'a> Run<'a> {
    fn start(plan: Plan, opts: &'a Opts, started: Instant) -> Result<Self, String> {
        let Plan {
            base,
            config,
            commands,
            engine,
            ..
        } = &plan;
        let run = base.join("runs").join(new_run_id()?);
        util::ensure_dir(&run, 0o700)?;
        let public = run.join("project");
        util::ensure_dir(&public, 0o700)?;
        let trace = run.join("events.jsonl");
        util::write_new_unsynced(&trace, b"", 0o600)?;
        let check_backend = match engine {
            Engine::NativeMacos => "macos-seatbelt",
            Engine::Host => "host",
            Engine::Docker | Engine::Podman => "oci",
        };
        sky::live_log::eprint_line(&format!(
            "sky: using model {} (provider: {}, source: {})",
            config.model, config.provider_name, config.model_source
        ));
        let mut start_fields = vec![
            ("version", s(VERSION)),
            ("check_backend", s(check_backend)),
            ("apply_requested", JsonValue::Bool(opts.flag("apply"))),
            ("checks", n(commands.len() as u64)),
            ("model", s(&config.model)),
            ("model_provider", s(&config.provider_name)),
            ("model_source", s(config.model_source)),
        ];
        if let Some(image_id) = &plan.check_image {
            start_fields.push(("check_image", s(image_id)));
        }
        let telemetry_ticket = super::telemetry::start(base, &run);
        if let Some(ticket) = &telemetry_ticket {
            start_fields.push(("usage_ticket", s(ticket)));
        }
        run_event(&trace, "run_start", start_fields);
        let cancel_path = opts
            .one("cancel-file")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("SKY_CANCEL_FILE").map(PathBuf::from));

        Ok(Self {
            plan,
            opts,
            started,
            run,
            public,
            trace,
            check_backend,
            cancel_path,
            telemetry_ticket,
        })
    }
    fn deadline(&self) -> Instant {
        self.started + Duration::from_secs(MAX_RUN_SECONDS)
    }

    fn execute(&self, route: Route) -> Result<Outcome, String> {
        let docs = self.seal()?;
        if let Some(failure) = self.preflight(&docs)? {
            return Ok(failure);
        }
        if matches!(route, Route::Antigravity) {
            return self.execute_antigravity(&docs);
        }
        let exit = self.launch(route, None)?;
        self.finish(&docs, &self.response(), exit, None)
    }
}
fn new_run_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Cannot generate a run ID")?;
    Ok(format!(
        "run-{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

pub(super) fn run_event(trace: &Path, event: &str, fields: Vec<(&str, JsonValue)>) {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let mut row = vec![
        ("schema".to_string(), n(1)),
        ("ts_ms".to_string(), n(ts_ms)),
        ("event".to_string(), s(event)),
    ];
    row.extend(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_string(), value)),
    );
    let line = sky::json::stringify(&JsonValue::Object(row)) + "\n";
    if let Ok(mut file) = OpenOptions::new().append(true).open(trace) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn phase_done(trace: &Path, phase: &str, started: Instant, ok: bool) {
    run_event(
        trace,
        &format!("{phase}_done"),
        vec![
            ("ok", JsonValue::Bool(ok)),
            ("elapsed_ms", n(started.elapsed().as_millis() as u64)),
        ],
    );
}
