//! Operator-approved SSH targets. No tool argument becomes a shell command.
use super::{
    Opts, accounts, config, install, net, provider, session_mcp,
    util::{self, get_str, n, obj, require_str, s},
};
use sky::json::{self, JsonValue as Value};
use std::path::Path;
mod controller;
mod mcp;
mod runner;
pub use mcp::serve;

pub const HELP:&str="sky-rs target-add --target NAME --host SSH_ALIAS --remote-base /absolute/path --policy-sha256 HEX [--controller]
sky-rs target-list | target-remove --target NAME
sky-rs remote-check --target NAME
sky-rs remote-run --target NAME --request-id ID --task TEXT
sky-rs remote-config --target NAME [--target NAME ...] [--codex]
All commands accept --base DIR. Only registered names are available over MCP.
";
const LIMIT: usize = 131072;

#[derive(Clone)]
struct Target {
    host: String,
    root: String,
    sha: String,
    controller: bool,
}
impl Target {
    fn parse(doc: &Value) -> Result<Self, String> {
        let host = require_str(doc, "host")?;
        let root = require_str(doc, "remote_base")?;
        let sha = require_str(doc, "policy_sha256")?;
        if host.is_empty()
            || host.len() > 255
            || host.starts_with('-')
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err("Supply a safe SSH config alias".into());
        }
        if root.len() > 1024
            || !root.starts_with('/')
            || root[1..].split('/').any(|p| matches!(p, "" | "." | ".."))
            || !root
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        {
            return Err(
                "Expected absolute Linux installation path using letters, digits, /._-".into(),
            );
        }
        digest(&sha)?;
        Ok(Self {
            host,
            root,
            sha,
            controller: doc
                .get("controller")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}
fn digest(sha: &str) -> Result<(), String> {
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Expected SHA-256 policy pin".into());
    }
    Ok(())
}
fn registry(base: &Path) -> Result<(Value, Option<String>), String> {
    install::verify(base)?;
    let Some((bytes, _)) = util::read_operator_file(&base.join("runtime/targets.json"), LIMIT)?
    else {
        return Ok((obj(vec![]), None));
    };
    let targets =
        util::parse_json(std::str::from_utf8(&bytes).map_err(|_| "Invalid target registry")?)?;
    for (name, row) in targets.as_object().ok_or("Invalid target registry")? {
        accounts::name(name)?;
        Target::parse(row)?;
    }
    Ok((targets, Some(sky::sha256::hex(&bytes))))
}
fn selected(
    base: &Path,
    opts: &Opts,
) -> Result<std::collections::BTreeMap<String, Target>, String> {
    let (registry, _) = registry(base)?;
    let mut out = std::collections::BTreeMap::new();
    for key in opts.all("target") {
        let target = Target::parse(registry.get(&key).ok_or("Unknown SSH target")?)?;
        if out.insert(key, target).is_some() {
            return Err("Duplicate target".into());
        }
    }
    if out.is_empty() || out.len() > 16 {
        return Err("Select 1 to 16 SSH targets".into());
    }
    Ok(out)
}

pub fn command(cmd: &str, base: &Path, opts: &Opts) -> Result<i32, String> {
    if cmd == "__remote-worker" {
        return runner::run(base, opts);
    }
    let base = &base
        .canonicalize()
        .map_err(|_| "Missing Sky installation")?;
    if cmd != "target-list" && cmd != "remote-config" && opts.all("target").len() != 1 {
        return Err("Select exactly one --target".into());
    }
    let key = opts.one("target").unwrap_or("");
    let required = |k: &str| opts.one(k).map(s).ok_or_else(|| format!("Missing --{k}"));
    let result = match cmd {
        "target-add" | "target-remove" => {
            accounts::name(key)?;
            let (mut registry, old) = registry(base)?;
            if cmd == "target-add" {
                if registry.get(key).is_some() {
                    return Err("Target exists; explicitly remove it before replacement".into());
                }
                let row = obj(vec![
                    ("controller", Value::Bool(opts.flag("controller"))),
                    ("host", required("host")?),
                    ("remote_base", required("remote-base")?),
                    ("policy_sha256", required("policy-sha256")?),
                ]);
                Target::parse(&row)?;
                // A server-side provider needs no local setup. The first target
                // can therefore be the first file in this installation's runtime.
                util::ensure_dir(&base.join("runtime"), 0o700)?;
                util::set_field(&mut registry, key, row);
            } else {
                if registry.get(key).is_none() {
                    return Err("Unknown SSH target".into());
                }
                if let Value::Object(rows) = &mut registry {
                    rows.retain(|(k, _)| k != key);
                }
            }
            util::write_operator_file(
                &base.join("runtime/targets.json"),
                json::stringify(&registry).as_bytes(),
                old.as_deref(),
                LIMIT,
                0o600,
            )?;
            obj(vec![("ok", Value::Bool(true)), ("target", s(key))])
        }
        "target-list" => registry(base)?.0,
        "remote-config" => {
            let names = selected(base, opts)?;
            let exe = install::installed_executable(base)?;
            let mut args = vec![
                "serve".to_owned(),
                "--base".into(),
                base.display().to_string(),
            ];
            let controller = names.values().any(|t| t.controller);
            for name in names.keys() {
                args.extend(["--target".into(), name.clone()]);
            }
            if opts.flag("codex") {
                let mut doc = toml_edit::DocumentMut::new();
                let mut servers = toml_edit::Table::new();
                servers.set_implicit(true);
                servers["sky_remote"] = toml_edit::Item::Table(toml_edit::Table::new());
                doc["mcp_servers"] = toml_edit::Item::Table(servers);
                let entry = &mut doc["mcp_servers"]["sky_remote"];
                entry["command"] = toml_edit::value(exe.display().to_string());
                entry["args"] = toml_edit::value(args.into_iter().collect::<toml_edit::Array>());
                if controller {
                    let env = config::load(base)?.client_env();
                    if !env.is_empty() {
                        entry["env_vars"] =
                            toml_edit::value(env.into_iter().collect::<toml_edit::Array>());
                    }
                }
                entry["tool_timeout_sec"] = toml_edit::value(750i64);
                println!("{doc}");
                return Ok(0);
            }
            obj(vec![(
                "mcpServers",
                obj(vec![(
                    "sky_remote",
                    obj(vec![
                        ("command", s(exe.display().to_string())),
                        ("args", util::strings(&args)),
                    ]),
                )]),
            )])
        }
        _ => {
            let targets = selected(base, opts)?;
            let (tool, args) = if cmd == "remote-check" {
                ("sky_policy", obj(vec![]))
            } else {
                (
                    "sky_delegate",
                    obj(vec![
                        ("request_id", required("request-id")?),
                        ("task", required("task")?),
                    ]),
                )
            };
            controller::call(base, &targets[key], tool, args, Default::default())?
        }
    };
    let failed = match cmd {
        "remote-run" => get_str(&result, "state") != Some("SUCCEEDED"),
        "remote-check" => {
            if result.get("run_disk_ready").is_none() {
                return Err("Update the SSH runner to check remote disk space".into());
            }
            result.get("ok").and_then(Value::as_bool) != Some(true)
        }
        _ => false,
    };
    super::print_json(&result);
    Ok(if failed { 1 } else { 0 })
}
