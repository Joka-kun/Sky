//! Native Windows CLI and MCP. Only the check process runs in Linux.
//! Reuse Sky's verified OCI boundary, including its tar transport, timeout and cleanup.
use crate::types::{CheckResult, SkyError, SkyResult};
use sky::command::{CommandPaths, CommandReceipt};
use sky::container_engine;
use sky::model_client::Deadline;
use sky::native_fs::Root;
use sky::sealed::PolicyRow;
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const PIPE: &str = "npipe:////./pipe/dockerDesktopLinuxEngine";
// Official Python 3.12 slim bookworm. Never resolve a floating tag at runtime.
const IMAGE: &str = "docker.io/library/python@sha256:44cf1793efa7c7a476bb0f2cff81443f4a072c90c1cb127e2924933daa3e8c64";
const PREFLIGHT: Duration = Duration::from_secs(8);

/// Windows PowerShell 5.1 decodes native pipelines using the console code page.
/// Escape non-ASCII JSON string contents as UTF-16 units, preserving surrogate
/// pairs and existing JSON escapes without mutating the user's console settings.
pub fn pipe_json(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    use std::fmt::Write;
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    let mut output = String::with_capacity(text.len());
    for unit in text.encode_utf16() {
        if unit <= 0x7f {
            output.push(unit as u8 as char);
        } else {
            write!(output, "\\u{unit:04x}").expect("writing to a string");
        }
    }
    Cow::Owned(output)
}

pub fn default_base() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("sky-turbo"))
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .map(|p| p.join("sky-turbo"))
        })
        .unwrap_or_default()
}

pub fn is_reparse(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & 0x400 != 0
}

pub fn open_base(base: &Path) -> Result<Root, String> {
    let (_, leaf) = sky::private_state::validate_lexical_path(base)?;
    let parent = Root::open(base.parent().ok_or("missing base parent")?)?;
    // Opens or creates, verifies a protected owner-only ACL, never changes an existing ACL.
    parent.ensure_private_directory(leaf)?;
    let root = Root::open(base)?;
    for entry in [
        "runs",
        "sky.db",
        "sky.db-wal",
        "sky.db-shm",
        "sky.db-journal",
        "auth",
        r"auth\chatgpt.json",
        "config.json",
        "bin",
    ] {
        match base.join(entry).symlink_metadata() {
            Ok(meta) if is_reparse(&meta) => return Err(format!("Reparse point in {entry}")),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => {}
        }
    }
    if base.join(r"bin\sky-rs.exe").exists() {
        return Err("Use a separate directory from standard Sky".into());
    }
    Ok(root)
}

pub fn image() -> String {
    std::env::var_os("SKY_TURBO_IMAGE")
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| IMAGE.into())
}

fn profile(end: Instant) -> Result<String, String> {
    let directory = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("Missing ProgramFiles for Docker Desktop")?;
    let docker = directory.join(r"Docker\Docker\resources\bin\docker.exe");
    let pin = image();
    container_engine::provision_until("docker", &docker, PIPE, &pin, false, end)
        .map(|doc| doc.to_string())
}

// Refuse delegation before contacting a provider. The POSIX trusted-host and
// persistent-interpreter switches have no meaning on Windows.
pub fn use_sandbox(_requested: bool) -> SkyResult<bool> {
    profile(Instant::now() + PREFLIGHT).map_err(|e| {
        SkyError::InvalidContract(format!(
            "Windows checks unavailable ({e}). Start Docker Desktop in Linux mode and install the pinned image. Default: docker pull {IMAGE}"
        ))
    })?;
    Ok(true)
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, String> {
        let mut nonce = [0; 16];
        sky::secutil::fill_random(&mut nonce)?;
        let name = format!("sky-turbo-{}", sky::sha256::hex(&nonce));
        let temp: PathBuf = std::env::temp_dir().components().collect();
        Root::open(&temp)?.create_private_child(&name)?;
        Ok(Self(temp.join(name)))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn execute(workspace: &Path, argv: Vec<String>, timeout_ms: u64) -> SkyResult<CheckResult> {
    let start = Instant::now();
    let end = start + Duration::from_millis(timeout_ms);
    let run = || -> Result<CommandReceipt, String> {
        let config = profile(end.min(start + PREFLIGHT))?;
        let scratch = Scratch::new()?;
        let file = scratch.0.join("engine.json");
        crate::workspace::new_file(&file, config.as_bytes()).map_err(|e| e.to_string())?;
        container_engine::execute_profile(
            &PolicyRow {
                id: "turbo".into(),
                argv,
                cwd: ".".into(),
                timeout: timeout_ms.div_ceil(1000).clamp(1, 120),
            },
            &CommandPaths {
                workspace: workspace.to_path_buf(),
                scratch: scratch.0.clone(),
                extra_read: vec![],
            },
            &AtomicBool::new(false),
            Deadline::At(end),
            &file,
        )
    };
    let mut check = CheckResult {
        id: String::new(),
        command: String::new(),
        exit_code: -1,
        passed: false,
        timed_out: false,
        elapsed_ms: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    match run() {
        Ok(result) => {
            check.timed_out = result.timed_out;
            check.exit_code = i64::from(result.exit_code.unwrap_or(-1));
            check.passed = !check.timed_out && !result.output_truncated && check.exit_code == 0;
            check.stdout = result.stdout;
            check.stderr = result.stderr;
            if result.output_truncated {
                check
                    .stderr
                    .push_str("\nCheck output exceeded capture limit");
            }
        }
        Err(e) if matches!(e.as_str(), "BUDGET_EXHAUSTED" | "ROW_TIMEOUT") => {
            check.timed_out = true;
            check.stderr = "Docker check timed out".into();
        }
        Err(e) => return Err(SkyError::Io(format!("Docker check failed: {e}"))),
    }
    check.elapsed_ms = start.elapsed().as_millis() as u64;
    Ok(check)
}

pub fn run_check(
    id: &str,
    command: &str,
    cwd: &Path,
    timeout_ms: u64,
    _enable_sandbox: bool,
) -> SkyResult<CheckResult> {
    let mut result = execute(
        cwd,
        vec!["/bin/sh".into(), "-c".into(), command.into()],
        timeout_ms,
    )?;
    result.id = id.into();
    result.command = command.into();
    Ok(result)
}

pub fn run_compute_python(
    code: &str,
    inputs: &crate::workspace::ComputeInputs,
    timeout_ms: u64,
) -> SkyResult<(bool, String, String, u64)> {
    let result = execute(
        inputs.directory(),
        vec![
            "python3".into(),
            "-I".into(),
            "-B".into(),
            "-c".into(),
            code.into(),
        ],
        timeout_ms,
    )?;
    Ok((
        result.passed,
        result.stdout,
        result.stderr,
        result.elapsed_ms,
    ))
}
