use crate::store::{lookup_check_cache, store_check_cache};
use crate::types::{CheckResult, SkyError, SkyResult};
use crate::workspace::{ComputeInputs, Workspace, check_cache_key};
#[cfg(not(windows))]
use std::io::Read;
use std::path::Path;
#[cfg(not(windows))]
use std::process::{Command, Stdio};
#[cfg(not(windows))]
use std::time::{Duration, Instant};

#[cfg(windows)]
pub use crate::windows::{run_check, use_sandbox};

pub fn engine_name() -> SkyResult<&'static str> {
    match use_sandbox(false)? {
        true if cfg!(windows) => Ok("docker-desktop"),
        true => Ok("macos-seatbelt"),
        false => Ok("trusted-host"),
    }
}

#[cfg(not(windows))]
const OUTPUT_LIMIT: u64 = 128 * 1024;
#[cfg(not(windows))]
pub const CHECK_PATH: &str = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin";

#[cfg(not(windows))]
pub fn trusted_host() -> bool {
    std::env::var("SKY_TURBO_TRUSTED_HOST").as_deref() == Ok("1")
}

#[cfg(not(windows))]
pub fn use_sandbox(requested: bool) -> SkyResult<bool> {
    if !requested && trusted_host() {
        return Ok(false);
    }
    if cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").is_file() {
        return Ok(true);
    }
    Err(SkyError::InvalidContract("Turbo requires macOS Seatbelt or an explicitly trusted, isolated POSIX host (SKY_TURBO_TRUSTED_HOST=1)".into()))
}

#[cfg(not(windows))]
fn child_command(cwd: &Path, sandbox: bool, program: &str) -> SkyResult<Command> {
    let cwd = cwd
        .canonicalize()
        .map_err(|e| SkyError::Io(e.to_string()))?;
    let mut cmd = if sandbox {
        // Read-only candidate for checks or a separate Read-only snapshot for compute.
        // Pass the path as a parameter, never interpolate it into policy code.
        let profile = r#"(version 1)
(deny default)
(allow process-exec* process-fork sysctl-read file-read-metadata)
(allow process-info* (target same-sandbox))
(allow file-read* (literal "/") (literal "/dev/null") (literal "/dev/random") (literal "/dev/urandom")
    (subpath "/System") (subpath "/bin") (subpath "/sbin")
    (subpath "/usr/bin") (subpath "/usr/sbin") (subpath "/usr/lib") (subpath "/usr/libexec") (subpath "/usr/share")
    (subpath "/Library/Apple") (subpath "/Library/Frameworks") (subpath "/Library/Developer/CommandLineTools")
    (subpath "/usr/local/bin") (subpath "/usr/local/lib") (subpath "/usr/local/Cellar") (subpath "/usr/local/Frameworks")
    (subpath "/opt/homebrew/bin") (subpath "/opt/homebrew/Cellar") (subpath "/opt/homebrew/lib")
    (subpath "/opt/homebrew/Frameworks") (subpath "/private/var/db/dyld"))
(allow file-read* (subpath (param "WORK")))
(allow file-write* (literal "/dev/null"))
"#;
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.arg("-D")
            .arg(format!("WORK={}", cwd.display()))
            .arg("-p")
            .arg(profile)
            .arg(program);
        c
    } else {
        Command::new(program)
    };
    cmd.current_dir(&cwd)
        .env_clear()
        .env("PATH", CHECK_PATH)
        .env("HOME", &cwd)
        .env("LANG", "en_US.UTF-8")
        .env("PYTHONDONTWRITEBYTECODE", "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    Ok(cmd)
}

#[cfg(not(windows))]
pub fn terminate(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(windows))]
fn drain(mut pipe: impl Read) -> std::io::Result<String> {
    let mut buf = Vec::new();
    pipe.by_ref().take(OUTPUT_LIMIT + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > OUTPUT_LIMIT {
        std::io::copy(&mut pipe, &mut std::io::sink())?;
        return Err(std::io::Error::other("process output exceeds 128 KiB"));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(not(windows))]
fn run_process_with_timeout(
    mut cmd: Command,
    timeout_ms: u64,
) -> SkyResult<(i64, bool, u64, String, String)> {
    let start = Instant::now();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| SkyError::Io(format!("failed to spawn process: {e}")))?;

    let stdout_pipe = child.stdout.take().expect("piped stdout");
    let stderr_pipe = child.stderr.take().expect("piped stderr");
    let out_handle = std::thread::spawn(move || drain(stdout_pipe));
    let err_handle = std::thread::spawn(move || drain(stderr_pipe));
    let deadline = start + Duration::from_millis(timeout_ms);
    let mut poll_ms = 1;
    let status = loop {
        if Instant::now() >= deadline {
            terminate(&mut child);
            return Ok((
                -1,
                true,
                start.elapsed().as_millis() as u64,
                String::new(),
                "time limit exceeded".into(),
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) if out_handle.is_finished() && err_handle.is_finished() => {
                break status;
            }
            Err(e) => {
                terminate(&mut child);
                return Err(SkyError::Io(format!("wait: {e}")));
            }
            _ => {
                std::thread::sleep(Duration::from_millis(poll_ms));
                poll_ms = (poll_ms * 2).min(5);
            }
        }
    };
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let collect = |handle: std::thread::JoinHandle<std::io::Result<String>>| {
        handle
            .join()
            .map_err(|_| SkyError::Io("capture failed".into()))?
            .map_err(|e| SkyError::Io(e.to_string()))
    };
    let stdout = collect(out_handle)?;
    let stderr = collect(err_handle)?;
    let timed_out = false;
    let exit_code = status.code().map(i64::from).unwrap_or(-1);
    Ok((exit_code, timed_out, elapsed_ms, stdout, stderr))
}

#[cfg(not(windows))]
pub fn run_check(
    id: &str,
    command: &str,
    cwd: &Path,
    timeout_ms: u64,
    enable_sandbox: bool,
) -> SkyResult<CheckResult> {
    let sandbox = use_sandbox(enable_sandbox)?;
    // The persistent interpreter is available only for trusted inline checks,
    // never for model-supplied compute. A timed out check is never retried.
    if !sandbox
        && std::env::var("SKY_TURBO_WARM_PYTHON").as_deref() == Ok("1")
        && let Some((pypath, code)) = crate::warm_py::parse_inline_python_check(command)
    {
        let (exit_code, elapsed_ms, stdout, stderr) =
            crate::warm_py::run_warm_python(&code, cwd, &pypath, timeout_ms)?;
        return Ok(CheckResult {
            id: id.to_string(),
            command: command.to_string(),
            exit_code,
            passed: exit_code == 0,
            timed_out: exit_code == -1,
            elapsed_ms,
            stdout,
            stderr,
        });
    }

    let mut cmd = child_command(cwd, sandbox, "/bin/sh")?;
    cmd.arg("-c").arg(command);
    let (exit_code, timed_out, elapsed_ms, stdout, stderr) =
        run_process_with_timeout(cmd, timeout_ms)?;
    let passed = !timed_out && exit_code == 0;
    Ok(CheckResult {
        id: id.to_string(),
        command: command.to_string(),
        exit_code,
        passed,
        timed_out,
        elapsed_ms,
        stdout,
        stderr,
    })
}

/// Compute on copies of the resolved read grants. Even an empty input set
/// gets its own working directory, independent of the verification tree.
pub fn run_compute_python(
    code: &str,
    ws: &Workspace,
    timeout_ms: u64,
) -> SkyResult<(bool, String, String, u64)> {
    let inputs = ComputeInputs::from_workspace(ws)?;
    #[cfg(windows)]
    {
        crate::windows::run_compute_python(code, &inputs, timeout_ms)
    }
    #[cfg(not(windows))]
    {
        let sandbox = use_sandbox(ws.contract.enable_sandbox)?;
        run_posix_python(code, &inputs, timeout_ms, sandbox)
    }
}

#[cfg(not(windows))]
fn run_posix_python(
    code: &str,
    inputs: &ComputeInputs,
    timeout_ms: u64,
    sandbox: bool,
) -> SkyResult<(bool, String, String, u64)> {
    let python = CHECK_PATH
        .split(':')
        .map(|dir| Path::new(dir).join("python3"))
        .find(|p| p.is_file())
        .ok_or_else(|| SkyError::Io("python3 unavailable".into()))?;
    let mut cmd = child_command(inputs.directory(), sandbox, &python.to_string_lossy())?;
    cmd.args(["-I", "-B", "-c", code]);
    let (exit_code, timed_out, elapsed_ms, stdout, stderr) =
        run_process_with_timeout(cmd, timeout_ms)?;
    Ok((!timed_out && exit_code == 0, stdout, stderr, elapsed_ms))
}

pub fn run_all_checks_sequential(
    checks: &[String],
    cwd: &Path,
    timeout_ms: u64,
    enable_sandbox: bool,
) -> SkyResult<Vec<CheckResult>> {
    let mut out = Vec::with_capacity(checks.len());
    for (i, cmd) in checks.iter().enumerate() {
        out.push(run_check(
            &format!("check_{}", i + 1),
            cmd,
            cwd,
            timeout_ms,
            enable_sandbox,
        )?);
    }
    Ok(out)
}

/// Runs multiple verification checks concurrently via `std::thread::scope`, preserving order.
pub fn run_all_checks_parallel(
    checks: &[String],
    cwd: &Path,
    timeout_ms: u64,
    enable_sandbox: bool,
) -> SkyResult<Vec<CheckResult>> {
    if checks.len() <= 1 {
        return run_all_checks_sequential(checks, cwd, timeout_ms, enable_sandbox);
    }
    std::thread::scope(|s| {
        let handles: Vec<_> = checks
            .iter()
            .enumerate()
            .map(|(i, cmd)| {
                s.spawn(move || {
                    run_check(
                        &format!("check_{}", i + 1),
                        cmd,
                        cwd,
                        timeout_ms,
                        enable_sandbox,
                    )
                })
            })
            .collect();
        let mut out = Vec::with_capacity(handles.len());
        for h in handles {
            let res = h
                .join()
                .map_err(|_| SkyError::Io("check worker thread panicked".into()))??;
            out.push(res);
        }
        Ok(out)
    })
}

pub fn run_checks_cached(
    checks: &[String],
    cwd: &Path,
    timeout_ms: u64,
    enable_sandbox: bool,
    workspace_fp: &str,
    db_path: &Path,
    now_ns: u64,
) -> SkyResult<(Vec<CheckResult>, u64)> {
    let mut cached_slots: Vec<Option<CheckResult>> = Vec::with_capacity(checks.len());
    let mut missing_cmds: Vec<String> = Vec::new();
    let mut missing_positions: Vec<usize> = Vec::new();
    let mut hits = 0u64;

    for (i, cmd) in checks.iter().enumerate() {
        let key = check_cache_key(cmd, workspace_fp);
        if let Ok(Some(hit)) = lookup_check_cache(db_path, &key)
            && hit.passed
            && hit.command == *cmd
        {
            cached_slots.push(Some(hit));
            hits += 1;
        } else {
            cached_slots.push(None);
            missing_cmds.push(cmd.clone());
            missing_positions.push(i);
        }
    }

    let fresh = if missing_cmds.is_empty() {
        Vec::new()
    } else {
        run_all_checks_parallel(&missing_cmds, cwd, timeout_ms, enable_sandbox)?
    };

    for (k, res) in fresh.iter().enumerate() {
        let pos = missing_positions[k];
        let key = check_cache_key(&checks[pos], workspace_fp);
        if res.passed {
            let _ = store_check_cache(db_path, &key, res, now_ns);
        }
    }

    let mut out = Vec::with_capacity(checks.len());
    let mut fresh_iter = fresh.into_iter();
    for (i, slot) in cached_slots.into_iter().enumerate() {
        let mut r = match slot {
            Some(mut c) => {
                c.elapsed_ms = 0;
                c
            }
            None => fresh_iter.next().unwrap(),
        };
        r.id = format!("check_{}", i + 1);
        out.push(r);
    }
    Ok((out, hits))
}

pub fn all_checks_passed(results: &[CheckResult]) -> bool {
    !results.is_empty() && results.iter().all(|r| r.passed)
}
