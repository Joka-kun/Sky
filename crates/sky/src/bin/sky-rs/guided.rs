//! Guided project integration and a disposable, verified MCP demo.

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use sky::json::{self, JsonValue};

use super::util::{self, n, obj, s, strings};
use super::{Opts, VERSION, agent, config, engine, project_config, unique_id};

const MCP_TIMEOUT_SECONDS: u64 = 20;
use sky::mcp_server::TERMINAL_TOOL_TIMEOUT_SECONDS;
const MIN_RUN_DISK_BYTES: u64 = 5 * 1024 * 1024 * 1024;

fn rpc(id: u64, method: &str, params: JsonValue) -> String {
    json::stringify(&obj(vec![
        ("jsonrpc", s("2.0")),
        ("id", n(id)),
        ("method", s(method)),
        ("params", params),
    ]))
}

/// Launch the verified binary in the operator-selected installation. The public
/// MCP settings may be displayed to clients but do not select this executable.
///
/// This compact helper is retained for the benchmark, which starts exactly one
/// short-lived operation per connection. The guided flows below use
/// [`McpClient`], which keeps stdin open while a long-running job is active.
pub(super) fn call(
    base: &Path,
    registration: &JsonValue,
    tool: &str,
    arguments: JsonValue,
) -> Result<JsonValue, String> {
    let policy = util::require_str(registration, "policy")?;
    let sha = util::require_str(registration, "policy_sha256")?;
    let exe = super::install::installed_executable(base)?;
    let mut child = Command::new(exe)
        .args([
            "serve",
            "--standalone",
            "--policy",
            &policy,
            "--policy-sha256",
            &sha,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("Missing MCP stdin")?;
    let init = rpc(
        1,
        "initialize",
        obj(vec![("protocolVersion", s("2025-11-25"))]),
    );
    let invoke = rpc(
        2,
        "tools/call",
        obj(vec![("name", s(tool)), ("arguments", arguments)]),
    );
    let sent = writeln!(stdin, "{init}\n{invoke}");
    drop(stdin);
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    sent.map_err(|e| format!("MCP write failed: {e}"))?;
    if !output.status.success() {
        return Err(format!("MCP server exited with {}", output.status));
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| "Invalid MCP output encoding")?;
    let mut lines = text.lines();
    let hello = json::parse(lines.next().ok_or("Missing MCP handshake")?)?;
    if hello.get("id").and_then(JsonValue::as_u64) != Some(1)
        || hello
            .get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|r| r.get("name"))
            .and_then(JsonValue::as_str)
            != Some("sky")
    {
        return Err("Unexpected MCP handshake".into());
    }
    let response = json::parse_control(lines.next().ok_or("Missing MCP tool reply")?)?;
    if lines.next().is_some() || response.get("id").and_then(JsonValue::as_u64) != Some(2) {
        return Err("Unexpected MCP reply sequence".into());
    }
    let result = response.get("result").ok_or("MCP method failed")?;
    let text = result
        .get("content")
        .and_then(JsonValue::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("text"))
        .and_then(JsonValue::as_str)
        .ok_or("Missing MCP content")?;
    if result.get("isError").and_then(JsonValue::as_bool) != Some(false) {
        return Err(format!("MCP rejected {tool}: {text}"));
    }
    json::parse_control(text)
}

type McpLine = Result<Option<String>, String>;

fn line_reader(stdout: ChildStdout) -> (Receiver<McpLine>, thread::JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => {
                    let _ = sender.send(Ok(None));
                    break;
                }
                Ok(_) => {
                    if sender.send(Ok(Some(line))).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = sender.send(Err(error.to_string()));
                    let _ = sender.send(Ok(None));
                    break;
                }
            }
        }
    });
    (receiver, handle)
}

/// A small stdio MCP client matching the onboarding probe in beta/onboarding.py.
/// stdin stays open until the client is dropped, so closing the connection can
/// never cancel an in-flight blocking sky_run call.
struct McpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<McpLine>,
    reader: Option<thread::JoinHandle<()>>,
    sequence: u64,
    log: PathBuf,
}

impl McpClient {
    fn start(
        base: &Path,
        registration: &JsonValue,
        project: &Path,
        log: PathBuf,
    ) -> Result<Self, String> {
        let policy = util::require_str(registration, "policy")?;
        let sha = util::require_str(registration, "policy_sha256")?;
        let stderr = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .map_err(|e| format!("Cannot open MCP log {}: {e}", log.display()))?;
        let exe = super::install::installed_executable(base)?;
        let mut child = Command::new(exe)
            .args([
                "serve",
                "--standalone",
                "--policy",
                &policy,
                "--policy-sha256",
                &sha,
            ])
            .current_dir(project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|e| e.to_string())?;
        let stdin = child.stdin.take().ok_or("Missing MCP stdin")?;
        let stdout = child.stdout.take().ok_or("Missing MCP stdout")?;
        let (lines, reader) = line_reader(stdout);
        let mut client = Self {
            child,
            stdin: Some(stdin),
            lines,
            reader: Some(reader),
            sequence: 0,
            log,
        };
        let hello = client.send(
            "initialize",
            obj(vec![
                ("protocolVersion", s("2025-11-25")),
                ("capabilities", obj(vec![])),
                (
                    "clientInfo",
                    obj(vec![("name", s("sky-onboarding")), ("version", s("1"))]),
                ),
            ]),
            MCP_TIMEOUT_SECONDS,
        )?;
        if hello
            .get("serverInfo")
            .and_then(|r| r.get("name"))
            .and_then(JsonValue::as_str)
            != Some("sky")
        {
            return Err("The MCP server did not identify itself as Sky".into());
        }
        client.notify("notifications/initialized")?;
        Ok(client)
    }

    fn stopped(&self) -> String {
        format!("Sky MCP stopped. See {}", self.log.display())
    }

    fn invalid(&self) -> String {
        format!(
            "Sky MCP returned an invalid reply. See {}",
            self.log.display()
        )
    }

    fn write_message(&mut self, message: &JsonValue) -> Result<(), String> {
        let stopped = self.stopped();
        let stdin = self.stdin.as_mut().ok_or(stopped)?;
        writeln!(stdin, "{}", json::stringify(message))
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("MCP write failed: {e}"))
    }

    fn notify(&mut self, method: &str) -> Result<(), String> {
        self.write_message(&obj(vec![("jsonrpc", s("2.0")), ("method", s(method))]))
    }

    fn send(&mut self, method: &str, params: JsonValue, timeout: u64) -> Result<JsonValue, String> {
        self.sequence += 1;
        let id = self.sequence;
        self.write_message(&obj(vec![
            ("jsonrpc", s("2.0")),
            ("id", n(id)),
            ("method", s(method)),
            ("params", params),
        ]))?;
        let line = match self.lines.recv_timeout(Duration::from_secs(timeout)) {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) | Ok(Err(_)) | Err(RecvTimeoutError::Disconnected) => {
                return Err(self.stopped());
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(format!("Sky MCP timed out. See {}", self.log.display()));
            }
        };
        let response = json::parse_control(&line).map_err(|_| self.invalid())?;
        if response.get("id").and_then(JsonValue::as_u64) != Some(id) {
            return Err(self.invalid());
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| self.invalid())
    }

    fn call_tool(
        &mut self,
        name: &str,
        timeout: u64,
        arguments: JsonValue,
    ) -> Result<JsonValue, String> {
        let result = self.send(
            "tools/call",
            obj(vec![("name", s(name)), ("arguments", arguments)]),
            timeout,
        )?;
        let text = result
            .get("content")
            .and_then(JsonValue::as_array)
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("text"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| self.invalid())?;
        if result.get("isError").and_then(JsonValue::as_bool) == Some(true) {
            return Err(text.to_owned());
        }
        json::parse_control(text).map_err(|_| self.invalid())
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        if let Some(stdin) = self.stdin.take() {
            drop(stdin);
        }
        for _ in 0..250 {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => thread::sleep(Duration::from_millis(100)),
            }
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

#[derive(Debug)]
enum PromptError {
    Eof,
    Failed(String),
}

impl From<io::Error> for PromptError {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

#[derive(Debug)]
enum FlowError {
    Eof,
    Failed(String),
}

impl From<PromptError> for FlowError {
    fn from(error: PromptError) -> Self {
        match error {
            PromptError::Eof => Self::Eof,
            PromptError::Failed(error) => Self::Failed(error),
        }
    }
}

impl From<String> for FlowError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

impl From<&str> for FlowError {
    fn from(error: &str) -> Self {
        Self::Failed(error.into())
    }
}

struct Console<'a> {
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
}

impl Console<'_> {
    fn ask(&mut self, prompt: &str) -> Result<String, PromptError> {
        self.output.write_all(prompt.as_bytes())?;
        self.output.flush()?;
        let mut text = String::new();
        if self.input.read_line(&mut text)? == 0 {
            return Err(PromptError::Eof);
        }
        Ok(text.trim().to_owned())
    }

    fn confirm(&mut self, prompt: &str) -> Result<bool, PromptError> {
        Ok(matches!(
            self.ask(prompt)?.to_lowercase().as_str(),
            "y" | "yes"
        ))
    }

    fn line(&mut self, text: &str) -> Result<(), String> {
        writeln!(self.output, "{text}").map_err(|e| e.to_string())
    }
}

fn cancelled() -> JsonValue {
    obj(vec![("cancelled", JsonValue::Bool(true))])
}

fn comma_paths(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

fn strip_outer_quotes(text: &str) -> &str {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 && bytes[0] == bytes[bytes.len() - 1] && matches!(bytes[0], b'\'' | b'"') {
        &text[1..text.len() - 1]
    } else {
        text
    }
}

fn expand_user(path: &str) -> String {
    if path == "~" || path.starts_with("~/") {
        let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        if let Some(home) = std::env::var_os(variable) {
            let home = PathBuf::from(home);
            if path == "~" {
                return home.to_string_lossy().into_owned();
            }
            return home.join(&path[2..]).to_string_lossy().into_owned();
        }
    }
    path.to_owned()
}

fn resolve_project(base: &Path, supplied: &str) -> Result<PathBuf, String> {
    let supplied = strip_outer_quotes(supplied);
    let expanded = expand_user(supplied);
    let candidate = Path::new(&expanded);
    if !candidate.is_absolute() {
        return Err("Enter the full path to the project folder".into());
    }
    let project = candidate.canonicalize().map_err(|e| e.to_string())?;
    let base = base.canonicalize().map_err(|e| e.to_string())?;
    if !project.is_dir() || project.starts_with(&base) || base.starts_with(&project) {
        return Err("Choose an existing project outside the Sky installation".into());
    }
    Ok(project)
}

fn verify_registration(
    base: &Path,
    project: &Path,
    registration: &JsonValue,
    expected: &JsonValue,
) -> Result<(), String> {
    if expected.get("project").and_then(JsonValue::as_str) != project.to_str() {
        return Err("Unexpected project in the fixed policy".into());
    }
    let runs = base.join("runs");
    util::ensure_dir(&runs, 0o700)?;
    let log = runs.join(format!("connect-{}.log", unique_id()));
    let mut client = McpClient::start(base, registration, project, log)?;
    let list = client.send("tools/list", obj(vec![]), MCP_TIMEOUT_SECONDS)?;
    let tools = list
        .get("tools")
        .and_then(JsonValue::as_array)
        .ok_or("Missing MCP tools")?;
    let has = |name| {
        tools
            .iter()
            .any(|tool| tool.get("name").and_then(JsonValue::as_str) == Some(name))
    };
    if expected.get("handoff_only").and_then(JsonValue::as_bool) == Some(true) {
        let allowed = ["sky_run_plan", "sky_status", "sky_result", "sky_cancel"];
        if tools.len() != allowed.len() || !allowed.into_iter().all(has) {
            return Err("Sky MCP did not return the expected handoff-only tools".into());
        }
    } else {
        let run = if expected.get("parent_feedback").and_then(JsonValue::as_bool) == Some(true) {
            "sky_submit"
        } else {
            "sky_run"
        };
        if !has(run)
            || client.call_tool("sky_policy", MCP_TIMEOUT_SECONDS, obj(vec![]))? != *expected
        {
            return Err("Sky MCP did not return the expected project policy or tool".into());
        }
    }
    Ok(())
}

struct VerifiedConnection {
    registration: JsonValue,
    project: PathBuf,
    codex: bool,
    policy: JsonValue,
}

fn init_attach(base: &Path, scope: &Opts) -> Result<(JsonValue, PathBuf), String> {
    let registration = agent::init_attached(base, scope)?;
    let project = Path::new(scope.one("project").ok_or("Missing project")?)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    Ok((registration, project))
}

fn attach_verify(base: &Path, scope: &Opts) -> Result<VerifiedConnection, String> {
    let (registration, project) = init_attach(base, scope)?;
    let project_text = project.to_str().ok_or("Non-Unicode project path")?;
    let inspected = project_config::inspect(base, project_text, false)?;
    if inspected.get("policy_sha256") != registration.get("policy_sha256") {
        return Err(
            "Project registration changed during setup; reconnect to verify the current policy"
                .into(),
        );
    }
    let policy = inspected
        .get("policy")
        .cloned()
        .ok_or("Missing inspected policy")?;
    verify_registration(base, &project, &registration, &policy)?;
    Ok(VerifiedConnection {
        registration,
        project,
        codex: scope.flag("codex"),
        policy,
    })
}

fn existing_verify(base: &Path, project: &Path) -> Result<VerifiedConnection, String> {
    let project_text = project.to_str().ok_or("Non-Unicode project path")?;
    let inspected = project_config::inspect(base, project_text, false)?;
    let sha = inspected
        .get("policy_sha256")
        .and_then(JsonValue::as_str)
        .ok_or("Invalid integration receipt")?;
    let path = base.join("policies").join(format!("{sha}.json"));
    let exe = super::install::installed_executable(base)?;
    let cfg = config::load(base)?;
    let registration = agent::registration(&path, sha, &exe, &cfg.client_env())?;
    let codex = inspected
        .get("codex")
        .and_then(JsonValue::as_bool)
        .ok_or("Missing project client")?;
    let policy = inspected
        .get("policy")
        .cloned()
        .ok_or("Missing inspected policy")?;
    verify_registration(base, project, &registration, &policy)?;
    Ok(VerifiedConnection {
        registration,
        project: project.to_path_buf(),
        codex,
        policy,
    })
}

fn success_object(connection: &VerifiedConnection) -> Result<JsonValue, String> {
    let project = connection
        .project
        .to_str()
        .ok_or("Non-Unicode project path")?;
    let entry = connection
        .registration
        .get("mcp")
        .cloned()
        .ok_or("Missing MCP registration")?;
    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("project", s(project)),
        ("model_calls", n(0)),
        ("mcp_stdio", s("verified")),
        ("parent_client_loaded", s("unverified")),
        (
            "manual_mcp",
            if connection.codex {
                JsonValue::Null
            } else {
                obj(vec![("sky", entry)])
            },
        ),
    ]))
}

fn push_python_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\x0c' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            ch if (ch as u32) <= 0x1f => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch if ch.is_ascii() => out.push(ch),
            ch => {
                use std::fmt::Write;
                let code = ch as u32;
                if code <= 0xffff {
                    let _ = write!(out, "\\u{code:04x}");
                } else {
                    let reduced = code - 0x1_0000;
                    let high = 0xd800 + (reduced >> 10);
                    let low = 0xdc00 + (reduced & 0x3ff);
                    let _ = write!(out, "\\u{high:04x}\\u{low:04x}");
                }
            }
        }
    }
    out.push('"');
}

fn stringify_ascii(value: &JsonValue) -> String {
    fn write_value(value: &JsonValue, out: &mut String) {
        match value {
            JsonValue::Null => out.push_str("null"),
            JsonValue::Bool(true) => out.push_str("true"),
            JsonValue::Bool(false) => out.push_str("false"),
            JsonValue::Number(number) => out.push_str(number),
            JsonValue::String(text) => push_python_string(text, out),
            JsonValue::Array(rows) => {
                out.push('[');
                for (index, row) in rows.iter().enumerate() {
                    if index != 0 {
                        out.push(',');
                    }
                    write_value(row, out);
                }
                out.push(']');
            }
            JsonValue::Object(fields) => {
                out.push('{');
                for (index, (key, row)) in fields.iter().enumerate() {
                    if index != 0 {
                        out.push(',');
                    }
                    push_python_string(key, out);
                    out.push(':');
                    write_value(row, out);
                }
                out.push('}');
            }
        }
    }
    let mut out = String::new();
    write_value(value, &mut out);
    out
}

fn pretty_json(value: &JsonValue) -> String {
    fn indent(out: &mut String, level: usize) {
        for _ in 0..level * 2 {
            out.push(' ');
        }
    }
    fn write_value(value: &JsonValue, level: usize, out: &mut String) {
        match value {
            JsonValue::Array(rows) if !rows.is_empty() => {
                out.push_str("[\n");
                for (index, row) in rows.iter().enumerate() {
                    indent(out, level + 1);
                    write_value(row, level + 1, out);
                    if index + 1 != rows.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                indent(out, level);
                out.push(']');
            }
            JsonValue::Object(fields) if !fields.is_empty() => {
                out.push_str("{\n");
                for (index, (key, row)) in fields.iter().enumerate() {
                    indent(out, level + 1);
                    push_python_string(key, out);
                    out.push_str(": ");
                    write_value(row, level + 1, out);
                    if index + 1 != fields.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                indent(out, level);
                out.push('}');
            }
            _ => write_scalar_or_empty(value, out),
        }
    }
    fn write_scalar_or_empty(value: &JsonValue, out: &mut String) {
        match value {
            JsonValue::Null => out.push_str("null"),
            JsonValue::Bool(true) => out.push_str("true"),
            JsonValue::Bool(false) => out.push_str("false"),
            JsonValue::Number(number) => out.push_str(number),
            JsonValue::String(text) => push_python_string(text, out),
            JsonValue::Array(_) => out.push_str("[]"),
            JsonValue::Object(_) => out.push_str("{}"),
        }
    }
    let mut out = String::new();
    write_value(value, 0, &mut out);
    out
}

fn copy_engine(source: &Opts, target: &mut Opts) {
    if let Some(engine) = source.one("engine") {
        target.values.insert("engine".into(), vec![engine.into()]);
    }
}

fn explicit_scope(opts: &Opts) -> bool {
    !opts.all("check").is_empty() || !opts.all("write").is_empty() || !opts.all("create").is_empty()
}

fn check_requested_limits(base: &Path, opts: &Opts, policy: &JsonValue) -> Result<(), String> {
    for (flag, field) in [
        ("max-jobs", "max_jobs"),
        ("max-parallel", "max_parallel"),
        ("check-timeout", "check_timeout"),
    ] {
        if let Some(requested) = opts.one(flag) {
            let actual = policy
                .get(field)
                .and_then(JsonValue::as_u64)
                .ok_or("Missing policy limit")?;
            if requested.parse::<u64>().ok() != Some(actual) {
                return Err(format!(
                    "Existing policy sets --{flag} to {actual}; requested {requested}. Create a new policy to change its limits"
                ));
            }
        }
    }
    if opts.one("max-context-bytes").is_some() {
        let effective = policy
            .get("max_context_bytes")
            .and_then(JsonValue::as_u64)
            .unwrap_or(sky::sealed::DEFAULT_CONTEXT_BUDGET);
        if super::runner::parse_max_context_bytes(opts)? != effective {
            return Err(format!(
                "Existing policy sets --max-context-bytes to {effective}. Create a new policy to change it"
            ));
        }
    }
    if let Some(requested) = opts.one("model") {
        let effective = match util::get_str(policy, "model") {
            Some(model) => model.to_owned(),
            None => config::load(base)?.model,
        };
        if requested != effective {
            return Err(format!(
                "Existing policy uses model {effective}. Create a new policy to change it"
            ));
        }
    }
    Ok(())
}

fn print_next_steps(
    console: &mut Console<'_>,
    connection: &VerifiedConnection,
) -> Result<(), String> {
    if connection.codex {
        console.line("Reload this folder as a trusted project in Codex.")?;
    } else {
        console.line("Add the stdio command and args above to your MCP client, then reload it.")?;
    }
    if connection
        .policy
        .get("handoff_only")
        .and_then(JsonValue::as_bool)
        == Some(true)
    {
        console.line("Ask your agent to use sky_run_plan and return its terminal receipt.")
    } else {
        console.line("Ask your agent to call sky_policy, then delegate a small task inside the approved scope.")
    }
}

fn connect_interactive(
    base: &Path,
    opts: &Opts,
    console: &mut Console<'_>,
) -> Result<JsonValue, FlowError> {
    let supplied = match opts.one("project") {
        Some(path) => path.to_owned(),
        None => console.ask("Project folder (enter its full path, or press Enter to quit): ")?,
    };
    if supplied.is_empty() {
        return Ok(cancelled());
    }
    let project = resolve_project(base, &supplied)?;
    if project_config::is_registered(base, &project)? {
        let connection = existing_verify(base, &project)?;
        check_requested_limits(base, opts, &connection.policy)?;
        print_next_steps(console, &connection)?;
        return success_object(&connection).map_err(FlowError::Failed);
    }

    let answer = if opts.flag("codex") {
        "1".into()
    } else {
        console.ask("Parent client [1] Codex (default)  [2] Other stdio MCP: ")?
    };
    let client = if answer.is_empty() {
        "1".into()
    } else {
        answer
    };
    if client != "1" && client != "2" {
        return Err("Choose 1 for Codex or 2 for manual MCP".into());
    }
    let codex = client == "1";

    let write =
        comma_paths(&console.ask("Writable existing files, comma separated (relative paths): ")?);
    let create = comma_paths(&console.ask("New files allowed, comma separated (optional): ")?);
    if write.is_empty() && create.is_empty() {
        return Err("Specify at least one writable or new file".into());
    }
    let check =
        console.ask("Acceptance command, run in the Linux worker (e.g. python3 -B tests.py): ")?;
    if check.is_empty() {
        return Err("An acceptance command is required".into());
    }
    let mut inputs = opts.all("check-input");
    inputs.extend(comma_paths(&console.ask(
        "Pin read-only acceptance files, comma separated (optional): ",
    )?));
    let scoped = opts.flag("scoped")
        || console.confirm("Use only declared files in the worker snapshot? [y/N] ")?;
    let mut reads = opts.all("read");
    if scoped {
        reads.extend(comma_paths(
            &console.ask("Additional input files, comma separated (optional): ")?,
        ));
    }

    console.line(&format!(
        "\nSky will update {} and create integration metadata in {}.",
        project
            .join(project_config::instructions_target(&project, codex)?)
            .display(),
        base.join("integrations").display()
    ))?;
    if codex {
        console.line(&format!(
            "It will also configure {} and disable native subagents in this project.",
            project.join(".codex/config.toml").display()
        ))?;
    }
    let planned = obj(vec![
        ("write", strings(&write)),
        ("create", strings(&create)),
        ("check", s(&check)),
        ("pinned_checks", strings(&inputs)),
        ("snapshot", s(if scoped { "explicit" } else { "project" })),
        ("additional_inputs", strings(&reads)),
    ]);
    console.line(&pretty_json(&planned))?;
    if !console.confirm("Apply this project setup? [y/N] ")? {
        return Ok(cancelled());
    }

    let mut scope = Opts {
        values: opts.values.clone(),
        flags: opts.flags.clone(),
    };
    scope.values.insert(
        "project".into(),
        vec![project.to_str().ok_or("Non-Unicode project path")?.into()],
    );
    scope.values.insert("write".into(), write);
    scope.values.insert("create".into(), create);
    scope.values.insert("check".into(), vec![check]);
    scope.values.insert("check-input".into(), inputs);
    if scoped {
        scope.flags.insert("scoped".into());
        scope.values.insert("read".into(), reads);
    }
    if codex {
        scope.flags.insert("codex".into());
    }
    let connection = attach_verify(base, &scope)?;
    print_next_steps(console, &connection)?;
    success_object(&connection).map_err(FlowError::Failed)
}

fn connect_policy(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    let path = Path::new(opts.one("policy").ok_or("--policy is required")?);
    let sha = opts
        .one("policy-sha256")
        .ok_or("--policy-sha256 is required")?;
    let exe = super::install::installed_executable(base)?;
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let policy = sky::mcp_server::verify_standalone(&path, sha, exe.clone())?;
    check_requested_limits(base, opts, &policy)?;
    let install = util::require_str(&policy, "installation")?;
    let install_path = Path::new(&install);
    if install_path != base.canonicalize().map_err(|e| e.to_string())? {
        return Err("Policy belongs to another installation".into());
    }
    let cfg = config::load(install_path)?;
    let mut registration = agent::registration(&path, sha, &exe, &cfg.client_env())?;
    let project = PathBuf::from(util::require_str(&policy, "project")?);
    verify_registration(install_path, &project, &registration, &policy)?;
    util::set_field(
        &mut registration,
        "project",
        s(util::require_str(&policy, "project")?),
    );
    util::set_field(&mut registration, "mcp_stdio", s("verified"));
    util::set_field(&mut registration, "model_calls", n(0));
    Ok(registration)
}

fn connect_direct_scope(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    let connection = attach_verify(base, opts)?;
    let mut registration = connection.registration;
    util::set_field(
        &mut registration,
        "project",
        s(util::require_str(&connection.policy, "project")?),
    );
    util::set_field(&mut registration, "mcp_stdio", s("verified"));
    util::set_field(&mut registration, "model_calls", n(0));
    Ok(registration)
}

fn connect_impl(
    base: &Path,
    opts: &Opts,
    console: &mut Console<'_>,
) -> Result<JsonValue, FlowError> {
    if opts.one("policy").is_some() {
        if opts.one("project").is_some()
            || explicit_scope(opts)
            || !opts.all("read").is_empty()
            || !opts.all("check-input").is_empty()
        {
            return Err(FlowError::Failed(
                "Choose either --policy or a project scope".into(),
            ));
        }
        return connect_policy(base, opts).map_err(FlowError::Failed);
    }
    if explicit_scope(opts) {
        return connect_direct_scope(base, opts).map_err(FlowError::Failed);
    }
    connect_interactive(base, opts, console)
}

fn connect_or_cancel(
    base: &Path,
    opts: &Opts,
    console: &mut Console<'_>,
) -> Result<JsonValue, String> {
    match connect_impl(base, opts, console) {
        Ok(value) => Ok(value),
        Err(FlowError::Failed(error)) => Err(error),
        Err(FlowError::Eof) => {
            console.line("\nSky project setup cancelled.")?;
            Ok(cancelled())
        }
    }
}

pub fn connect(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    let mut console = Console {
        input: &mut input,
        output: &mut output,
    };
    connect_or_cancel(base, opts, &mut console)
}

pub(super) const SAMPLE: &str = "VALUE = 1\n";
pub(super) const TASK: &str =
    "Change VALUE in sample.py from 1 to 7. Use exactly the line VALUE = 7 followed by a newline.";
const DEMO_TASK: &str =
    "Change VALUE in sample.py from 1 to 7. Keep the file as a single assignment to VALUE.";
const ACCEPTANCE: &str = r#"import ast
from pathlib import Path

tree = ast.parse(Path(__file__).with_name('sample.py').read_bytes())
expected = ast.parse('VALUE = 7')
if ast.dump(tree) != ast.dump(expected):
    raise SystemExit('Expected a single assignment: VALUE = 7')
"#;
const FILE_ACCEPTANCE_CHECK: &str = "python3 -I -B acceptance.py";
// Host checks accept only a python3 -c literal, so the demo carries the same
// acceptance predicate inline there. Container/native engines keep Python's
// beta/onboarding.py file invocation verbatim.
const HOST_ACCEPTANCE_CHECK: &str = concat!(
    "python3 -I -B -c 'import ast; from pathlib import Path; ",
    "assert ast.dump(ast.parse(Path(\"sample.py\").read_bytes())) == ",
    "ast.dump(ast.parse(\"VALUE = 7\")), \"Expected a single assignment: VALUE = 7\"'"
);

pub(super) fn check() -> String {
    format!(
        "sky-file-check sha256 sample.py {}",
        sky::sha256::hex(b"VALUE = 7\n")
    )
}

fn demo_contract(engine: engine::Engine) -> (String, &'static str) {
    match engine {
        engine::Engine::Host if cfg!(windows) => (check(), TASK),
        engine::Engine::Host => (HOST_ACCEPTANCE_CHECK.to_owned(), DEMO_TASK),
        _ => (FILE_ACCEPTANCE_CHECK.to_owned(), DEMO_TASK),
    }
}

fn require_run_space(base: &Path) -> Result<(), String> {
    let free = util::available_space(base)?;
    if free < MIN_RUN_DISK_BYTES {
        let gib = free as f64 / (1024.0 * 1024.0 * 1024.0);
        return Err(format!(
            "Sky needs at least 5 GiB free on its installation volume ({gib:.2} GiB available at {})",
            base.display()
        ));
    }
    Ok(())
}

fn copy_detail(fields: &mut Vec<(String, JsonValue)>, details: &JsonValue, key: &str) {
    if let Some(value) = details.get(key) {
        fields.push((key.into(), value.clone()));
    }
}

fn terminal_result(reply: &JsonValue) -> Result<JsonValue, String> {
    // Current standalone servers already return the Python-shaped terminal
    // summary. Strip only the Rust compatibility copy under `final`; the
    // fallback below remains for older servers that returned just that copy.
    if reply.get("state").and_then(JsonValue::as_str).is_some()
        && let Some(rows) = reply.as_object()
    {
        return Ok(JsonValue::Object(
            rows.iter()
                .filter(|(key, _)| key.as_str() != "final")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ));
    }
    let final_record = reply
        .get("final")
        .filter(|value| !matches!(value, JsonValue::Null))
        .ok_or("Demo has no final receipt")?;
    let state = final_record
        .get("state")
        .and_then(JsonValue::as_str)
        .unwrap_or("FAILED");
    let details = final_record.get("result").unwrap_or(final_record);
    let mut fields = vec![
        (
            "request_id".into(),
            reply
                .get("request_id")
                .cloned()
                .unwrap_or_else(|| s("guided-demo")),
        ),
        ("state".into(), s(state)),
        (
            "evidence_directory".into(),
            reply
                .get("evidence_directory")
                .cloned()
                .unwrap_or(JsonValue::Null),
        ),
        (
            "usage".into(),
            details
                .get("usage")
                .cloned()
                .unwrap_or_else(|| obj(vec![("state", s("unknown"))])),
        ),
    ];
    if state == "SUCCEEDED" {
        for key in [
            "candidate",
            "candidate_revision",
            "candidate_receipt_sha256",
            "changed_file_count",
            "checks",
        ] {
            copy_detail(&mut fields, details, key);
        }
    } else {
        sky::mcp_server::append_failure_summary(&mut fields, details);
    }
    for key in ["run_id", "worker_telemetry"] {
        copy_detail(&mut fields, details, key);
    }
    let partial = JsonValue::Object(fields);
    let summary_bytes = stringify_ascii(&partial).len() as u64;
    let JsonValue::Object(mut fields) = partial else {
        unreachable!()
    };
    fields.push(("summary_json_bytes".into(), n(summary_bytes)));
    Ok(JsonValue::Object(fields))
}

fn ordinary_file_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "Expected an ordinary single-link file: {}",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(format!(
                "Expected an ordinary single-link file: {}",
                path.display()
            ));
        }
    }
    fs::read(path).map_err(|e| e.to_string())
}

fn python_single_assignment(path: &Path) -> bool {
    const SCRIPT: &str = r#"import ast
import sys
from pathlib import Path

try:
    tree = ast.parse(Path(sys.argv[1]).read_bytes())
except (OSError, ValueError, SyntaxError):
    raise SystemExit(1)
expected = ast.parse('VALUE = 7')
raise SystemExit(0 if ast.dump(tree) == ast.dump(expected) else 1)
"#;
    Command::new("python3")
        .args(["-I", "-B", "-c", SCRIPT])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success())
}

fn accepted(project: &Path, candidate: &Path) -> bool {
    let target = candidate.join("sample.py");
    let Ok(bytes) = ordinary_file_bytes(&target) else {
        return false;
    };
    if bytes.len() > 4096 {
        return false;
    }
    if !matches!(
        ordinary_file_bytes(&project.join("acceptance.py")),
        Ok(current) if current == ACCEPTANCE.as_bytes()
    ) {
        return false;
    }
    bytes == b"VALUE = 7\n" || python_single_assignment(&target)
}

fn sky_candidate_accepted(project: &Path, result: &JsonValue) -> Result<bool, String> {
    if result.get("state").and_then(JsonValue::as_str) != Some("SUCCEEDED")
        || result
            .get("candidate_receipt_sha256")
            .and_then(JsonValue::as_str)
            .is_none_or(|hash| hash.is_empty())
    {
        return Ok(false);
    }
    if ordinary_file_bytes(&project.join("sample.py"))? != SAMPLE.as_bytes() {
        return Ok(false);
    }
    let Some(candidate) = result.get("candidate").and_then(JsonValue::as_str) else {
        return Ok(false);
    };
    Ok(accepted(project, Path::new(candidate)))
}

pub fn demo(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    if !opts.flag("allow-model-calls") {
        return Err(
            "Demo uses one Sky job and may consume model quota. Rerun with --allow-model-calls."
                .into(),
        );
    }
    let started = Instant::now();
    let base = base.canonicalize().map_err(|e| e.to_string())?;
    require_run_space(&base)?;
    let selected_engine = engine::resolve(opts.one("engine"), engine::installed(&base).as_deref())?;
    let (acceptance_check, task) = demo_contract(selected_engine);
    let root = base
        .parent()
        .ok_or("Installation has no parent")?
        .join(format!("sky-demo-{}", unique_id()));
    fs::create_dir(&root).map_err(|e| e.to_string())?;
    util::set_mode(&root, 0o700)?;
    let project = root.join("project");
    fs::create_dir(&project).map_err(|e| e.to_string())?;
    util::set_mode(&project, 0o700)?;
    util::write_new(&project.join("sample.py"), SAMPLE.as_bytes(), 0o600)?;
    util::write_new(&project.join("acceptance.py"), ACCEPTANCE.as_bytes(), 0o600)?;

    let mut scope = Opts::default();
    for (key, value) in [
        (
            "project",
            project.to_str().ok_or("Non-Unicode project path")?,
        ),
        ("write", "sample.py"),
        ("check", acceptance_check.as_str()),
        ("check-input", "acceptance.py"),
        ("check-timeout", "30"),
        ("max-jobs", "1"),
        ("max-parallel", "1"),
    ] {
        scope.values.insert(key.into(), vec![value.into()]);
    }
    copy_engine(opts, &mut scope);

    let (registration, _) = init_attach(&base, &scope)?;
    let log = root.join("mcp.log");
    eprintln!("Running one Sky job in {}.", project.display());
    io::stderr().flush().map_err(|e| e.to_string())?;
    let mut client = McpClient::start(&base, &registration, &project, log)?;
    let reply = client.call_tool(
        "sky_run",
        TERMINAL_TOOL_TIMEOUT_SECONDS,
        obj(vec![("request_id", s("guided-demo")), ("task", s(task))]),
    )?;
    let result = terminal_result(&reply)?;
    let ok = sky_candidate_accepted(&project, &result)?;
    let duration = started.elapsed().as_secs_f64();
    let saved = obj(vec![
        ("ok", JsonValue::Bool(ok)),
        ("scenario", s("public MCP demo")),
        ("sky_version", s(VERSION)),
        ("result", result),
        ("independent_acceptance", JsonValue::Bool(ok)),
        ("parent_client", s("built-in MCP test client")),
        (
            "duration_seconds",
            JsonValue::Number(format!("{duration:.3}")),
        ),
    ]);
    util::save_json(&root.join("DEMO.json"), &saved)?;
    let mut printed = saved;
    util::set_field(
        &mut printed,
        "report",
        s(root.join("DEMO.json").display().to_string()),
    );
    Ok(printed)
}

fn menu_impl(base: &Path, opts: &Opts, console: &mut Console<'_>) -> Result<JsonValue, FlowError> {
    let choice = console.ask(
        "\n[1] Connect a project (default)\n[2] Run a sample task with Sky\n[3] Finish for now\nChoose: ",
    )?;
    let choice = if choice.is_empty() {
        "1".into()
    } else {
        choice
    };
    if choice == "1" {
        let mut connect_opts = Opts::default();
        copy_engine(opts, &mut connect_opts);
        return connect_or_cancel(base, &connect_opts, console).map_err(FlowError::Failed);
    }
    if choice == "2" {
        if console.confirm("Run one Sky job on a built-in sample using your model quota? [y/N] ")? {
            let mut demo_opts = Opts::default();
            demo_opts.flags.insert("allow-model-calls".into());
            copy_engine(opts, &mut demo_opts);
            return demo(base, &demo_opts).map_err(FlowError::Failed);
        }
        return Ok(cancelled());
    }
    if choice == "3" {
        return Ok(cancelled());
    }
    Err("Choose 1, 2 or 3, or rerun with the connect or demo command.".into())
}

pub fn onboard(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    let mut console = Console {
        input: &mut input,
        output: &mut output,
    };
    match menu_impl(base, opts, &mut console) {
        Ok(value) => Ok(value),
        Err(FlowError::Failed(error)) => Err(error),
        Err(FlowError::Eof) => {
            console.line("\nSky is installed. Run connect or demo when ready.")?;
            Ok(cancelled())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_checks_effective_model_and_context_limit() {
        let base = util::TempDir::new().unwrap();
        std::fs::write(base.path().join("config.json"), r#"{"base_url":"http://127.0.0.1:1/v1","model":"configured","api_key_env":"SKY_KEY","max_output_tokens":32}"#).unwrap();
        let empty = obj(vec![]);
        let mut opts = Opts::default();
        opts.values
            .insert("model".into(), vec!["configured".into()]);
        opts.values
            .insert("max-context-bytes".into(), vec!["192000".into()]);
        assert!(check_requested_limits(base.path(), &opts, &empty).is_ok());
        let model = obj(vec![("model", s("granted"))]);
        assert!(check_requested_limits(base.path(), &opts, &model).is_err());
        opts.values.insert("model".into(), vec!["granted".into()]);
        assert!(check_requested_limits(base.path(), &opts, &model).is_ok());
        opts.values
            .insert("max-context-bytes".into(), vec!["300000".into()]);
        assert!(check_requested_limits(base.path(), &opts, &model).is_err());
        let full = obj(vec![
            ("model", s("granted")),
            ("max_context_bytes", n(300000)),
        ]);
        assert!(check_requested_limits(base.path(), &opts, &full).is_ok());
    }

    #[test]
    fn outer_quotes_follow_python_connect() {
        assert_eq!(strip_outer_quotes("'/tmp/project'"), "/tmp/project");
        assert_eq!(strip_outer_quotes("\"/tmp/project\""), "/tmp/project");
        assert_eq!(strip_outer_quotes("'mixed\""), "'mixed\"");
        assert_eq!(strip_outer_quotes("plain"), "plain");
    }

    #[test]
    fn host_demo_submits_a_supported_check_for_its_task() {
        let (command, task) = demo_contract(engine::Engine::Host);
        let argv = crate::selection::parse_command(&command).unwrap();
        sky::command::host_check_supported(&argv).unwrap();
        if cfg!(windows) {
            assert!(sky::builtin_check::supported(&argv));
            assert_eq!(command, check());
            assert_eq!(task, TASK);
        } else {
            assert_eq!(argv[..4], ["python3", "-I", "-B", "-c"]);
            assert!(argv[4].contains("Path(\"sample.py\")"));
            assert!(argv[4].contains("VALUE = 7"));
        }
    }

    #[test]
    fn planned_json_matches_python_indentation() {
        let planned = obj(vec![
            ("write", strings(&["src/a.py".into(), "src/b.py".into()])),
            ("create", JsonValue::Array(vec![])),
            ("check", s("python3 -B tests.py")),
            ("pinned_checks", JsonValue::Array(vec![])),
            ("snapshot", s("project")),
            ("additional_inputs", JsonValue::Array(vec![])),
        ]);
        assert_eq!(
            pretty_json(&planned),
            "{\n  \"write\": [\n    \"src/a.py\",\n    \"src/b.py\"\n  ],\n  \"create\": [],\n  \"check\": \"python3 -B tests.py\",\n  \"pinned_checks\": [],\n  \"snapshot\": \"project\",\n  \"additional_inputs\": []\n}"
        );
    }

    #[test]
    fn stdin_eof_is_distinct_from_an_empty_answer() {
        let mut bytes = io::Cursor::new(Vec::new());
        let mut output = Vec::new();
        let mut console = Console {
            input: &mut bytes,
            output: &mut output,
        };
        assert!(matches!(console.ask("Choose: "), Err(PromptError::Eof)));

        let mut bytes = io::Cursor::new(b"\n".to_vec());
        let mut output = Vec::new();
        let mut console = Console {
            input: &mut bytes,
            output: &mut output,
        };
        assert_eq!(console.ask("Choose: ").unwrap(), "");
    }

    #[test]
    fn menu_defaults_to_connect_and_connect_eof_is_cancelled() {
        let mut bytes = io::Cursor::new(b"\n".to_vec());
        let mut output = Vec::new();
        let value = {
            let mut console = Console {
                input: &mut bytes,
                output: &mut output,
            };
            menu_impl(Path::new("/tmp"), &Opts::default(), &mut console).unwrap()
        };
        assert_eq!(
            value.get("cancelled").and_then(JsonValue::as_bool),
            Some(true)
        );
        let text = String::from_utf8(output).unwrap();
        assert!(text.contains("[1] Connect a project (default)"));
        assert!(text.contains("Project folder (enter its full path, or press Enter to quit): "));
        assert!(text.ends_with("\nSky project setup cancelled.\n"));
    }

    #[test]
    fn menu_rejects_unknown_choice_with_python_error() {
        let mut bytes = io::Cursor::new(b"9\n".to_vec());
        let mut output = Vec::new();
        let error = {
            let mut console = Console {
                input: &mut bytes,
                output: &mut output,
            };
            menu_impl(Path::new("/tmp"), &Opts::default(), &mut console).unwrap_err()
        };
        assert!(matches!(
            error,
            FlowError::Failed(message)
                if message == "Choose 1, 2 or 3, or rerun with the connect or demo command."
        ));
    }

    #[test]
    fn guided_terminal_projection_keeps_last_failed_check_with_terminal_error() {
        let reply = sky::json::parse(r#"{"final":{"state":"FAILED","result":{"error":"SESSION_TERMINAL","last_failed_check":{"id":"acceptance","exit_code":127,"stderr":"private"}}}}"#).unwrap();
        let summary = terminal_result(&reply).unwrap();
        assert_eq!(
            summary.get("error").and_then(JsonValue::as_str),
            Some("SESSION_TERMINAL")
        );
        assert_eq!(
            summary.get("last_failed_check"),
            Some(&obj(vec![("id", s("acceptance")), ("exit_code", n(127))]))
        );
    }

    #[test]
    fn terminal_projection_keeps_python_summary_fields() {
        let reply = obj(vec![
            ("request_id", s("guided-demo")),
            ("evidence_directory", s("/tmp/evidence")),
            (
                "final",
                obj(vec![
                    ("state", s("SUCCEEDED")),
                    (
                        "result",
                        obj(vec![
                            ("candidate", s("/tmp/candidate")),
                            ("candidate_receipt_sha256", s("abc")),
                            ("run_id", s("run-1")),
                            ("usage", obj(vec![("state", s("complete"))])),
                        ]),
                    ),
                ]),
            ),
        ]);
        let result = terminal_result(&reply).unwrap();
        assert_eq!(
            result.get("state").and_then(JsonValue::as_str),
            Some("SUCCEEDED")
        );
        assert_eq!(
            result.get("candidate").and_then(JsonValue::as_str),
            Some("/tmp/candidate")
        );
        assert!(
            result
                .get("summary_json_bytes")
                .and_then(JsonValue::as_u64)
                .is_some()
        );
        assert!(result.get("final").is_none());
    }
}
