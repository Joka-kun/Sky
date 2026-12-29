// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum WorkerExit {
    Exited(Option<i32>),
    TimedOut,
    Cancelled,
}

impl WorkerExit {
    pub(super) fn interruption(&self) -> Option<&'static str> {
        match self {
            Self::TimedOut => Some("DEADLINE_EXCEEDED"),
            Self::Cancelled => Some("CANCELLED"),
            Self::Exited(_) => None,
        }
    }
}

impl Run<'_> {
    fn write_request(&self) -> Result<(), String> {
        let Self { run, .. } = self;
        let opts = self.opts;
        let Plan {
            base, task_text, ..
        } = &self.plan;
        let max_context_bytes = self.plan.max_context_bytes;
        let mut request = contract::request_with_context(task_text, max_context_bytes);
        if opts.one("workspace-report").is_some() {
            util::set_field(&mut request, "require_report", JsonValue::Bool(true));
        } else if opts.one("mcp-input-policy").is_some()
            && opts.one("parent-feedback-control").is_none()
        {
            util::set_field(&mut request, "require_submission", JsonValue::Bool(true));
        }
        if let Some(control) = opts.one("parent-feedback-control") {
            if !cfg!(feature = "study-parent-feedback") {
                return Err("Build sky-rs with study-parent-feedback".into());
            }
            let folder = Path::new(control);
            let held = sky::native_fs::Root::open(folder)?;
            if !folder.starts_with(base.join("runs")) {
                return Err("Invalid parent feedback directory".into());
            }
            let channel = obj(vec![
                ("schema", n(1)),
                ("run", s(run.display().to_string())),
                ("state", s(run.join("state").display().to_string())),
            ]);
            held.create(
                "PARENT-CHANNEL.json",
                sky::json::stringify(&channel).as_bytes(),
                0o600,
            )?;
            util::set_field(&mut request, "parent_feedback", JsonValue::Bool(true));
        }
        util::save_json_unsynced(&run.join("request.json"), &request)?;

        Ok(())
    }
    pub(super) fn launch(&self, route: Route, patch: Option<&str>) -> Result<WorkerExit, String> {
        self.write_request()?;
        let Self {
            run,
            trace,
            cancel_path,
            ..
        } = self;
        let config = &self.plan.config;
        let run_deadline = self.deadline();
        let (worker_config, bridge) = match route {
            Route::Antigravity => (config.clone(), None),
            Route::Relay => {
                let bridge = crate::provider::Bridge::relay(run.join("relay"), &config.model)?;
                let mut worker = config.clone();
                worker.base_url = bridge.url.clone();
                worker.api_key_env = "SKY_WORKER_ROUTE_TOKEN".into();
                (worker, Some(bridge))
            }
            Route::Provider(worker, bridge) => (*worker, bridge),
        };
        util::write_new_unsynced(
            &run.join("config.json"),
            worker_config.text().as_bytes(),
            0o600,
        )?;

        if let Some(active) = &bridge {
            active
                .trace
                .set(trace.clone())
                .map_err(|_| "Provider trace already set")?;
        }
        spawn_worker(
            run,
            trace,
            &self.plan,
            bridge.as_ref(),
            patch,
            cancel_path.as_deref(),
            run_deadline,
        )
    }
    pub(super) fn response(&self) -> JsonValue {
        let run = &self.run;
        match read_response(run) {
            Ok(value) => value,
            Err(error) if error == "OUTPUT_LIMIT" => obj(vec![
                ("ok", JsonValue::Bool(false)),
                ("error", s("OUTPUT_LIMIT")),
                ("turns", JsonValue::Array(Vec::new())),
            ]),
            Err(_) => obj(vec![
                ("ok", JsonValue::Bool(false)),
                ("error", s("NATIVE_OUTPUT_UNAVAILABLE")),
                ("turns", JsonValue::Array(Vec::new())),
            ]),
        }
    }
}
pub(super) fn configured_python(base: &Path) -> Result<Option<PathBuf>, String> {
    let file = base.join("runtime/python.path");
    let Some((bytes, _)) = util::read_operator_file(&file, 8192)? else {
        return Ok(None);
    };
    let text =
        std::str::from_utf8(&bytes).map_err(|_| format!("Invalid UTF-8 in {}", file.display()))?;
    let mut lines = text.lines();
    let path = lines
        .next()
        .filter(|s| !s.is_empty() && lines.next().is_none())
        .ok_or_else(|| format!("Invalid configured Python path in {}", file.display()))?;
    Ok(Some(
        sky::command::checked_python(Path::new(path))?.to_owned(),
    ))
}

pub(super) fn python_for_checks(
    base: &Path,
    commands: &[Vec<String>],
) -> Result<Option<PathBuf>, String> {
    if commands
        .iter()
        .any(|args| args.first().is_some_and(|tool| tool == "python3"))
    {
        configured_python(base)
    } else {
        Ok(None)
    }
}

fn spawn_worker(
    run: &Path,
    events: &Path,
    plan: &Plan,
    bridge: Option<&crate::provider::Bridge>,
    patch: Option<&str>,
    external_cancel: Option<&Path>,
    deadline: Instant,
) -> Result<WorkerExit, String> {
    let key_env = plan.config.api_key_env.as_str();
    let engine = plan.engine;
    let base = &plan.base;
    if Instant::now() >= deadline {
        return Ok(WorkerExit::TimedOut);
    }
    if run.join("cancel").exists() || external_cancel.is_some_and(Path::exists) {
        return Ok(WorkerExit::Cancelled);
    }
    let exe =
        std::env::current_exe().map_err(|e| format!("cannot resolve sky-rs executable: {e}"))?;
    let stdout = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(run.join("stdout.json"))
        .map_err(|e| format!("cannot create stdout.json: {e}"))?;
    let stderr = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(run.join("stderr.log"))
        .map_err(|e| format!("cannot create stderr.log: {e}"))?;
    let mut command = Command::new(exe);
    command
        .arg("__model-worker")
        .arg("--run")
        .arg(run)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    for name in [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "LANG",
        "LC_ALL",
        "TZ",
        "XDG_RUNTIME_DIR",
        "SystemRoot",
        "USERPROFILE",
        "SKY_STATUS_FILE",
    ] {
        if name == key_env {
            continue;
        }
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    if let Some(path) = &plan.prefix_read {
        command.env("SKY_PREFIX_READ", path);
    }
    command.env("SKY_RUN_EVENTS", events);
    if let Some(bridge) = bridge {
        command.env("SKY_WORKER_ROUTE_TOKEN", &bridge.token);
    } else if let Some(digest) = patch {
        command.arg("--import-sha256").arg(digest);
    } else {
        return Err("Missing isolated worker route".into());
    }
    if engine == Engine::NativeMacos {
        command.env("SKY_NATIVE_SANDBOX", "1");
    }
    if engine == Engine::Host {
        command.env("SKY_HOST_CHECKS", "1");
    }
    if matches!(engine, Engine::Docker | Engine::Podman) {
        command.env("SKY_STANDALONE_OCI", &plan.oci_profile);
    }
    if matches!(engine, Engine::NativeMacos | Engine::Host)
        && let Some(python) = python_for_checks(base, &plan.commands)?
    {
        let variable = if engine == Engine::NativeMacos {
            "SKY_STANDALONE_PYTHON"
        } else {
            "SKY_NATIVE_PYTHON"
        };
        command.env(variable, python);
    }
    let child = command
        .spawn()
        .map_err(|e| format!("cannot start model worker: {e}"))?;
    let cancel_file = run.join("state/cancel");
    let cancel_source = run.join("cancel");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut waiter = sky::child_exit::ChildExit::start(child);
        let mut poll_ms = 2u64;
        loop {
            if let Some(status) = waiter
                .wait_within(Duration::ZERO, || {})
                .map_err(|e| format!("cannot wait for model worker: {e}"))?
            {
                return Ok(WorkerExit::Exited(status.code()));
            }
            if Instant::now() >= deadline {
                terminate(&mut waiter, &cancel_file);
                return Ok(WorkerExit::TimedOut);
            }
            if cancel_source.exists() || external_cancel.is_some_and(Path::exists) {
                terminate(&mut waiter, &cancel_file);
                return Ok(WorkerExit::Cancelled);
            }
            // Exit-aware wait in place of the poll sleep: identical 2..=25 ms
            // backoff cadence, immediate wake when the worker exits.
            if let Some(status) = waiter
                .wait_within(Duration::from_millis(poll_ms), || {})
                .map_err(|e| format!("cannot wait for model worker: {e}"))?
            {
                return Ok(WorkerExit::Exited(status.code()));
            }
            poll_ms = (poll_ms * 2).min(25);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let mut child = child;
        let mut poll_ms = 2u64;
        loop {
            match child
                .try_wait()
                .map_err(|e| format!("cannot wait for model worker: {e}"))?
            {
                Some(status) => return Ok(WorkerExit::Exited(status.code())),
                None => {}
            }
            if Instant::now() >= deadline {
                terminate(&mut child, &cancel_file);
                return Ok(WorkerExit::TimedOut);
            }
            if cancel_source.exists() || external_cancel.is_some_and(Path::exists) {
                terminate(&mut child, &cancel_file);
                return Ok(WorkerExit::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(poll_ms));
            poll_ms = (poll_ms * 2).min(25);
        }
    }
}

pub(super) fn ordinary_single_link(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink() == 1
    }
    #[cfg(not(unix))]
    {
        // Stable Windows metadata cannot expose the link count without an
        // unsafe BY_HANDLE_FILE_INFORMATION query, which this binary forbids.
        true
    }
}

pub(super) fn write_cancel_marker(cancel: &Path) -> bool {
    ordinary_single_link(cancel) && fs::write(cancel, b"1").is_ok()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn terminate(waiter: &mut sky::child_exit::ChildExit, cancel: &Path) {
    use rustix::process::Signal;

    let grace_until = Instant::now() + Duration::from_secs(25);
    let mut signalled = false;
    while Instant::now() < grace_until {
        match waiter.wait_within(Duration::ZERO, || {}) {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(_) => break,
        }
        if !signalled && write_cancel_marker(cancel) {
            signalled = true;
        }
        match waiter.wait_within(Duration::from_millis(50), || {}) {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(_) => break,
        }
    }
    waiter.signal(Signal::TERM);
    if matches!(
        waiter.wait_within(Duration::from_secs(20), || {}),
        Ok(Some(_))
    ) {
        return;
    }
    waiter.signal(Signal::KILL);
    let _ = waiter.reap();
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn wait_for_child(child: &mut std::process::Child, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    while Instant::now() < until {
        if let Ok(Some(_)) = child.try_wait() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    matches!(child.try_wait(), Ok(Some(_)))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn terminate(child: &mut std::process::Child, cancel: &Path) {
    let grace_until = Instant::now() + Duration::from_secs(25);
    let mut signalled = false;
    while Instant::now() < grace_until {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        if !signalled && write_cancel_marker(cancel) {
            signalled = true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    #[cfg(unix)]
    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_child(child),
        rustix::process::Signal::TERM,
    );
    #[cfg(not(unix))]
    let _ = child.kill();
    if wait_for_child(child, Duration::from_secs(20)) {
        return;
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn read_response(run: &Path) -> Result<JsonValue, String> {
    // The worker emits at most 4 MiB of JSON plus one trailing newline; the
    // dedicated parser budget covers exactly the legal emit contract, so a
    // well-formed large response is parsed rather than misclassified.
    let text = util::read_text(&run.join("stdout.json"), 4_194_304 + 1)?;
    if text.len() > sky::json::MAX_WORKER_OUTPUT_JSON_BYTES {
        return Err("OUTPUT_LIMIT".into());
    }
    sky::json::parse_worker_output(&text)
}
