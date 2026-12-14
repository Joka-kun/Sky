// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{Report, events};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const IO_ERROR: &str = "AGY_IO_FAILED";
const PROMPT: &str = "Read SKY-BRIEF.md in this directory and complete that task here. Edit only the granted files. Do not run commands, access other directories, use a browser, MCP, or delegate. Sky will run the acceptance checks.";

fn capture(
    pipe: impl Read + Send + 'static,
    limit: u64,
) -> Receiver<Result<Vec<u8>, &'static str>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| IO_ERROR)
            .and({
                if bytes.len() as u64 > limit {
                    Err("AGY_OUTPUT_LIMIT")
                } else {
                    Ok(bytes)
                }
            });
        let _ = tx.send(result);
    });
    rx
}

fn stop(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        let _ = kill_process_group(Pid::from_child(child), Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn invoke(
    exe: &Path,
    cwd: &Path,
    model: &str,
    report: &mut Report,
    deadline: Instant,
    cancelled: impl Fn() -> bool,
) -> Result<(), String> {
    let mut command = Command::new(exe);
    command
        .current_dir(cwd)
        .env_clear()
        .args([
            "--model",
            model,
            "--mode",
            "accept-edits",
            "--sandbox",
            "--output-format",
            "stream-json",
            "--print",
            PROMPT,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in [
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "PATH",
        "TMPDIR",
        "XDG_RUNTIME_DIR",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let check = || {
        if cancelled() {
            Err("CANCELLED")
        } else if Instant::now() >= deadline {
            Err("DEADLINE_EXCEEDED")
        } else {
            Ok(())
        }
    };
    check()?;
    let mut child = command.spawn().map_err(|_| "AGY_LAUNCH_FAILED")?;
    report.started = true;
    let stdout = capture(child.stdout.take().ok_or(IO_ERROR)?, 8 << 20);
    let stderr = capture(child.stderr.take().ok_or(IO_ERROR)?, 256 << 10);
    let mut streams = [None, None];
    let status = loop {
        if let Err(e) = check() {
            stop(&mut child);
            return Err(e.into());
        }
        for (slot, reader) in streams.iter_mut().zip([&stdout, &stderr]) {
            if slot.is_none()
                && let Ok(data) = reader.try_recv()
            {
                match data {
                    Ok(bytes) => *slot = Some(bytes),
                    Err(e) => {
                        stop(&mut child);
                        return Err(e.into());
                    }
                }
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                stop(&mut child);
                return Err(IO_ERROR.into());
            }
        }
    };
    let finish =
        |cached: Option<Vec<u8>>, reader: Receiver<Result<Vec<u8>, &'static str>>| match cached {
            Some(data) => Ok(data),
            None => reader
                .recv_timeout(Duration::from_secs(1))
                .map_err(|_| IO_ERROR)?,
        };
    let [out, err] = streams;
    let out = finish(out, stdout)?;
    let err = finish(err, stderr)?;
    let parsed = events::parse(&out, cwd, model, report);
    if (!status.success() || parsed.is_err()) && events::quota(&err) {
        return Err("AGY_QUOTA_EXHAUSTED".into());
    }
    parsed?;
    if !status.success() {
        return Err("AGY_AGENT_FAILED".into());
    }
    report.success = true;
    Ok(())
}
