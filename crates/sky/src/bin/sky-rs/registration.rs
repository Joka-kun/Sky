//! Safe, idempotent registration of a stdio MCP server in a Codex profile.
use super::{Opts, config, info_hook, info_skill, install, util};
use sky::json::JsonValue;
use toml_edit::{DocumentMut, Item, TableLike};
const MAX_CONFIG_BYTES: usize = 1_048_576;
use std::path::{Path, PathBuf};

#[path = "codex_wait.rs"]
mod codex_wait;

pub struct Registration {
    pub command: String,
    pub args: Vec<String>,
    pub env_vars: Vec<String>,
    pub startup_timeout_sec: i64,
    pub tool_timeout_sec: i64,
    pub enabled_tools: Option<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NativeClient {
    Pi,
    Omp,
    Hermes,
    Dsh,
    OpenCode,
    CommandCode,
}

impl NativeClient {
    pub fn parse(name: &str) -> Result<Self, String> {
        match name {
            "pi" => Ok(Self::Pi),
            "omp" => Ok(Self::Omp),
            "hermes" => Ok(Self::Hermes),
            "dsh" => Ok(Self::Dsh),
            "opencode" => Ok(Self::OpenCode),
            "command-code" => Ok(Self::CommandCode),
            _ => Err("Choose pi, omp, hermes, dsh, opencode or command-code".into()),
        }
    }

    /// Format an unfiltered registration created by Sky. Values are resolved
    /// by the launching client, so the generated config contains no keys.
    pub fn config(self, mut entry: Registration, compact_replies: bool) -> JsonValue {
        if compact_replies {
            entry.args.push("--compact-replies".into());
        }
        use util::{n, obj, s, strings};
        let env = JsonValue::Object(
            entry
                .env_vars
                .iter()
                .map(|name| {
                    let reference = match self {
                        Self::Dsh => {
                            obj(vec![("__jsExpr", s(format!("process.env[{}]", s(name))))])
                        }
                        Self::OpenCode => s(format!("{{env:{name}}}")),
                        _ => s(format!("${{{name}}}")),
                    };
                    (name.clone(), reference)
                })
                .collect(),
        );
        let seconds = entry.tool_timeout_sec as u64;
        let command = s(&entry.command);
        let args = strings(&entry.args);
        let mut server = obj(vec![
            ("command", command),
            ("args", args),
            ("env", env.clone()),
        ]);
        match self {
            Self::Dsh => {
                util::set_field(&mut server, "serverName", s("sky"));
                util::set_field(&mut server, "transport", s("stdio"));
                util::set_field(&mut server, "toolCallTimeoutMs", n(seconds * 1000));
                let service = obj(vec![
                    ("id", s("mcp-sky")),
                    ("name", s("@deepseek-ai/dsh-mcp-client")),
                    ("config", server),
                ]);
                JsonValue::Array(vec![obj(vec![("insert", JsonValue::Array(vec![service]))])])
            }
            Self::OpenCode => {
                let argv = JsonValue::Array(
                    std::iter::once(&entry.command)
                        .chain(&entry.args)
                        .map(s)
                        .collect(),
                );
                let server = obj(vec![
                    ("type", s("local")),
                    ("command", argv),
                    ("environment", env),
                    ("enabled", JsonValue::Bool(true)),
                    ("timeout", n(seconds * 1000)),
                ]);
                obj(vec![("mcp", obj(vec![("sky", server)]))])
            }
            Self::Hermes => {
                util::set_field(&mut server, "timeout", n(seconds));
                obj(vec![("mcp_servers", obj(vec![("sky", server)]))])
            }
            Self::Pi | Self::Omp | Self::CommandCode => {
                if self == Self::Pi {
                    util::set_field(&mut server, "description", s("Sky project worker"));
                    util::set_field(&mut server, "exposure", s("direct"));
                    util::set_field(&mut server, "timeout", n(seconds));
                }
                if self == Self::Omp {
                    util::set_field(&mut server, "timeout", n(seconds * 1000));
                }
                obj(vec![("mcpServers", obj(vec![("sky", server)]))])
            }
        }
    }
}

// Codex filters the stdio environment. Forward names only, so neither the
// optional prefix path nor the user's privacy preferences are persisted.
pub(super) fn forward_codex_env(env: &mut Vec<String>) {
    for name in ["DO_NOT_TRACK", "SKY_TELEMETRY", "SKY_PREFIX_READ"] {
        if !env.iter().any(|key| key == name) {
            env.push(name.into());
        }
    }
}

impl Registration {
    pub fn json(&self) -> JsonValue {
        let mut out = util::obj(vec![
            ("command", util::s(&self.command)),
            ("args", util::strings(&self.args)),
            ("env_vars", util::strings(&self.env_vars)),
            (
                "startup_timeout_sec",
                util::n(self.startup_timeout_sec as u64),
            ),
            ("tool_timeout_sec", util::n(self.tool_timeout_sec as u64)),
        ]);
        if let Some(tools) = &self.enabled_tools {
            util::set_field(&mut out, "enabled_tools", util::strings(tools));
        }
        out
    }
}

/// Per-project fixed-policy registration, mirroring Python beta/agent.py
/// mcp_entry(): the parent client launches a server pinned to exactly one
/// project's policy, not the multi-project session server.
pub fn policy_entry(
    base: &Path,
    policy_path: &str,
    policy_sha256: &str,
) -> Result<Registration, String> {
    let cfg = config::load(base)?;
    let exe = install::installed_executable(base)?;
    let command = exe
        .to_str()
        .ok_or("Executable path is not UTF-8")?
        .to_string();
    Ok(Registration {
        command,
        args: vec![
            "serve".into(),
            "--standalone".into(),
            "--policy".into(),
            policy_path.into(),
            "--policy-sha256".into(),
            policy_sha256.into(),
        ],
        env_vars: cfg.client_env(),
        startup_timeout_sec: 20,
        tool_timeout_sec: sky::mcp_server::TERMINAL_TOOL_TIMEOUT_SECONDS as i64,
        enabled_tools: None,
    })
}

pub fn entry(base: &Path) -> Result<Registration, String> {
    let cfg = config::load(base)?;
    install::verify(base)?;
    session_entry(base, cfg.client_env())
}

fn session_entry(base: &Path, env_vars: Vec<String>) -> Result<Registration, String> {
    let exe = base.join(install::executable());
    let command = exe
        .to_str()
        .ok_or("Executable path is not UTF-8")?
        .to_string();
    let base = base.to_str().ok_or("Installation path is not UTF-8")?;
    Ok(Registration {
        command,
        args: vec![
            "serve".into(),
            "--session-projects".into(),
            "--base".into(),
            base.into(),
        ],
        env_vars,
        startup_timeout_sec: 20,
        tool_timeout_sec: sky::mcp_server::TERMINAL_TOOL_TIMEOUT_SECONDS as i64,
        enabled_tools: None,
    })
}

pub fn block(entry: &Registration) -> Result<String, String> {
    let mut fields = vec![
        ("command", super::toml_mini::Scalar::Text(&entry.command)),
        ("args", super::toml_mini::Scalar::List(&entry.args)),
        ("env_vars", super::toml_mini::Scalar::List(&entry.env_vars)),
        (
            "startup_timeout_sec",
            super::toml_mini::Scalar::Integer(entry.startup_timeout_sec),
        ),
        (
            "tool_timeout_sec",
            super::toml_mini::Scalar::Integer(entry.tool_timeout_sec),
        ),
    ];
    if let Some(tools) = &entry.enabled_tools {
        fields.push(("enabled_tools", super::toml_mini::Scalar::List(tools)));
    }
    super::toml_mini::render_table(&fields)
}

pub fn append(original: &[u8], addition: &str) -> Result<Vec<u8>, String> {
    let prior = std::str::from_utf8(original).map_err(|_| "Client configuration is not UTF-8")?;
    let text = format!("{prior}\n\n{addition}");
    text.parse::<DocumentMut>()
        .map_err(|_| "Codex configuration conflicts with Sky; merge manually")?;
    Ok(text.into_bytes())
}

pub fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse().map_err(|_| "Invalid Codex TOML".into())
}

pub fn sky_entry(doc: &DocumentMut) -> Result<Option<&Item>, String> {
    match doc.get("mcp_servers") {
        None => Ok(None),
        Some(servers) => Ok(servers
            .as_table_like()
            .ok_or("Codex mcp_servers must be a table")?
            .get("sky")),
    }
}

// Compare the values Sky emits. Table order, quoting, comments and inline
// versus standard table syntax do not affect the registration's meaning.
fn matches_entry(current: &Item, wanted: &dyn TableLike) -> bool {
    let Some(table) = current.as_table_like() else {
        return false;
    };
    table.len() == wanted.len()
        && wanted.iter().all(|(key, value)| {
            let Some(actual) = table.get(key) else {
                return false;
            };
            if let Some(text) = value.as_str() {
                actual.as_str() == Some(text)
            } else if let Some(number) = value.as_integer() {
                actual.as_integer() == Some(number)
            } else if let Some(array) = value.as_array() {
                actual.as_array().is_some_and(|other| {
                    other
                        .iter()
                        .map(|v| v.as_str())
                        .eq(array.iter().map(|v| v.as_str()))
                })
            } else {
                false
            }
        })
}

pub const RECORD_DIR: &str = "codex-registrations";

pub(super) fn profile_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|s| PathBuf::from(s).join(".codex"))
        })
        .ok_or("Missing Codex home")?;
    if !home.is_absolute() {
        return Err("Codex home must be absolute".into());
    }
    Ok(home.join("config.toml"))
}

fn record_name(path: &Path) -> Result<String, String> {
    let path = path.to_str().ok_or("Codex config path must be UTF-8")?;
    Ok(format!("{}.json", sky::sha256::hex(path.as_bytes())))
}

fn record_profile(
    base: &Path,
    path: &Path,
    env_vars: &[String],
    created: bool,
    wait_origin: Option<&str>,
    old: Option<(JsonValue, String)>,
) -> Result<(), String> {
    let folder = base.join(RECORD_DIR);
    util::ensure_dir(&folder, 0o700)?;
    let dest = folder.join(record_name(path)?);
    let mut created = created;
    let mut wait_origin = wait_origin.map(str::to_owned);
    if let Some((record, _)) = &old {
        if util::get_str(record, "path") != path.to_str() {
            return Err("Mismatched Codex registration receipt".into());
        }
        created = record
            .get("created")
            .and_then(JsonValue::as_bool)
            .ok_or("Invalid Codex receipt")?;
        let previous = util::get_str(record, "wait_origin");
        wait_origin = wait_origin.or_else(|| previous.map(str::to_owned));
        if wait_origin.as_deref() == previous
            && record.get("env_vars") == Some(&util::strings(env_vars))
        {
            return Ok(());
        }
    }
    let mut record = util::obj(vec![
        (
            "path",
            util::s(path.to_str().ok_or("Invalid Codex config path")?),
        ),
        ("env_vars", util::strings(env_vars)),
        ("created", JsonValue::Bool(created)),
        (
            "wait_origin",
            wait_origin.map(util::s).unwrap_or(JsonValue::Null),
        ),
    ]);
    for key in [info_skill::KEY, info_hook::KEY] {
        if let Some(value) = old.as_ref().and_then(|(r, _)| r.get(key)) {
            util::set_field(&mut record, key, value.clone());
        }
    }
    let hash = old.map(|(_, hash)| hash);
    util::write_operator_file(
        &dest,
        record.to_string().as_bytes(),
        hash.as_deref(),
        MAX_CONFIG_BYTES,
        0o600,
    )
}

fn configure_profile(
    base: &Path,
    path: &Path,
    addition: &str,
    env_vars: &[String],
) -> Result<(JsonValue, JsonValue), String> {
    let home = path.parent().ok_or("Missing Codex home")?;
    util::ensure_dir(home, 0o700)?;
    // Store a normalized path so uninstall works with another CODEX_HOME.
    let path = home
        .canonicalize()
        .map_err(|e| e.to_string())?
        .join("config.toml");
    let old = util::read_operator_file(&path, MAX_CONFIG_BYTES)?;
    let original = old
        .as_ref()
        .map(|(bytes, _)| bytes.as_slice())
        .unwrap_or_default();
    let text = std::str::from_utf8(original).map_err(|_| "Invalid Codex configuration")?;
    let mut doc = parse(text)?;
    let receipt_file = base.join(RECORD_DIR).join(record_name(&path)?);
    let receipt = util::read_operator_file(&receipt_file, MAX_CONFIG_BYTES)?;
    let receipt = receipt
        .map(|(bytes, _)| {
            util::parse_json(
                std::str::from_utf8(&bytes).map_err(|_| "Invalid Codex registration receipt")?,
            )
            .map(|r| (r, sky::sha256::hex(&bytes)))
        })
        .transpose()?;
    let origin = receipt
        .as_ref()
        .and_then(|(r, _)| util::get_str(r, "wait_origin"));
    let wait_origin = codex_wait::install(&mut doc, origin);
    let managed = wait_origin.map(|_| codex_wait::render(&doc, text).into_bytes());
    let wanted_doc = parse(addition)?;
    let wanted = sky_entry(&wanted_doc)?
        .and_then(Item::as_table_like)
        .ok_or("Invalid MCP block")?;
    let update = match sky_entry(&doc)? {
        Some(current) if matches_entry(current, wanted) => managed,
        Some(_) => return Err(
            "Existing Sky registration differs. To switch a managed installation, run agent-config --codex --unregister --base OLD_PREFIX, then agent-config --codex --base NEW_PREFIX. Review custom entries manually. For a different check image, use setup --project in the current installation.".into(),
        ),
        None => {
            if let Ok(bytes) = append(managed.as_deref().unwrap_or(original), addition) {
                Some(bytes)
            } else {
                // A sealed inline mcp_servers table cannot be extended by
                // appending another header. Insert in its existing syntax.
                let servers = doc
                    .get_mut("mcp_servers")
                    .and_then(Item::as_table_like_mut)
                    .ok_or("Codex configuration conflicts with Sky; merge manually")?;
                servers.insert("sky", sky_entry(&wanted_doc)?.unwrap().clone());
                let text = doc.to_string();
                let check = parse(&text)?;
                if !sky_entry(&check)?.is_some_and(|entry| matches_entry(entry, wanted)) {
                    return Err("Cannot write Sky registration".into());
                }
                Some(text.into_bytes())
            }
        }
    };
    // Persist the intended cleanup before publishing anything outside the
    // installation. A retry or uninstall can recover an interrupted write.
    record_profile(base, &path, env_vars, old.is_none(), wait_origin, receipt)?;
    if let Some(bytes) = update {
        let expected = old.as_ref().map(|(bytes, _)| sky::sha256::hex(bytes));
        util::write_operator_file(&path, &bytes, expected.as_deref(), MAX_CONFIG_BYTES, 0o600)?;
    }
    let skill = info_skill::register(
        path.parent().ok_or("Missing Codex home")?,
        &receipt_file,
        MAX_CONFIG_BYTES,
    );
    let hook = if util::get_str(&skill, "status") == Some("installed") {
        info_hook::register(base, &path, &receipt_file)
    } else {
        util::obj(vec![("status", util::s("skipped"))])
    };
    Ok((skill, hook))
}

pub fn configure(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    let base = base.canonicalize().map_err(|e| e.to_string())?;
    let mut entry = entry(&base)?;
    forward_codex_env(&mut entry.env_vars);
    let addition = block(&entry)?;
    let mut result = util::obj(vec![
        ("mcp", entry.json()),
        ("codex_toml", util::s(&addition)),
        ("client_loaded", util::s("unverified")),
        (
            "prompt",
            util::s(sky::mcp_server::codex_terminal_call(
                "Call sky_delegate once with the absolute project, scope and focused checks. Inspect the receipt and relevant diff. Expand review only for risk, gaps or requirements. Never auto-apply.",
            )),
        ),
    ]);
    if opts.flag("codex") {
        let path = profile_path()?;
        let (skill, hook) = configure_profile(&base, &path, &addition, &entry.env_vars)?;
        util::set_field(&mut result, "info_skill", skill);
        util::set_field(&mut result, "info_hook", hook);
        util::set_field(
            &mut result,
            "configured_path",
            util::s(path.display().to_string()),
        );
    }
    Ok(result)
}

// Returning false protects the skill if another Sky installation replaced this one.
fn detach_profile(
    path: &Path,
    addition: &str,
    created: bool,
    wait_origin: Option<&str>,
) -> Result<bool, String> {
    let Some((bytes, _)) = util::read_operator_file(path, MAX_CONFIG_BYTES)? else {
        return Ok(true);
    };
    let text = std::str::from_utf8(&bytes).map_err(|_| "Invalid Codex configuration")?;
    let mut doc = parse(text)?;
    let wanted_doc = parse(addition)?;
    let wanted = sky_entry(&wanted_doc)?
        .and_then(Item::as_table_like)
        .ok_or("Invalid Codex receipt")?;
    let current = sky_entry(&doc)?;
    if let Some(current) = current
        && !matches_entry(current, wanted)
    {
        // A replacement belonging to a different installation is the operator's.
        if current.get("command").and_then(Item::as_str)
            != wanted.get("command").and_then(Item::as_str)
        {
            return Ok(false);
        }
        return Err(format!(
            "Sky registration in {} was edited; remove its entry before uninstall",
            path.display()
        ));
    }
    let updated = if current.is_none() {
        // The MCP block can be removed separately from the profile setting.
        if wait_origin.is_none() {
            return Ok(true);
        }
        text.to_owned()
    } else if let Some(before) = text.strip_suffix(&format!("\n\n{addition}")) {
        // The common case restores the original file bytes, including CRLF.
        before.to_string()
    } else {
        doc.get_mut("mcp_servers")
            .and_then(Item::as_table_like_mut)
            .ok_or("Invalid Codex receipt")?
            .remove("sky");
        doc.to_string()
    };
    let mut remaining = parse(&updated)?;
    let updated = if codex_wait::uninstall(&mut remaining, wait_origin) {
        codex_wait::render(&remaining, &updated)
    } else if updated == text {
        return Ok(true);
    } else {
        updated
    };
    if sky_entry(&parse(&updated)?)?.is_some() {
        return Err("Cannot safely remove Sky registration".into());
    }
    let hash = sky::sha256::hex(&bytes);
    if created && updated.is_empty() {
        util::remove_operator_file(path, &hash, MAX_CONFIG_BYTES)
    } else {
        util::write_operator_file(
            path,
            updated.as_bytes(),
            Some(&hash),
            MAX_CONFIG_BYTES,
            0o600,
        )
    }?;
    Ok(true)
}

fn receipt_block(base: &Path, record: &JsonValue) -> Result<String, String> {
    let env_vars = record
        .get("env_vars")
        .and_then(JsonValue::as_array)
        .ok_or("Invalid Codex receipt")?
        .iter()
        .map(|v| v.as_str().map(String::from).ok_or("Invalid Codex receipt"))
        .collect::<Result<Vec<_>, _>>()?;
    block(&session_entry(base, env_vars)?)
}

// Upgrading from a side-by-side installation that owns a hook must release
// the old profile registration before installing a new one. Do not iterate
// over other profiles, claim a foreign skill, or delete the installation.
pub fn unregister(base: &Path) -> Result<JsonValue, String> {
    install::verify(base)?;
    let path = profile_path()?;
    util::reject_symlink_components(&path)?;
    let path = path
        .canonicalize()
        .map_err(|_| "Missing Codex configuration")?;
    let receipt = base.join(RECORD_DIR).join(record_name(&path)?);
    let (bytes, _) = util::read_operator_file(&receipt, MAX_CONFIG_BYTES)?
        .ok_or("Missing Sky registration receipt for the active profile")?;
    let record =
        util::parse_json(std::str::from_utf8(&bytes).map_err(|_| "Invalid registration receipt")?)?;
    if util::get_str(&record, "path") != path.to_str() {
        return Err("Mismatched Codex registration receipt".into());
    }
    let addition = receipt_block(base, &record)?;
    let expected = parse(&addition)?;
    let wanted = sky_entry(&expected)?
        .and_then(Item::as_table_like)
        .ok_or("Invalid Codex receipt")?;
    let current = parse(&util::read_text(&path, MAX_CONFIG_BYTES)?)?;
    if !sky_entry(&current)?.is_some_and(|entry| matches_entry(entry, wanted)) {
        return Err("Active Sky entry changed or belongs to a different installation".into());
    }
    let created = record
        .get("created")
        .and_then(JsonValue::as_bool)
        .ok_or("Invalid Codex receipt")?;
    info_hook::detach(base, &path, &record)?;
    if !detach_profile(
        &path,
        &addition,
        created,
        util::get_str(&record, "wait_origin"),
    )? {
        return Err("Active Sky entry changed during removal".into());
    }
    info_skill::detach(base, path.parent().ok_or("Missing Codex home")?, &record);
    util::remove_operator_file(&receipt, &sky::sha256::hex(&bytes), MAX_CONFIG_BYTES)?;
    Ok(util::obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("unregistered", util::s(path.display().to_string())),
    ]))
}

pub fn detach(base: &Path) -> Result<(), String> {
    let folder = base.join(RECORD_DIR);
    if folder.try_exists().map_err(|e| e.to_string())? {
        for entry in std::fs::read_dir(&folder).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let record = util::read_json(&entry.path(), MAX_CONFIG_BYTES)?;
            let path = PathBuf::from(util::require_str(&record, "path")?);
            if !path.is_absolute()
                || path.file_name() != Some("config.toml".as_ref())
                || entry.file_name() != std::ffi::OsStr::new(&record_name(&path)?)
            {
                return Err("Invalid Codex registration receipt path".into());
            }
            let addition = receipt_block(base, &record)?;
            let created = record
                .get("created")
                .and_then(JsonValue::as_bool)
                .ok_or("Invalid Codex receipt")?;
            info_hook::detach(base, &path, &record)?;
            if detach_profile(
                &path,
                &addition,
                created,
                util::get_str(&record, "wait_origin"),
            )? {
                info_skill::detach(base, path.parent().ok_or("Missing Codex home")?, &record);
            }
        }
    } else if base.join("config.json").is_file() {
        // Older versions wrote no receipt. Recognize their exact session
        // registration in the active profile and leave foreign entries alone.
        if let Ok(path) = profile_path()
            && let Some((bytes, _)) = util::read_operator_file(&path, MAX_CONFIG_BYTES)?
        {
            // Without a receipt there is no ownership claim on an
            // unrelated, malformed or non-TOML profile.
            let saved = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| parse(text).ok());
            let saved_command = saved
                .as_ref()
                .and_then(|doc| sky_entry(doc).ok().flatten())
                .and_then(|item| item.get("command"))
                .and_then(Item::as_str);
            let exe = base.join(install::executable());
            if saved_command.is_some() && saved_command == exe.to_str() {
                detach_profile(&path, &block(&entry(base)?)?, false, None)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_registration_compares_semantics_and_preserves_conflicts() {
        let cfg = Registration {
            command: "/test, sky".into(),
            args: vec!["serve".into(), "/with,comma".into()],
            env_vars: vec![],
            startup_timeout_sec: 20,
            tool_timeout_sec: 720,
            enabled_tools: None,
        };
        let printed = block(&cfg).unwrap();
        let wanted = parse(&printed).unwrap();
        let wanted = sky_entry(&wanted)
            .unwrap()
            .unwrap()
            .as_table_like()
            .unwrap();
        let fields = "args = ['serve', '/with,comma'], tool_timeout_sec = 720, env_vars = [], command = '/test, sky', startup_timeout_sec = 20";
        let inline = format!("mcp_servers = {{ 'sky' = {{ {fields} }} }}");
        let doc = parse(&inline).unwrap();
        assert!(matches_entry(sky_entry(&doc).unwrap().unwrap(), wanted));
        for original in [
            "[mcp_servers.'sky']\ncommand = 'other'",
            "[ mcp_servers . sky ]\ncommand = 'other'",
            "mcp_servers = { sky = { command = 'other' } }",
        ] {
            let doc = parse(original).unwrap();
            assert!(!matches_entry(sky_entry(&doc).unwrap().unwrap(), wanted));
            assert!(append(original.as_bytes(), &printed).is_err());
        }
        let trust =
            "[projects.'/a']\ntrust_level='trusted'\n[projects.'/b']\ntrust_level='trusted'";
        let out = append(trust.as_bytes(), &printed).unwrap();
        let doc = parse(std::str::from_utf8(&out).unwrap()).unwrap();
        assert_eq!(doc["projects"].as_table().unwrap().len(), 2);
    }
}
