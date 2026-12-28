//! Dynamic session scope. Each accepted request gets one immutable fixed
//! policy and one existing MCP job manager. Never delegate to unsandboxed host.
use super::{Opts, agent, selection, util};
use sky::json::{self, JsonValue};
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

#[path = "session_requests.rs"]
mod requests;
mod source_set;
use requests::Catalog;

const GUIDE: &str = concat!(
    "Code, test or review a PR in a copy. For PRs, read a pinned diff and create only a report. Keep each delegation focused on one module or small file set; use a unique ID, focused checks and exact paths or source_set without pre-reading. ",
    "Require SUCCEEDED. Inspect scope, check results and relevant diff. No routine second review or auto-apply."
);
#[cfg(test)]
use sky::mcp_server::rpc::{Frame, MAX_MESSAGE_BYTES as MAX_RPC};
use sky::mcp_server::rpc::{error_response, parse_frame, read_frame, result_response};

pub(super) fn read(reader: &mut impl BufRead, max: usize) -> Result<Option<JsonValue>, String> {
    let mut buf = Vec::new();
    reader
        .take(max as u64 + 1)
        .read_until(b'\n', &mut buf)
        .map_err(|_| "MCP read failed")?;
    if buf.is_empty() {
        return Ok(None);
    }
    if buf.len() > max || buf.last() != Some(&b'\n') {
        return Err("MCP framing limit".into());
    }
    let text = std::str::from_utf8(&buf).map_err(|_| "Invalid MCP JSON")?;
    json::parse_control(text)
        .map(Some)
        .map_err(|_| "Invalid MCP JSON".into())
}

pub(super) fn write_response(response: &JsonValue) -> Result<(), ()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{}", json::stringify(response))
        .and_then(|_| out.flush())
        .map_err(|_| ())
}

pub(super) struct Connection {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: BufReader<ChildStdout>,
    seq: u64,
}
impl Connection {
    fn start(reg: &sky::json::JsonValue) -> Result<Self, String> {
        Self::start_with(reg, None)
    }
    pub(super) fn start_with(
        reg: &JsonValue,
        relay: Option<&super::provider::Bridge>,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
        if let Some(bridge) = relay {
            cmd.env("SKY_CONTROLLER_PORT", bridge.port.to_string())
                .env("SKY_CONTROLLER_TOKEN", &bridge.token);
        }
        let mut child = cmd
            .args([
                "serve",
                "--standalone",
                "--policy",
                super::util::get_str(reg, "policy").ok_or("Missing policy")?,
                "--policy-sha256",
                super::util::get_str(reg, "policy_sha256").ok_or("Missing policy digest")?,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| "Cannot start worker server")?;
        let stdin = child.stdin.take();
        let reader = BufReader::new(child.stdout.take().ok_or("Missing MCP pipe")?);
        let mut result = Self {
            child,
            stdin,
            reader,
            seq: 0,
        };
        result.rpc(
            "initialize",
            util::obj(vec![("protocolVersion", util::s("2025-11-25"))]),
        )?;
        Ok(result)
    }
    fn rpc(&mut self, method: &str, params: JsonValue) -> Result<JsonValue, String> {
        self.seq += 1;
        let req = util::obj(vec![
            ("jsonrpc", util::s("2.0")),
            ("id", util::n(self.seq)),
            ("method", util::s(method)),
            ("params", params),
        ]);
        let stdin = self.stdin.as_mut().ok_or("Closed MCP pipe")?;
        writeln!(stdin, "{}", json::stringify(&req))
            .and_then(|_| stdin.flush())
            .map_err(|_| "Lost MCP connection")?;
        let reply = read(&mut self.reader, 1_048_576)?.ok_or("Worker server stopped")?;
        if reply.get("id").and_then(JsonValue::as_u64) != Some(self.seq) {
            return Err("Invalid worker response".into());
        }
        reply
            .get("result")
            .cloned()
            .ok_or_else(|| "Invalid worker response".to_string())
    }
    pub(super) fn tool(&mut self, name: &str, args: JsonValue) -> Result<JsonValue, String> {
        let msg = self.rpc(
            "tools/call",
            util::obj(vec![("name", util::s(name)), ("arguments", args)]),
        )?;
        let text = msg
            .get("content")
            .and_then(JsonValue::as_array)
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("text"))
            .and_then(JsonValue::as_str)
            .ok_or("Malformed worker response")?;
        if msg.get("isError").and_then(JsonValue::as_bool) != Some(false) {
            return Err(text.to_owned());
        }
        json::parse_control(text).map_err(|_| "Malformed worker payload".into())
    }

    fn delegated_result(&mut self, request_id: &str) -> Result<JsonValue, String> {
        self.tool(
            "sky_result",
            util::obj(vec![
                ("request_id", util::s(request_id)),
                ("summary_only", JsonValue::Bool(true)),
            ]),
        )
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

/// Authority supplied on the operator's MCP server command line.
struct SessionGrants {
    models: Vec<String>,
    agy_default: Option<String>,
    context_ceiling: u64,
}

impl SessionGrants {
    fn new(base: &Path, opts: &Opts) -> Result<Self, String> {
        let mut models = opts.all("allow-model");
        models.sort_unstable();
        models.dedup();
        let mut agy_default = None;
        if !models.is_empty() {
            let config = super::config::load(base)?;
            for model in &models {
                config.with_model(model)?;
            }
            if config.provider_name == "antigravity" {
                agy_default = Some(config.model);
            }
        }
        Ok(Self {
            models,
            agy_default,
            context_ceiling: super::runner::parse_max_context_bytes(opts)?,
        })
    }

    // Resolve before request identity lookup. The existing grant check still
    // requires the exact resulting ID, including its effort suffix.
    fn resolve_effort(&self, args: &JsonValue) -> Result<Option<JsonValue>, String> {
        let Some(level) = args.get("reasoning_effort") else {
            return Ok(None);
        };
        let default = self
            .agy_default
            .as_deref()
            .ok_or("Effort overrides require an operator-approved Antigravity variant")?;
        let model = match args.get("model") {
            Some(value) => value.as_str().ok_or("Invalid model override")?,
            None => default,
        };
        let id =
            super::antigravity::variant(model, level.as_str().ok_or("Invalid reasoning_effort")?)?;
        let mut resolved = args.clone();
        if let JsonValue::Object(fields) = &mut resolved {
            fields.retain(|(k, _)| k != "reasoning_effort");
        }
        util::set_field(&mut resolved, "model", util::s(id));
        Ok(Some(resolved))
    }

    fn default_context(&self) -> u64 {
        self.context_ceiling
            .min(sky::sealed::DEFAULT_CONTEXT_BUDGET)
    }

    fn authorize(&self, args: &JsonValue, default_context: u64) -> Result<(), String> {
        if let Some(model) = args.get("model")
            && !model
                .as_str()
                .is_some_and(|m| self.models.iter().any(|allowed| allowed == m))
        {
            return Err("Model override requires an operator grant for this exact model".into());
        }
        let bytes = match args.get("max_context_bytes") {
            Some(value) => value.as_u64().ok_or("Invalid max_context_bytes")?,
            None => default_context,
        };
        if !(1..=self.context_ceiling).contains(&bytes) {
            return Err(format!(
                "max_context_bytes must be within the operator limit of 1..{}",
                self.context_ceiling
            ));
        }
        Ok(())
    }
}

fn guide_with_model(base: &Path, client: sky::mcp_server::ClientGuide) -> String {
    let guide = client.terminal(GUIDE);
    if client == sky::mcp_server::ClientGuide::Native {
        return guide;
    }
    match super::config::load(base) {
        Ok(config) => format!(
            "{guide} Configured worker model: {} ({}).",
            config.model, config.provider_name
        ),
        Err(_) => guide,
    }
}

fn tools(base: &Path, grants: &SessionGrants, client: sky::mcp_server::ClientGuide) -> JsonValue {
    let id = util::obj(vec![
        ("type", util::s("string")),
        ("pattern", util::s("^[A-Za-z0-9_-]{1,64}$")),
    ]);
    let string = util::obj(vec![("type", util::s("string"))]);
    let paths = util::obj(vec![("type", util::s("array")), ("items", string.clone())]);
    let mut check_inputs = paths.clone();
    util::set_field(
        &mut check_inputs,
        "description",
        util::s(
            "Read-only tests and fixtures. For text edits, check representative inputs with the original indentation and line endings.",
        ),
    );
    let mut out = vec![util::obj(vec![
        ("name", util::s("sky_delegate")),
        ("description", util::s(guide_with_model(base, client))),
        (
            "inputSchema",
            util::obj(vec![
                ("type", util::s("object")),
                ("additionalProperties", JsonValue::Bool(false)),
                ("properties", {
                    let mut properties = util::obj(vec![
                        ("request_id", id.clone()),
                        (
                            "task",
                            util::obj(vec![
                                ("type", util::s("string")),
                                ("minLength", util::n(1)),
                                ("maxLength", util::n(selection::MAX_TASK_CHARS as u64)),
                                (
                                    "description",
                                    util::s(format!(
                                        "Brief goal and task-specific constraints (1–{} characters). Skip restating scope, checks and delivery. For long specs reference a read-only file.",
                                        selection::MAX_TASK_CHARS
                                    )),
                                ),
                            ]),
                        ),
                        ("project", string),
                        ("source_set", source_set::schema()),
                        ("read", paths.clone()),
                        ("write", paths),
                        (
                            "create",
                            util::obj(vec![
                                ("type", util::s("array")),
                                ("items", util::obj(vec![("type", util::s("string"))])),
                                (
                                    "description",
                                    util::s(
                                        "New files only. Parent must contain a read, write or check_inputs file at any depth.",
                                    ),
                                ),
                            ]),
                        ),
                        ("check_inputs", check_inputs),
                        (
                            "return_file",
                            util::obj(vec![
                                ("type", util::s("string")),
                                (
                                    "description",
                                    util::s(
                                        "Exact write/create path for inline verified_artifact.untrusted_content (UTF-8, ≤4096 bytes).",
                                    ),
                                ),
                            ]),
                        ),
                        (
                            "checks",
                            util::obj(vec![
                                ("type", util::s("array")),
                                ("items", util::obj(vec![("type", util::s("string"))])),
                                ("maxItems", util::n(16)),
                                (
                                    "description",
                                    util::s(
                                        "One executable command per string (argv with POSIX quoting, no .git or VAR=value prefix). Container checks use tools in the pinned image. If rg is missing, verify grep is installed and equivalent for the required check before using it.",
                                    ),
                                ),
                            ]),
                        ),
                        (
                            "max_context_bytes",
                            util::obj(vec![
                                ("type", util::s("integer")),
                                ("minimum", util::n(1)),
                                ("maximum", util::n(grants.context_ceiling)),
                                ("default", util::n(grants.default_context())),
                                (
                                    "description",
                                    util::s(format!(
                                        "Worker context limit in bytes (1-{}).",
                                        grants.context_ceiling
                                    )),
                                ),
                            ]),
                        ),
                    ]);
                    if !grants.models.is_empty() {
                        util::set_field(
                            &mut properties,
                            "model",
                            util::obj(vec![
                                ("type", util::s("string")),
                                ("enum", util::strings(&grants.models)),
                                (
                                    "description",
                                    util::s(
                                        "Operator-approved worker model for this request. Omit to use the configured model.",
                                    ),
                                ),
                            ]),
                        );
                    }
                    if grants.agy_default.is_some() {
                        let levels: Vec<_> = super::antigravity::EFFORTS
                            .iter()
                            .copied()
                            .filter(|level| {
                                grants
                                    .models
                                    .iter()
                                    .any(|id| super::antigravity::effort(id) == Some(*level))
                            })
                            .map(String::from)
                            .collect();
                        if !levels.is_empty() {
                            util::set_field(
                                &mut properties,
                                "reasoning_effort",
                                util::obj(vec![
                                    ("type", util::s("string")),
                                    ("enum", util::strings(&levels)),
                                    (
                                        "description",
                                        util::s(
                                            "Change the effort of the selected or default Antigravity model. The exact resulting variant must be operator-approved.",
                                        ),
                                    ),
                                ]),
                            );
                        }
                    }
                    properties
                }),
                (
                    "required",
                    JsonValue::Array(vec![
                        util::s("project"),
                        util::s("task"),
                        util::s("request_id"),
                        util::s("checks"),
                    ]),
                ),
            ]),
        ),
    ])];
    for (name, description) in [
        (
            "sky_status",
            "Check an interrupted request by project and original ID.",
        ),
        (
            "sky_result",
            "Recover a missing result or full usage by project and original ID.",
        ),
        ("sky_cancel", "Cancel the job cooperatively"),
    ] {
        out.push(util::obj(vec![
            ("name", util::s(name)),
            ("description", util::s(description)),
            (
                "inputSchema",
                util::obj(vec![
                    ("type", util::s("object")),
                    (
                        "properties",
                        util::obj(vec![
                            ("request_id", id.clone()),
                            ("project", util::obj(vec![("type", util::s("string")),
                                ("description", util::s("Absolute project directory; required for a request ID shared by multiple projects."))])),
                        ]),
                    ),
                    (
                        "required",
                        JsonValue::Array(vec![util::s("request_id")]),
                    ),
                ]),
            ),
        ]));
    }
    util::obj(vec![("tools", JsonValue::Array(out))])
}

/// Home directory resolution that does not fail open when the environment is
/// missing or wrong: Unix falls back to the passwd entry, matching Python's
/// Path.home() behavior.
fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        return std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                Some(PathBuf::from(drive).join(path))
            });
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
        && home.is_absolute()
    {
        return Some(home);
    }
    #[cfg(unix)]
    {
        let passwd = std::fs::read("/etc/passwd").ok()?;
        let uid = rustix::process::getuid().as_raw();
        for line in passwd.split(|b| *b == b'\n') {
            let mut fields = line.split(|b| *b == b':');
            let _name = fields.next()?;
            let _pass = fields.next()?;
            let uid_field = fields.next()?;
            let _gid = fields.next()?;
            let _gecos = fields.next()?;
            let dir = fields.next()?;
            if std::str::from_utf8(uid_field).ok()?.parse::<u32>().ok() == Some(uid) {
                let path = PathBuf::from(std::str::from_utf8(dir).ok()?);
                if path.is_absolute() {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn scope(base: &Path, args: &JsonValue) -> Result<Opts, String> {
    let raw = args
        .get("project")
        .and_then(JsonValue::as_str)
        .ok_or("Missing project")?;
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err("Pass an absolute project directory".into());
    }
    let project = path.canonicalize().map_err(|_| "Missing project")?;
    if project.parent().is_none()
        || home_dir().and_then(|h| h.canonicalize().ok()) == Some(project.clone())
        || project.starts_with(base)
        || base.starts_with(&project)
    {
        return Err("Choose a dedicated project outside the installation".into());
    }
    let engine =
        super::engine::for_provider(base, None, &super::config::load(base)?.provider_name)?;
    let mut opts = Opts::default();
    opts.flags.insert("scoped".into());
    for (k, v) in [
        ("project", project.to_str().ok_or("Non-Unicode project")?),
        ("engine", engine.name()),
        ("max-jobs", "1"),
        ("max-parallel", "1"),
    ] {
        opts.values.insert(k.into(), vec![v.into()]);
    }
    let mut canonical = args.clone();
    util::set_field(
        &mut canonical,
        "project",
        util::s(project.to_str().ok_or("Non-Unicode project")?),
    );
    let fingerprint = sky::sha256::hex(json::stringify(&canonical).as_bytes());
    opts.values.insert(
        "session-identity".into(),
        vec![format!("request-{fingerprint}")],
    );
    if args.as_object().is_none_or(|m| {
        m.iter().any(|(k, _)| {
            !matches!(
                k.as_str(),
                "project"
                    | "task"
                    | "request_id"
                    | "checks"
                    | "source_set"
                    | "read"
                    | "write"
                    | "create"
                    | "check_inputs"
                    | "return_file"
                    | "max_context_bytes"
                    | "model"
            )
        })
    }) {
        return Err("Unexpected delegation fields".into());
    }
    if let Some(value) = args.get("return_file") {
        let name = value.as_str().ok_or("Invalid return_file")?;
        selection::validate_relative(name)?;
        opts.values.insert("return-file".into(), vec![name.into()]);
    }
    for (field, flag, max) in [
        ("checks", "check", sky::admission::MAX_CHECKS),
        ("read", "read", 2048),
        ("write", "write", sky::admission::MAX_WRITABLE),
        ("create", "create", sky::admission::MAX_WRITABLE),
        ("check_inputs", "check-input", 2048),
    ] {
        if let Some(value) = args.get(field) {
            let rows = value.as_array().ok_or("Invalid scope list")?;
            if rows.len() > max {
                return Err(format!(
                    "Invalid scope list for {field}: maximum {max}, received {}.",
                    rows.len()
                ));
            }
            let mut names = Vec::new();
            for row in rows {
                let name = row.as_str().ok_or("Invalid scope value")?;
                if matches!(flag, "write" | "create") {
                    validate_edit_path(name)?;
                }
                names.push(name.into());
            }
            opts.values.insert(flag.into(), names);
        }
    }
    if let Some(value) = args.get("max_context_bytes") {
        let limit = value
            .as_u64()
            .filter(|n| (1..=sky::sealed::MAX_CONTEXT_BUDGET).contains(n))
            .ok_or_else(|| {
                format!(
                    "Invalid max_context_bytes; expected integer in 1..{}",
                    sky::sealed::MAX_CONTEXT_BUDGET
                )
            })?;
        opts.values
            .insert("max-context-bytes".into(), vec![limit.to_string()]);
    }
    if let Some(value) = args.get("model") {
        let model = value
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("Invalid model override")?;
        let resolved = super::config::load(base)?.with_model(model)?;
        opts.values.insert("model".into(), vec![resolved.model]);
    }
    // The fingerprint binds the selector; the saved policy contains only
    // exact paths, so replay never enumerates the directory again.
    if let Some(set) = args.get("source_set") {
        source_set::discover(&project, set, &mut opts)?;
    }
    Ok(opts)
}

fn validate_edit_path(name: &str) -> Result<(), String> {
    if name.split('/').any(|p| {
        matches!(
            p.to_ascii_lowercase().as_str(),
            "agents.md" | ".codex" | ".sky-agent"
        )
    }) {
        return Err("Delegation cannot change agent settings".into());
    }
    Ok(())
}

struct Job {
    rpc_id: JsonValue,
    connection: Arc<Mutex<Option<Connection>>>,
    active: Arc<AtomicBool>,
}

impl Job {
    fn cancel(&self, request_id: &str) {
        if self.active.load(Ordering::Acquire)
            && let Ok(mut connection) = self.connection.lock()
            && let Some(connection) = connection.as_mut()
        {
            let _ = connection.tool(
                "sky_cancel",
                util::obj(vec![("request_id", util::s(request_id))]),
            );
        }
    }
}

/// Asynchronous waiter completions ignore a broken pipe: the client is gone
/// and the final receipt is already durable on disk.
fn send(id: &JsonValue, result: JsonValue) {
    let _ = write_response(&result_response(id.clone(), result));
}
pub(super) fn content(result: Result<JsonValue, String>, compact_receipt: bool) -> JsonValue {
    let text = match result {
        Ok(v) => {
            use sky::mcp_server::ReplyView;
            let view = if compact_receipt {
                ReplyView::Receipt
            } else {
                ReplyView::Full
            };
            return view.render(&v);
        }
        Err(e) => e,
    };
    util::obj(vec![
        (
            "content",
            JsonValue::Array(vec![util::obj(vec![
                ("type", util::s("text")),
                ("text", util::s(text)),
            ])]),
        ),
        ("isError", JsonValue::Bool(true)),
    ])
}

const SESSION_JOB_LIMIT: usize = 64;

fn capacity_error(active: bool, new_key: bool, jobs: usize) -> Option<String> {
    if new_key && jobs >= SESSION_JOB_LIMIT {
        Some(format!(
            "Session job budget exhausted ({SESSION_JOB_LIMIT} distinct request keys)"
        ))
    } else if active {
        Some("Session busy. Retry when the active Sky job finishes.".into())
    } else {
        None
    }
}

pub(super) fn terminal(result: &JsonValue) -> bool {
    matches!(
        result.get("state").and_then(JsonValue::as_str),
        Some("SUCCEEDED" | "FAILED" | "CANCELLED" | "INTERRUPTED")
    )
}

fn saved_tool(registration: &JsonValue, name: &str, args: &JsonValue) -> Result<JsonValue, String> {
    Connection::start(registration)?
        .tool(name, args.clone())
        .map_err(saved_error)
}

fn saved_error(error: String) -> String {
    if matches!(
        error.as_str(),
        "Unknown request identity" | "Unknown request ID"
    ) {
        "Saved session request has no recoverable worker record; inspect its policy and job evidence".into()
    } else {
        error
    }
}

#[derive(Clone)]
struct Replay {
    key: (String, String),
    rpc_id: JsonValue,
    cancelled: Arc<Mutex<bool>>,
    connection: Arc<Mutex<Option<Connection>>>,
}

impl Replay {
    fn check(&self, closed: &AtomicBool) -> Result<(), String> {
        if *self.cancelled.lock().unwrap_or_else(|e| e.into_inner()) {
            Err("Delegation waiter cancelled".into())
        } else if closed.load(Ordering::Acquire) {
            Err("Session closed while awaiting the request".into())
        } else {
            Ok(())
        }
    }

    fn wait(
        &self,
        request: &requests::Request,
        args: &JsonValue,
        closed: &AtomicBool,
    ) -> Result<JsonValue, String> {
        if self.connection.lock().unwrap().is_none() {
            loop {
                self.check(closed)?;
                if request.try_lock()? {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            let reg = request
                .lookup(Some(args))?
                .ok_or("No saved job for reserved request")?;
            *self.connection.lock().unwrap() = Some(Connection::start(&reg)?);
        }
        loop {
            self.check(closed)?;
            let result = self
                .connection
                .lock()
                .unwrap()
                .as_mut()
                .ok_or("Worker stopped")?
                .delegated_result(&self.key.1)
                .map_err(saved_error)?;
            if terminal(&result) {
                return Ok(result);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

pub fn serve(base: &Path, opts: &Opts) -> Result<i32, String> {
    let base = base.canonicalize().map_err(|_| "Missing installation")?;
    let grants = SessionGrants::new(&base, opts)?;
    let mut compact_replies = opts.flag("compact-replies");
    let mut reader = io::stdin().lock();
    let mut client_guide = None;
    let mut jobs = BTreeMap::<(String, String), Job>::new();
    let catalog = Catalog::default();
    let mut waiters = Vec::new();
    let mut replays = Vec::<Replay>::new();
    let closed = Arc::new(AtomicBool::new(false));
    loop {
        let frame = match read_frame(&mut reader) {
            Ok(None) => break,
            Ok(Some(frame)) => frame,
            Err(_) => break,
        };
        let request = match parse_frame(&frame) {
            Ok(request) => request,
            Err(response) => {
                if write_response(&response).is_err() {
                    break;
                }
                continue;
            }
        };
        let Some(id) = request.id else {
            if request.method == "notifications/cancelled"
                && let Some(rpc_id) = request.params.get("requestId")
            {
                for replay in &replays {
                    if &replay.rpc_id == rpc_id {
                        *replay.cancelled.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    }
                }
                for ((_, request_id), job) in &jobs {
                    if &job.rpc_id == rpc_id {
                        job.cancel(request_id);
                    }
                }
            }
            continue;
        };
        let null = JsonValue::Null;
        let params = request.params;
        let response = match request.method.as_str() {
            "initialize" => {
                client_guide.get_or_insert_with(|| {
                    sky::mcp_server::ClientGuide::negotiate(&params, &mut compact_replies)
                });
                result_response(
                    id,
                    util::obj(vec![
                        (
                            "serverInfo",
                            util::obj(vec![
                                ("name", util::s("sky")),
                                ("version", util::s(super::VERSION)),
                            ]),
                        ),
                        (
                            "protocolVersion",
                            util::s(sky::mcp_server::negotiate_protocol(
                                params.get("protocolVersion").and_then(JsonValue::as_str),
                            )),
                        ),
                        (
                            "capabilities",
                            util::obj(vec![("tools", util::obj(vec![]))]),
                        ),
                        (
                            "instructions",
                            util::s(
                                "Call sky_delegate once. Await the receipt without polling. Reuse passed checks. Expand review for risk, coverage gaps or explicit requirements. For questions about Sky see https://github.com/teo-nex/Sky#readme",
                            ),
                        ),
                    ]),
                )
            }
            _ if client_guide.is_none() => {
                error_response(id, -32600, "Initialize before using tools")
            }
            "ping" => result_response(id, util::obj(vec![])),
            "tools/list" => result_response(id, tools(&base, &grants, client_guide.unwrap())),
            "tools/call" => {
                let action = (|| -> Result<Option<JsonValue>, String> {
                    let name = params
                        .get("name")
                        .and_then(JsonValue::as_str)
                        .ok_or("Missing tool name")?;
                    let args = params.get("arguments").unwrap_or(&null);
                    let resolved = if name == "sky_delegate" {
                        grants.resolve_effort(args)?
                    } else {
                        None
                    };
                    let args = resolved.as_ref().unwrap_or(args);
                    let ident = args
                        .get("request_id")
                        .and_then(JsonValue::as_str)
                        .filter(|s| {
                            !s.is_empty()
                                && s.len() <= 64
                                && s.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                        })
                        .ok_or("Invalid request ID")?;
                    if !matches!(
                        name,
                        "sky_delegate" | "sky_result" | "sky_status" | "sky_cancel"
                    ) {
                        return Err("Unknown tool".into());
                    }
                    let delegate = name == "sky_delegate";
                    let task = util::get_str(args, "task").unwrap_or("");
                    if delegate {
                        selection::validate_task(task)?;
                    }
                    let explicit = args
                        .get("project")
                        .map(|v| v.as_str().ok_or("Invalid project"))
                        .transpose()?;
                    let request = catalog.request(&base, ident, explicit, delegate)?;
                    let key = (request.project.clone(), ident.to_owned());
                    let worker_args = JsonValue::Object(
                        args.as_object()
                            .ok_or("Invalid arguments")?
                            .iter()
                            .filter(|(k, _)| k != "project")
                            .cloned()
                            .collect(),
                    );
                    if !delegate && let Some(job) = jobs.get(&key) {
                        let mut conn = job.connection.lock().map_err(|_| "Worker stopped")?;
                        if let Some(conn) = conn.as_mut() {
                            return conn.tool(name, worker_args).map(Some);
                        }
                    }
                    waiters.retain(|t: &thread::JoinHandle<()>| !t.is_finished());
                    replays.retain(|replay| Arc::strong_count(&replay.cancelled) > 1);
                    if !delegate {
                        for replay in replays.iter().filter(|replay| replay.key == key) {
                            if let Some(conn) = replay.connection.lock().unwrap().as_mut() {
                                return conn.tool(name, worker_args).map(Some);
                            }
                        }
                    }
                    let locked = request.try_lock()?;
                    if !locked && !delegate {
                        return Err("Request is being handled by another session".into());
                    }
                    let existing = if locked {
                        request.lookup(delegate.then_some(args))?
                    } else {
                        None
                    };
                    let start_replay = |request,
                                        connection,
                                        waiters: &mut Vec<thread::JoinHandle<()>>,
                                        replays: &mut Vec<Replay>|
                     -> Result<Option<JsonValue>, String> {
                        if waiters.len() >= 64 {
                            return Err("Too many pending delegation calls".into());
                        }
                        let replay = Replay {
                            key: key.clone(),
                            rpc_id: id.clone(),
                            cancelled: Arc::new(Mutex::new(false)),
                            connection: Arc::new(Mutex::new(connection)),
                        };
                        replays.push(replay.clone());
                        let (args, closed) = (args.clone(), closed.clone());
                        waiters.push(thread::spawn(move || {
                            let result = replay.wait(&request, &args, &closed);
                            // Release the fixed server before releasing the request lease.
                            drop(replay.connection.lock().unwrap().take());
                            drop(request);
                            let cancelled =
                                replay.cancelled.lock().unwrap_or_else(|e| e.into_inner());
                            let result = if *cancelled {
                                Err("Delegation waiter cancelled".into())
                            } else {
                                result
                            };
                            send(&replay.rpc_id, content(result, compact_replies));
                        }));
                        Ok(None)
                    };
                    if !locked {
                        return start_replay(request, None, &mut waiters, &mut replays);
                    }
                    let admission_error = capacity_error(
                        jobs.values().any(|j| j.active.load(Ordering::Acquire)),
                        !jobs.contains_key(&key),
                        jobs.len(),
                    );
                    let mut conn = if let Some(reg) = existing {
                        if !delegate {
                            return saved_tool(&reg, name, &worker_args).map(Some);
                        }
                        let mut conn = Connection::start(&reg)?;
                        match conn.delegated_result(ident) {
                            Ok(result) if terminal(&result) => return Ok(Some(result)),
                            Ok(_) => {
                                return start_replay(
                                    request,
                                    Some(conn),
                                    &mut waiters,
                                    &mut replays,
                                );
                            }
                            Err(error)
                                if error == "Unknown request identity"
                                    && request.may_submit(&reg)? =>
                            {
                                // This reservation can still spend quota. Recheck its immutable
                                // execution policy against the current operator grants.
                                let policy = conn.tool("sky_policy", util::obj(vec![]))?;
                                grants.authorize(&policy, sky::sealed::DEFAULT_CONTEXT_BUDGET)?;
                            }
                            Err(error) => return Err(error),
                        }
                        if let Some(error) = admission_error {
                            return Err(error);
                        }
                        conn
                    } else {
                        if !delegate {
                            return Err("Unknown request ID".into());
                        }
                        if let Some(error) = admission_error {
                            return Err(error);
                        }
                        // Pin the already resolved project, even if an input alias changes concurrently.
                        let mut canonical = args.clone();
                        util::set_field(&mut canonical, "project", util::s(&request.project));
                        grants.authorize(&canonical, grants.default_context())?;
                        let mut opts = scope(&base, &canonical)?;
                        if canonical.get("max_context_bytes").is_none()
                            && grants.default_context() < sky::sealed::DEFAULT_CONTEXT_BUDGET
                        {
                            opts.values.insert(
                                "max-context-bytes".into(),
                                vec![grants.default_context().to_string()],
                            );
                        }
                        let reg = agent::init(&base, &opts)?;
                        request.save(&reg, &canonical)?;
                        Connection::start(&reg)?
                    };
                    conn.tool(
                        "sky_submit",
                        util::obj(vec![
                            ("request_id", util::s(ident)),
                            ("task", util::s(task)),
                        ]),
                    )?;
                    request.mark_accepted()?;
                    let conn = Arc::new(Mutex::new(Some(conn)));
                    let active = Arc::new(AtomicBool::new(true));
                    jobs.insert(
                        key,
                        Job {
                            rpc_id: id.clone(),
                            connection: conn.clone(),
                            active: active.clone(),
                        },
                    );
                    let (id, ident) = (id.clone(), ident.to_owned());
                    waiters.push(thread::spawn(move || {
                        let result = loop {
                            let result = conn
                                .lock()
                                .map_err(|_| "Worker stopped".to_owned())
                                .and_then(|mut connection| {
                                    let result = connection
                                        .as_mut()
                                        .ok_or("Worker stopped")?
                                        .delegated_result(&ident);
                                    let running = result
                                        .as_ref()
                                        .ok()
                                        .and_then(|reply| reply.get("state"))
                                        .and_then(JsonValue::as_str)
                                        == Some("RUNNING");
                                    if !running {
                                        // Reap before releasing the lock, so a query cannot
                                        // reopen the saved job while this child owns it.
                                        drop(connection.take());
                                    }
                                    result
                                });
                            match result {
                                Ok(r)
                                    if r.get("state").and_then(JsonValue::as_str)
                                        == Some("RUNNING") =>
                                {
                                    thread::sleep(Duration::from_millis(250))
                                }
                                other => break other,
                            }
                        };
                        drop(request);
                        active.store(false, Ordering::Release);
                        send(&id, content(result, compact_replies));
                    }));
                    Ok(None)
                })();
                match action {
                    Ok(None) => continue,
                    Ok(Some(v)) => {
                        let delegate =
                            params.get("name").and_then(JsonValue::as_str) == Some("sky_delegate");
                        result_response(id, content(Ok(v), compact_replies && delegate))
                    }
                    Err(e) => result_response(id, content(Err(e), false)),
                }
            }
            _ => error_response(id, -32601, "Method not found"),
        };
        if write_response(&response).is_err() {
            break;
        }
    }
    closed.store(true, Ordering::Release);
    // Reap the fixed servers before this process releases its request leases.
    // Their detached jobs run independently and can be reopened by the next client.
    for job in jobs.values() {
        drop(job.connection.lock().unwrap().take());
    }
    for replay in &replays {
        drop(replay.connection.lock().unwrap().take());
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frame(bytes: Vec<u8>) -> Frame {
        let mut cursor = Cursor::new(bytes);
        read_frame(&mut cursor).unwrap().expect("frame")
    }

    fn error_code(response: &JsonValue) -> Option<i64> {
        response
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(JsonValue::as_i64)
    }

    fn error_message(response: &JsonValue) -> Option<&str> {
        response
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(JsonValue::as_str)
    }

    fn request_frame(text: &str) -> Frame {
        frame(format!("{text}\n").into_bytes())
    }

    fn rejection(frame: &Frame) -> JsonValue {
        match parse_frame(frame) {
            Ok(_) => panic!("frame must be rejected"),
            Err(response) => response,
        }
    }

    #[test]
    fn session_model_and_budget_require_matching_operator_grants() {
        let base = util::TempDir::new().unwrap();
        let config = r#"{"base_url":"http://127.0.0.1:1/v1","model":"fixture","api_key_env":"SKY_API_KEY","max_output_tokens":32}"#;
        util::write_new(&base.path().join("config.json"), config.as_bytes(), 0o600).unwrap();
        let mut opts = Opts::default();
        for (allow, ceiling) in [(false, 192_000), (true, 512_000), (true, 100_000)] {
            if allow {
                opts.values
                    .insert("allow-model".into(), vec!["granted".into()]);
                opts.values
                    .insert("max-context-bytes".into(), vec![ceiling.to_string()]);
            }
            let grants = SessionGrants::new(base.path(), &opts).unwrap();
            let schema = tools(base.path(), &grants, sky::mcp_server::ClientGuide::Codex);
            let properties = schema.get("tools").unwrap().as_array().unwrap()[0]
                .get("inputSchema")
                .unwrap()
                .get("properties")
                .unwrap();
            assert_eq!(properties.get("model").is_some(), allow);
            if allow {
                assert_eq!(
                    properties.get("model").unwrap().get("enum"),
                    Some(&util::strings(&["granted".into()]))
                );
            }
            let task = properties.get("task").unwrap();
            assert_eq!(task.get("minLength").unwrap().as_u64(), Some(1));
            assert_eq!(
                task.get("maxLength").unwrap().as_u64(),
                Some(selection::MAX_TASK_CHARS as u64)
            );
            assert!(
                task.get("description")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .contains(&selection::MAX_TASK_CHARS.to_string())
            );
            let checks = properties.get("checks").unwrap();
            assert!(
                properties
                    .get("check_inputs")
                    .unwrap()
                    .get("description")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .contains("indentation")
            );
            assert_eq!(checks.get("maxItems").unwrap().as_u64(), Some(16));
            assert!(
                checks
                    .get("description")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .contains("executable")
            );
            let create = properties.get("create").unwrap();
            assert!(
                create
                    .get("description")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .contains("check_inputs")
            );
            let limit = properties.get("max_context_bytes").unwrap();
            assert_eq!(limit.get("minimum").unwrap().as_u64(), Some(1));
            assert_eq!(limit.get("maximum").unwrap().as_u64(), Some(ceiling));
            assert!(
                limit
                    .get("description")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .contains(&ceiling.to_string())
            );
            assert_eq!(
                limit.get("default").unwrap().as_u64(),
                Some(192_000.min(ceiling))
            );
            let args = util::obj(vec![
                ("model", util::s("granted")),
                ("max_context_bytes", util::n(ceiling)),
            ]);
            assert_eq!(
                grants.authorize(&args, grants.default_context()).is_ok(),
                allow
            );
            assert!(
                grants
                    .authorize(&util::obj(vec![("model", util::s("other"))]), 1)
                    .is_err()
            );
            for bytes in [0, ceiling + 1] {
                assert!(
                    grants
                        .authorize(
                            &util::obj(vec![("max_context_bytes", util::n(bytes))]),
                            grants.default_context()
                        )
                        .is_err()
                );
            }
            assert!(
                grants
                    .authorize(&util::obj(vec![]), grants.default_context())
                    .is_ok()
            );
        }
    }

    #[test]
    fn capacity_errors_distinguish_busy_from_exhausted() {
        assert_eq!(capacity_error(false, true, SESSION_JOB_LIMIT - 1), None);
        assert_eq!(capacity_error(false, false, SESSION_JOB_LIMIT), None);
        assert!(capacity_error(true, true, 1).unwrap().contains("busy"));
        for active in [false, true] {
            assert!(
                capacity_error(active, true, SESSION_JOB_LIMIT)
                    .unwrap()
                    .contains("budget exhausted")
            );
        }
    }

    #[test]
    fn read_frame_bounds_storage_and_resumes_at_the_next_line() {
        assert!(read_frame(&mut Cursor::new(Vec::new())).unwrap().is_none());
        let boundary = {
            let mut bytes = vec![b'a'; MAX_RPC - 1];
            bytes.push(b'\n');
            bytes
        };
        let accepted = frame(boundary.clone());
        assert!(!accepted.oversized);
        assert_eq!(accepted.bytes, boundary);
        let ping = b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":1}\n";
        for size in [MAX_RPC, MAX_RPC + 1, MAX_RPC * 3] {
            let mut line = vec![b'a'; size];
            line.push(b'\n');
            line.extend_from_slice(ping);
            let mut cursor = Cursor::new(line);
            let first = read_frame(&mut cursor).unwrap().unwrap();
            assert!(first.oversized);
            assert_eq!(first.bytes.len(), MAX_RPC + 1);
            let second = read_frame(&mut cursor).unwrap().unwrap();
            assert_eq!(second.bytes, ping);
            assert!(read_frame(&mut cursor).unwrap().is_none());
        }
        let mut truncated = Cursor::new(vec![b'x'; MAX_RPC * 2]);
        assert!(read_frame(&mut truncated).unwrap().unwrap().oversized);
        assert!(read_frame(&mut truncated).unwrap().is_none());
    }

    #[test]
    fn malformed_frames_are_parse_errors_never_fatal() {
        let invalid_utf8 = frame(vec![0xff, 0xfe, b'\n']);
        let response = rejection(&invalid_utf8);
        assert_eq!(error_code(&response), Some(-32700));
        assert_eq!(error_message(&response), Some("Parse error"));
        let malformed_json = request_frame("{\"jsonrpc\":");
        let response = rejection(&malformed_json);
        assert_eq!(error_code(&response), Some(-32700));
        let mut oversized_bytes = vec![b' '; MAX_RPC + 1];
        oversized_bytes.push(b'\n');
        let response = rejection(&frame(oversized_bytes));
        assert_eq!(error_code(&response), Some(-32700));
        assert_eq!(
            error_message(&response),
            Some("MCP message exceeds the framing limit")
        );
        let unterminated = Frame {
            bytes: b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":1}".to_vec(),
            oversized: false,
        };
        let response = rejection(&unterminated);
        assert_eq!(error_code(&response), Some(-32700));
        assert_eq!(
            error_message(&response),
            Some("MCP message exceeds the framing limit")
        );
        for response in [rejection(&invalid_utf8), rejection(&malformed_json)] {
            assert_eq!(
                response.get("jsonrpc").and_then(JsonValue::as_str),
                Some("2.0")
            );
            assert!(matches!(response.get("id"), Some(JsonValue::Null)));
        }
    }

    #[test]
    fn envelope_validation_rejects_nonconforming_requests() {
        for (input, message) in [
            ("[]", "Invalid JSON-RPC request"),
            (
                "[{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":1}]",
                "Invalid JSON-RPC request",
            ),
            ("42", "Invalid JSON-RPC request"),
            ("{\"method\":\"ping\",\"id\":1}", "Invalid JSON-RPC request"),
            (
                "{\"jsonrpc\":\"1.0\",\"method\":\"ping\",\"id\":1}",
                "Invalid JSON-RPC request",
            ),
            ("{\"jsonrpc\":\"2.0\",\"id\":1}", "Invalid JSON-RPC request"),
            (
                "{\"jsonrpc\":\"2.0\",\"method\":42,\"id\":1}",
                "Invalid JSON-RPC request",
            ),
            (
                "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"params\":[],\"id\":1}",
                "Expected object params",
            ),
            (
                "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":1.5}",
                "Invalid JSON-RPC id",
            ),
            (
                "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":true}",
                "Invalid JSON-RPC id",
            ),
            (
                "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":{}}",
                "Invalid JSON-RPC id",
            ),
            (
                "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":[]}",
                "Invalid JSON-RPC id",
            ),
        ] {
            let response = rejection(&request_frame(input));
            assert_eq!(error_code(&response), Some(-32600), "{input}");
            assert_eq!(error_message(&response), Some(message), "{input}");
        }
    }

    #[test]
    fn envelope_validation_accepts_legal_id_and_params_forms() {
        let request = parse_frame(&request_frame(
            "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":7}",
        ))
        .unwrap();
        assert_eq!(request.id.and_then(|id| id.as_i64()), Some(7));
        assert!(request.params.as_object().unwrap().is_empty());
        let request = parse_frame(&request_frame(
            "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":-3}",
        ))
        .unwrap();
        assert_eq!(request.id.and_then(|id| id.as_i64()), Some(-3));
        let request = parse_frame(&request_frame(
            "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":\"abc\"}",
        ))
        .unwrap();
        assert_eq!(request.id.as_ref().and_then(JsonValue::as_str), Some("abc"));
        let request = parse_frame(&request_frame(
            "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"params\":{\"a\":1},\"id\":1}",
        ))
        .unwrap();
        assert_eq!(request.params.get("a").and_then(JsonValue::as_i64), Some(1));
    }

    #[test]
    fn absent_and_null_ids_are_notifications() {
        for input in [
            "{\"jsonrpc\":\"2.0\",\"method\":\"ping\"}",
            "{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":null}",
        ] {
            let request = parse_frame(&request_frame(input)).unwrap();
            assert!(request.id.is_none(), "{input}");
        }
    }

    #[test]
    fn valid_request_at_the_exact_boundary_is_accepted() {
        let padding = MAX_RPC - "{\"jsonrpc\":\"2.0\",\"method\":\"\",\"id\":1}\n".len();
        let method = "x".repeat(padding);
        let text = format!("{{\"jsonrpc\":\"2.0\",\"method\":\"{method}\",\"id\":1}}");
        let request = parse_frame(&request_frame(&text)).unwrap();
        assert_eq!(request.method.len(), padding);
        let mut beyond = format!("{text}x").into_bytes();
        beyond.push(b'\n');
        let response = rejection(&frame(beyond));
        assert_eq!(error_code(&response), Some(-32700));
    }
}
