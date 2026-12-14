// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "macos")]
use super::SANDBOX_UNAVAILABLE;
use super::{
    COMMAND_FAILED, CommandPaths, CommandReceipt, OUTPUT_LIMIT, PolicyRow, checked_python,
};

use crate::child_exit::ChildExit;
use rustix::process::Signal;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static COUNTER: AtomicU64 = AtomicU64::new(1);
const MAX_TOTAL_OUTPUT_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB
const MAX_UNICODE_CHARS: usize = 12000;

unsafe extern "C" {
    #[cfg(target_os = "macos")]
    fn fchdir(fd: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

struct ProcessGroupGuard {
    pid: i32,
    armed: bool,
}

impl ProcessGroupGuard {
    fn new(pid: u32) -> Self {
        Self {
            pid: pid as i32,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn kill_group(&mut self) {
        if self.armed {
            self.armed = false;
            if self.pid > 0 {
                unsafe {
                    kill(-self.pid, 9);
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn stop_owned(
        &mut self,
        child: &mut std::process::Child,
    ) -> std::io::Result<std::process::ExitStatus> {
        match child.try_wait() {
            Err(e) => {
                self.kill_group();
                Err(e)
            }
            Ok(Some(status)) => {
                // Python parity: the bootstrap kills the process group
                // unconditionally in its finally block. A leader that has
                // already exited can still leave same-group descendants
                // behind; killing the (possibly empty) group is a harmless
                // no-op when nothing survives.
                self.kill_group();
                Ok(status)
            }
            Ok(None) => {
                self.kill_group();
                match child.kill() {
                    Ok(()) => {
                        let cleanup_deadline = Instant::now() + Duration::from_secs(2);
                        loop {
                            if let Some(status) = child.try_wait()? {
                                self.disarm();
                                break Ok(status);
                            }
                            if Instant::now() >= cleanup_deadline {
                                break Err(std::io::Error::new(
                                    std::io::ErrorKind::TimedOut,
                                    "owned child cleanup deadline",
                                ));
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                    Err(kill_err) => match child.try_wait() {
                        Ok(Some(status)) => {
                            self.disarm();
                            Ok(status)
                        }
                        Ok(None) => Err(kill_err),
                        Err(e) => Err(e),
                    },
                }
            }
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_group();
    }
}

fn stop_watched_child(
    group: &mut ProcessGroupGuard,
    waiter: &mut ChildExit,
) -> Result<std::process::ExitStatus, String> {
    group.kill_group();
    waiter.signal(Signal::KILL);
    waiter
        .wait_within(Duration::from_secs(2), || {})
        .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?
        .ok_or_else(|| format!("{COMMAND_FAILED}: owned child cleanup deadline"))
}

fn create_exclusive_output_file(
    scratch_dir: &Path,
    prefix: &str,
) -> Result<(PathBuf, File), String> {
    let pid = std::process::id();
    for _ in 0..100 {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let now_nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let file_name = format!(".sky_{}_{}_{}_{}.out", prefix, pid, now_nanos, seq);
        let path = scratch_dir.join(file_name);

        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create_new(true).mode(0o600);
        match opts.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{}: {}", COMMAND_FAILED, e)),
        }
    }
    Err(format!(
        "{}: cannot allocate unique scratch output file",
        COMMAND_FAILED
    ))
}

fn remove_exclusive_output_file(
    scratch_root: &crate::native_fs::Root,
    path: &Path,
    held: &File,
) -> Result<(), String> {
    scratch_root
        .verify_visible_root()
        .map_err(|e| format!("{}: {}", COMMAND_FAILED, e))?;
    use std::os::unix::fs::MetadataExt;
    let held_meta = held
        .metadata()
        .map_err(|e| format!("{}: {}", COMMAND_FAILED, e))?;
    let visible_meta =
        fs::symlink_metadata(path).map_err(|e| format!("{}: {}", COMMAND_FAILED, e))?;
    if !held_meta.file_type().is_file()
        || visible_meta.file_type().is_symlink()
        || !visible_meta.file_type().is_file()
    {
        return Err(format!(
            "{}: invalid output file type on removal",
            COMMAND_FAILED
        ));
    }
    if held_meta.nlink() != 1 || visible_meta.nlink() != 1 {
        return Err(format!(
            "{}: invalid output file link count on removal",
            COMMAND_FAILED
        ));
    }
    if held_meta.dev() != visible_meta.dev() || held_meta.ino() != visible_meta.ino() {
        return Err(format!(
            "{}: output file identity mismatch on removal",
            COMMAND_FAILED
        ));
    }
    if visible_meta.dev() != scratch_root.dev {
        return Err(format!(
            "{}: scratch device mismatch on removal",
            COMMAND_FAILED
        ));
    }
    fs::remove_file(path).map_err(|e| format!("{}: {}", COMMAND_FAILED, e))?;
    Ok(())
}

fn check_execution(
    cancel: &std::sync::atomic::AtomicBool,
    deadline: crate::model_client::Deadline,
) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("CANCELLED".to_string());
    }
    if Instant::now() >= deadline {
        return Err("BUDGET_EXHAUSTED".to_string());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn probe_sandbox_backend(
    plan: &crate::command_spec::Plan,
    cancel: &std::sync::atomic::AtomicBool,
    deadline: crate::model_client::Deadline,
) -> Result<(), String> {
    check_execution(cancel, deadline)?;
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.arg("-p")
        .arg(&plan.profile)
        .arg("/bin/echo")
        .arg("sky-backend-ready");
    cmd.env_clear();
    for (k, v) in &plan.environment {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.process_group(0);

    let cwd_fd = plan.cwd_root.fd.as_raw_fd();
    unsafe {
        cmd.pre_exec(move || {
            if fchdir(cwd_fd) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd.spawn().map_err(|_| SANDBOX_UNAVAILABLE.to_string())?;
    let mut guard = ProcessGroupGuard::new(child.id());

    let start = Instant::now();
    let timeout = Duration::from_secs(5);
    let mut exited = false;

    while start.elapsed() < timeout {
        if let Err(error) = check_execution(cancel, deadline) {
            let _ = guard.stop_owned(&mut child);
            return Err(error);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                guard.disarm();
                exited = true;
                if !status.success() {
                    // This is the fixed /bin/echo probe. Never forward arbitrary stderr.
                    let mut diagnostic = Vec::new();
                    if let Some(stderr) = child.stderr.take() {
                        let _ = stderr.take(4096).read_to_end(&mut diagnostic);
                    }
                    if String::from_utf8_lossy(&diagnostic)
                        .contains("sandbox_apply: Operation not permitted")
                    {
                        return Err(format!(
                            "{SANDBOX_UNAVAILABLE}: sandbox_apply: Operation not permitted (possible nested macOS sandbox)"
                        ));
                    }
                    return Err(SANDBOX_UNAVAILABLE.to_string());
                }
                break;
            }
            Ok(None) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = guard.stop_owned(&mut child);
                return Err(SANDBOX_UNAVAILABLE.to_string());
            }
        }
    }

    if !exited {
        let _ = guard.stop_owned(&mut child);
        return Err(SANDBOX_UNAVAILABLE.to_string());
    }

    let mut stdout_buf = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_end(&mut stdout_buf);
    }
    let _ = guard.stop_owned(&mut child);

    let stdout_str = String::from_utf8_lossy(&stdout_buf);
    if stdout_str.trim() != "sky-backend-ready" {
        return Err(SANDBOX_UNAVAILABLE.to_string());
    }

    Ok(())
}

fn read_bounded_output(file: &mut File, max_bytes: usize) -> Result<(Vec<u8>, bool), String> {
    use std::io::Seek;
    file.seek(std::io::SeekFrom::Start(0))
        .map_err(|e| format!("{}: {}", COMMAND_FAILED, e))?;

    let mut buf = Vec::with_capacity(std::cmp::min(max_bytes, 65536));
    let mut chunk = [0u8; 8192];
    let mut total_read = 0usize;
    let mut truncated = false;

    loop {
        let to_read = std::cmp::min(chunk.len(), max_bytes - total_read);
        if to_read == 0 {
            let extra = file
                .read(&mut chunk[..1])
                .map_err(|e| format!("{}: {}", COMMAND_FAILED, e))?;
            if extra > 0 {
                truncated = true;
            }
            break;
        }
        let n = file
            .read(&mut chunk[..to_read])
            .map_err(|e| format!("{}: {}", COMMAND_FAILED, e))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        total_read += n;
    }

    Ok((buf, truncated))
}

pub(crate) fn truncate_unicode_lossy(bytes: &[u8], max_chars: usize) -> (String, bool) {
    // One lossy output character consumes at most four input bytes: a
    // valid scalar is at most four UTF-8 bytes, and an invalid maximal
    // subpart is never longer. Scanning enough bytes for max_chars plus
    // one sentinel character is therefore sufficient to decide whether
    // truncation occurs. Add at most three lookahead bytes so a multibyte
    // sequence crossing that byte budget is decoded by the standard lossy
    // conversion exactly as it would be in the complete input.
    let scan_len = max_chars
        .saturating_add(1)
        .saturating_mul(4)
        .saturating_add(3)
        .min(bytes.len());
    let s = String::from_utf8_lossy(&bytes[..scan_len]);
    let mut chars = s.chars();
    let mut truncated_s = String::new();
    for _ in 0..max_chars {
        let Some(ch) = chars.next() else {
            break;
        };
        truncated_s.push(ch);
    }
    if chars.next().is_some() {
        (truncated_s, true)
    } else {
        (s.into_owned(), false)
    }
}

pub fn execute(row: &PolicyRow, paths: &CommandPaths) -> Result<CommandReceipt, String> {
    execute_until(
        row,
        paths,
        &std::sync::atomic::AtomicBool::new(false),
        crate::model_client::Deadline::Unlimited,
    )
}

// Select the operator-configured backend before creating any OCI state.
pub fn execute_until(
    row: &PolicyRow,
    paths: &CommandPaths,
    cancel: &std::sync::atomic::AtomicBool,
    deadline: crate::model_client::Deadline,
) -> Result<CommandReceipt, String> {
    if crate::builtin_check::supported(&row.argv) {
        check_execution(cancel, deadline)?;
        return crate::builtin_check::run(&row.argv, &row.cwd, paths);
    }
    if std::env::var_os("SKY_STANDALONE_OCI").is_some() {
        return crate::container_engine::execute(row, paths, cancel, deadline);
    }
    #[cfg(target_os = "macos")]
    if super::uses_macos_sandbox() {
        return execute_until_macos_native(row, paths, cancel, deadline);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if std::env::var_os("SKY_HOST_CHECKS").as_deref() == Some(std::ffi::OsStr::new("1")) {
        return execute_until_host(row, paths, cancel, deadline);
    }
    use crate::json::{JsonValue as J, parse, stringify};
    use std::io::Write;
    let runtime = crate::beta_runtime::Runtime::open()?;
    let anchor = runtime.base.join("runs");
    const CLEANUP: Duration = Duration::from_secs(20);
    const PROTOCOL_LIMIT: usize = 256_000;
    check_execution(cancel, deadline)?;
    let started = Instant::now();
    let normalized = (row.argv.len() == 4 && row.argv[1] == "-I" && row.argv[2] == "-c")
        || (row.argv.len() == 5
            && row.argv[1] == "-I"
            && row.argv[2] == "-B"
            && row.argv[3] == "-c");
    if !normalized
        || row.argv[0] != "python3"
        || row
            .argv
            .iter()
            .any(|v| v.is_empty() || v.len() > 4000 || v.contains('\0'))
        || row.cwd != "."
        || !(1..=120).contains(&row.timeout)
        || !paths.extra_read.is_empty()
    {
        return Err(crate::command_spec::INVALID_COMMAND.to_string());
    }
    for path in [&paths.workspace, &paths.scratch] {
        if !path.starts_with(&anchor)
            || fs::canonicalize(path).map_err(|_| COMMAND_FAILED.to_string())? != *path
        {
            return Err(crate::command_spec::INVALID_PATH.to_string());
        }
    }
    if paths.workspace.starts_with(&paths.scratch) || paths.scratch.starts_with(&paths.workspace) {
        return Err(crate::command_spec::INVALID_PATH.to_string());
    }
    let workspace_root =
        crate::native_fs::Root::open(&paths.workspace).map_err(|_| COMMAND_FAILED.to_string())?;
    let scratch_root =
        crate::native_fs::Root::open(&paths.scratch).map_err(|_| COMMAND_FAILED.to_string())?;
    let verify = || {
        runtime
            .verify()
            .and_then(|_| workspace_root.verify_visible_root())
            .and_then(|_| scratch_root.verify_visible_root())
    };
    verify().map_err(|_| COMMAND_FAILED.to_string())?;
    let hard_end = match deadline {
        crate::model_client::Deadline::At(end) => end,
        crate::model_client::Deadline::Unlimited => {
            started + Duration::from_secs(row.timeout) + CLEANUP
        }
    };
    let work_end = std::cmp::min(
        started + Duration::from_secs(row.timeout),
        hard_end
            .checked_sub(CLEANUP)
            .ok_or_else(|| "BUDGET_EXHAUSTED".to_string())?,
    );
    let remaining = work_end
        .saturating_duration_since(Instant::now())
        .as_secs_f64();
    if remaining <= 0.0 {
        return Err("BUDGET_EXHAUSTED".to_string());
    }
    let request = stringify(&J::Object(vec![
        ("schema".into(), J::Number("1".into())),
        (
            "argv".into(),
            J::Array(row.argv.iter().cloned().map(J::String).collect()),
        ),
        ("cwd".into(), J::String(row.cwd.clone())),
        (
            "workspace".into(),
            J::String(paths.workspace.to_str().ok_or(COMMAND_FAILED)?.into()),
        ),
        (
            "scratch".into(),
            J::String(paths.scratch.to_str().ok_or(COMMAND_FAILED)?.into()),
        ),
        ("timeout".into(), J::Number(remaining.to_string())),
    ]));
    let (out_path, mut out_file) = create_exclusive_output_file(&paths.scratch, "oci_stdout")?;
    let (err_path, mut err_file) = match create_exclusive_output_file(&paths.scratch, "oci_stderr")
    {
        Ok(pair) => pair,
        Err(e) => {
            let _ = remove_exclusive_output_file(&scratch_root, &out_path, &out_file);
            return Err(e);
        }
    };
    let result = (|| -> Result<CommandReceipt, String> {
        let mut cmd = Command::new(&runtime.python);
        cmd.arg("-B")
            .arg(&runtime.helper)
            .env_clear()
            .env("PATH", &paths.scratch)
            .env("HOME", &paths.scratch)
            .env("TMPDIR", &paths.scratch)
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .current_dir(&paths.scratch)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(
                out_file
                    .try_clone()
                    .map_err(|_| COMMAND_FAILED.to_string())?,
            ))
            .stderr(Stdio::from(
                err_file
                    .try_clone()
                    .map_err(|_| COMMAND_FAILED.to_string())?,
            ))
            .process_group(0);
        verify().map_err(|_| COMMAND_FAILED.to_string())?;
        check_execution(cancel, deadline)?;
        let mut child = cmd.spawn().map_err(|_| COMMAND_FAILED.to_string())?;
        let stdin = child.stdin.take();
        let mut waiter = ChildExit::start(child);
        let mut guard = ProcessGroupGuard::new(waiter.id());
        if !stdin.is_some_and(|mut stdin| stdin.write_all(request.as_bytes()).is_ok()) {
            let _ = stop_watched_child(&mut guard, &mut waiter);
            return Err(COMMAND_FAILED.to_string());
        }
        let mut stopped: Option<(String, Instant)> = None;
        let mut forced = false;
        let status = loop {
            if let Some(status) = waiter
                .wait_within(Duration::ZERO, || guard.disarm())
                .map_err(|_| COMMAND_FAILED.to_string())?
            {
                break status;
            }
            let now = Instant::now();
            if stopped.is_none() {
                let reason = if cancel.load(Ordering::Relaxed) {
                    Some("CANCELLED")
                } else if now >= work_end {
                    Some(if work_end < started + Duration::from_secs(row.timeout) {
                        "BUDGET_EXHAUSTED"
                    } else {
                        "ROW_TIMEOUT"
                    })
                } else {
                    None
                };
                let out_size = out_file
                    .metadata()
                    .map_err(|_| COMMAND_FAILED.to_string())?
                    .len();
                let err_size = err_file
                    .metadata()
                    .map_err(|_| COMMAND_FAILED.to_string())?
                    .len();
                let reason = if out_size > PROTOCOL_LIMIT as u64 || err_size > 65536 {
                    Some(OUTPUT_LIMIT)
                } else {
                    reason
                };
                if let Some(reason) = reason {
                    // Parent/helper own container cleanup; terminate Python gracefully first.
                    waiter.signal(Signal::TERM);
                    let grace = std::cmp::min(
                        now + CLEANUP,
                        hard_end
                            .checked_sub(Duration::from_millis(100))
                            .unwrap_or(hard_end),
                    );
                    stopped = Some((reason.into(), grace));
                }
            }
            if let Some((_, grace)) = &stopped
                && now >= *grace
                && !forced
            {
                guard.kill_group();
                waiter.signal(Signal::KILL);
                forced = true;
            }
            if now >= hard_end {
                guard.kill_group();
                waiter.signal(Signal::KILL);
                return Err(COMMAND_FAILED.to_string());
            }
            if let Some(status) = waiter
                .wait_within(
                    std::cmp::min(
                        Duration::from_millis(20),
                        hard_end.saturating_duration_since(now),
                    ),
                    || guard.disarm(),
                )
                .map_err(|_| COMMAND_FAILED.to_string())?
            {
                break status;
            }
        };
        verify().map_err(|_| COMMAND_FAILED.to_string())?;
        if forced {
            return Err(COMMAND_FAILED.to_string());
        }
        if let Some((reason, _)) = stopped {
            return match reason.as_str() {
                "ROW_TIMEOUT" => Ok(CommandReceipt {
                    exit_code: None,
                    timed_out: true,
                    wall_seconds: started.elapsed().as_secs_f64(),
                    stdout: String::new(),
                    stderr: String::new(),
                    output_truncated: false,
                }),
                _ => Err(reason),
            };
        }
        check_execution(cancel, deadline)?;
        if !status.success() {
            return Err(COMMAND_FAILED.to_string());
        }
        let (raw, truncated) = read_bounded_output(&mut out_file, PROTOCOL_LIMIT)?;
        let (_, stderr_truncated) = read_bounded_output(&mut err_file, 65536)?;
        if truncated || stderr_truncated {
            return Err(OUTPUT_LIMIT.to_string());
        }
        let text = std::str::from_utf8(&raw).map_err(|_| COMMAND_FAILED.to_string())?;
        let value = parse(text).map_err(|_| COMMAND_FAILED.to_string())?;
        if value.as_object().ok_or(COMMAND_FAILED)?.len() != 6 {
            return Err(COMMAND_FAILED.to_string());
        }
        let exit_code = match value.get("exit_code").ok_or(COMMAND_FAILED)? {
            J::Null => None,
            v => Some(
                i32::try_from(v.as_i64().ok_or(COMMAND_FAILED)?)
                    .map_err(|_| COMMAND_FAILED.to_string())?,
            ),
        };
        let timed_out = value
            .get("timed_out")
            .and_then(J::as_bool)
            .ok_or(COMMAND_FAILED)?;
        let wall_seconds = value
            .get("wall_seconds")
            .and_then(J::as_f64)
            .ok_or(COMMAND_FAILED)?;
        if !wall_seconds.is_finite() || wall_seconds < 0.0 {
            return Err(COMMAND_FAILED.to_string());
        }
        let stdout = value
            .get("stdout")
            .and_then(J::as_str)
            .ok_or(COMMAND_FAILED)?;
        let stderr = value
            .get("stderr")
            .and_then(J::as_str)
            .ok_or(COMMAND_FAILED)?;
        let output_truncated = value
            .get("output_truncated")
            .and_then(J::as_bool)
            .ok_or(COMMAND_FAILED)?;
        if stdout.len().saturating_add(stderr.len()) > MAX_TOTAL_OUTPUT_BYTES as usize {
            return Err(OUTPUT_LIMIT.to_string());
        }
        let (stdout, _) = truncate_unicode_lossy(stdout.as_bytes(), MAX_UNICODE_CHARS);
        let (stderr, _) = truncate_unicode_lossy(stderr.as_bytes(), MAX_UNICODE_CHARS);
        Ok(CommandReceipt {
            exit_code,
            timed_out,
            wall_seconds: started.elapsed().as_secs_f64(),
            stdout,
            stderr,
            output_truncated,
        })
    })();
    let cleanup_out = remove_exclusive_output_file(&scratch_root, &out_path, &out_file);
    let cleanup_err = remove_exclusive_output_file(&scratch_root, &err_path, &err_file);
    cleanup_out?;
    cleanup_err?;
    result
}

/// Host adapter for the draft launcher. Opt-in via SKY_HOST_CHECKS=1.
/// Runs the sealed raw argv in a disposable copy, with no shell and no
/// container engine. It exists so the non-native model backend can verify
/// host checks without Docker or Podman. This is an unsandboxed draft path;
/// macOS can opt into the core Seatbelt path instead.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) fn execute_until_host(
    row: &PolicyRow,
    paths: &CommandPaths,
    cancel: &std::sync::atomic::AtomicBool,
    deadline: crate::model_client::Deadline,
) -> Result<CommandReceipt, String> {
    check_execution(cancel, deadline)?;
    let workspace_root = crate::native_fs::Root::open(&paths.workspace)
        .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;
    workspace_root
        .verify_visible_root()
        .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;
    let scratch_root = crate::native_fs::Root::open(&paths.scratch)
        .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;
    scratch_root
        .verify_visible_root()
        .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;

    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    use std::os::unix::fs::DirBuilderExt;
    let dir = paths
        .scratch
        .join(format!(".sky_host_{}_{}", std::process::id(), seq));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(|e| e.to_string())?;
    let scratch = DisposableCheckTree(dir);
    let work_copy = scratch.0.join("work");
    fs::create_dir(&work_copy).map_err(|e| e.to_string())?;
    let (mut bytes, mut entries) = (0, 0);
    copy_check_tree(
        &workspace_root,
        Path::new(""),
        &work_copy,
        &mut bytes,
        &mut entries,
        cancel,
        deadline,
    )?;
    let cwd = if row.cwd == "." {
        work_copy.clone()
    } else {
        work_copy.join(&row.cwd)
    };
    if !cwd.is_dir() {
        return Err(format!("{COMMAND_FAILED}: check cwd does not exist"));
    }

    let home = scratch.0.join("home");
    fs::create_dir_all(&home).map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;
    let tmp = home.join("tmp");
    fs::create_dir_all(&tmp).map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;

    let python = match std::env::var_os("SKY_NATIVE_PYTHON") {
        Some(path) => checked_python(Path::new(&path))?.to_owned(),
        None => [
            "/opt/homebrew/bin/python3",
            "/usr/local/bin/python3",
            "/usr/bin/python3",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| checked_python(path).is_ok())
        .ok_or_else(|| format!("{COMMAND_FAILED}: python3 not found for host check"))?,
    };

    let (_, stdout_file) = create_exclusive_output_file(&scratch.0, "stdout")?;
    let (_, stderr_file) = create_exclusive_output_file(&scratch.0, "stderr")?;
    let mut stdout_read = stdout_file
        .try_clone()
        .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;
    let mut stderr_read = stderr_file
        .try_clone()
        .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;

    let mut cmd = Command::new(python);
    cmd.args(&row.argv[1..])
        .current_dir(&cwd)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin")
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env("LANG", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .process_group(0);

    // Bound output growth while the child runs, not just when reading
    // back. Like the Python runtime, no process-wide file-size limit is
    // applied: legitimate check artifacts may exceed the output cap, and
    // only captured stdout/stderr are bounded (combined, below).
    let started = Instant::now();
    let timeout = Duration::from_secs(row.timeout);
    let child = cmd.spawn().map_err(|e| format!("{COMMAND_FAILED}: {e}"))?;
    let mut waiter = ChildExit::start(child);
    let mut group = ProcessGroupGuard::new(waiter.id());
    let mut timed_out = false;
    let status = loop {
        if let Err(error) = check_execution(cancel, deadline) {
            let _ = stop_watched_child(&mut group, &mut waiter);
            return Err(error);
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            let _ = stop_watched_child(&mut group, &mut waiter);
            break None;
        }
        // stdout and stderr share one combined cap, exactly like
        // the macOS native path: a runaway writer is stopped while
        // it runs, not just measured after the fact.
        let out_len = stdout_read
            .metadata()
            .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?
            .len();
        let err_len = stderr_read
            .metadata()
            .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?
            .len();
        if out_len
            .checked_add(err_len)
            .is_none_or(|total| total > MAX_TOTAL_OUTPUT_BYTES)
        {
            let _ = stop_watched_child(&mut group, &mut waiter);
            return Err(OUTPUT_LIMIT.to_string());
        }
        // Exit-aware wait in place of the 20 ms poll sleep: the output
        // monitoring cadence is unchanged. Stop descendants before
        // releasing the group leader's PID even on a normal exit.
        if let Some(status) = waiter
            .wait_within(Duration::from_millis(20), || group.kill_group())
            .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?
        {
            break Some(status);
        }
    };
    // Deterministic over-cap disposition: captured sizes are monotonic, so
    // the final measurement is exact even when a fast writer finished
    // before the 20 ms poll could notice. Timeout classification takes
    // precedence, matching the Python runtime's reason ordering.
    if !timed_out {
        let final_out = stdout_read
            .metadata()
            .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?
            .len();
        let final_err = stderr_read
            .metadata()
            .map_err(|e| format!("{COMMAND_FAILED}: {e}"))?
            .len();
        if final_out
            .checked_add(final_err)
            .is_none_or(|total| total > MAX_TOTAL_OUTPUT_BYTES)
        {
            return Err(OUTPUT_LIMIT.to_string());
        }
    }
    let (stdout_bytes, out_truncated) =
        read_bounded_output(&mut stdout_read, MAX_TOTAL_OUTPUT_BYTES as usize)?;
    let remaining_limit = (MAX_TOTAL_OUTPUT_BYTES as usize).saturating_sub(stdout_bytes.len());
    let (stderr_bytes, err_truncated) = read_bounded_output(&mut stderr_read, remaining_limit)?;
    let (stdout, _) = truncate_unicode_lossy(&stdout_bytes, MAX_UNICODE_CHARS);
    let (stderr, _) = truncate_unicode_lossy(&stderr_bytes, MAX_UNICODE_CHARS);
    Ok(CommandReceipt {
        exit_code: status.and_then(|s| s.code()),
        timed_out,
        wall_seconds: started.elapsed().as_secs_f64(),
        stdout,
        stderr,
        output_truncated: out_truncated || err_truncated,
    })
}

mod check_tree;
use check_tree::{DisposableCheckTree, copy_check_tree};
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(super) use macos::execute_until_macos_native;
