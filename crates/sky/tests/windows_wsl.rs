// SPDX-License-Identifier: MPL-2.0
//! Opt-in native Windows acceptance against a configured WSL2 Python image.
#![cfg(windows)]

use sky::{
    command::CommandPaths,
    container_engine::{Engine, execute_profile},
    model_client::Deadline,
    sealed::PolicyRow,
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Only observe test commands. All removals must go through Sky's owner check.
fn state(engine: &Engine, marker: &str) -> Option<String> {
    let ps = engine
        .command()
        .args([
            "ps",
            "-a",
            "--no-trunc",
            "--filter",
            "label=sky.owner",
            "--format",
            "{{.State}} {{.Command}}",
        ])
        .output()
        .unwrap();
    assert!(ps.status.success());
    String::from_utf8_lossy(&ps.stdout)
        .lines()
        .find(|line| line.contains(marker))
        .and_then(|line| line.split_whitespace().next())
        .map(str::to_owned)
}

fn wait_running(engine: &Engine, marker: &str) {
    let start = Instant::now();
    while state(engine, marker).as_deref() != Some("running") {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "check failed to start"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "requires SKY_WSL_TEST_PROFILE pointing to a WSL2 runtime/engine.json with Python 3"]
fn wsl_binary_archive_exit_timeout_and_owner_scoped_cancel() {
    let profile = PathBuf::from(std::env::var_os("SKY_WSL_TEST_PROFILE").unwrap());
    let text = sky::contract::read_control_file(&profile).unwrap();
    let engine = Engine::load(&sky::json::parse_control(&text).unwrap()).unwrap();
    assert!(engine.wsl_distribution().is_some());
    let tag = format!("sky-wsl-{}", std::process::id());
    let root = std::env::temp_dir().join(&tag);
    fs::create_dir(&root).unwrap();
    let _scratch = Scratch(root.clone());
    let paths = CommandPaths {
        workspace: root.join("workspace"),
        scratch: root.join("scratch"),
        extra_read: Vec::new(),
    };
    fs::create_dir(&paths.workspace).unwrap();
    fs::create_dir(&paths.scratch).unwrap();
    let bytes: Vec<u8> = (0..=255).cycle().take(1024 * 1024).collect();
    fs::write(paths.workspace.join("input.bin"), bytes).unwrap();
    let run = |marker: &str, code: &str, timeout: u64, cancel: &AtomicBool| {
        let row = PolicyRow {
            id: "check".into(),
            cwd: ".".into(),
            timeout,
            argv: vec![
                "python3".into(),
                "-I".into(),
                "-c".into(),
                code.into(),
                marker.into(),
            ],
        };
        execute_profile(&row, &paths, cancel, Deadline::Unlimited, &profile)
    };
    let live = AtomicBool::new(false);
    let check = run(
        &tag,
        r#"import os, sys
assert open("input.bin", "rb").read() == bytes(range(256)) * 4096
assert os.getuid() == 65534 and "DOCKER_HOST" not in os.environ
print("archive ok")
print("check failed", file=sys.stderr)
sys.exit(7)"#,
        30,
        &live,
    )
    .unwrap();
    assert_eq!(check.exit_code, Some(7));
    assert_eq!(check.stdout, "archive ok\n");
    assert_eq!(check.stderr, "check failed\n");
    assert_eq!(state(&engine, &tag), None);

    let sentinel = format!("{tag}-control");
    let victim = format!("{tag}-cancel");
    let slow = format!("{tag}-timeout");
    let stop_control = AtomicBool::new(false);
    let stop_check = AtomicBool::new(false);
    let sleep = "import time; time.sleep(60)";
    thread::scope(|scope| {
        let control = scope.spawn(|| run(&sentinel, sleep, 60, &stop_control));
        wait_running(&engine, &sentinel);
        let other = scope.spawn(|| run(&victim, sleep, 60, &stop_check));
        wait_running(&engine, &victim);
        stop_check.store(true, Ordering::Release);
        assert_eq!(other.join().unwrap().unwrap_err(), "CANCELLED");
        assert_eq!(state(&engine, &victim), None);
        assert_eq!(state(&engine, &sentinel).as_deref(), Some("running"));
        let timeout = run(
            &slow,
            "import time; print('started', flush=True); time.sleep(60)",
            5,
            &live,
        )
        .unwrap();
        assert!(timeout.timed_out && timeout.stdout.contains("started"));
        assert_eq!(state(&engine, &slow), None);
        assert_eq!(state(&engine, &sentinel).as_deref(), Some("running"));
        stop_control.store(true, Ordering::Release);
        assert_eq!(control.join().unwrap().unwrap_err(), "CANCELLED");
    });
    assert_eq!(state(&engine, &tag), None);
}
