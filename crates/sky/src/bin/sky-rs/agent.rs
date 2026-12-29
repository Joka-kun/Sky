//! Operator-owned fixed-scope MCP registration for standalone installations.

use std::collections::BTreeSet;
use std::path::Path;

use sky::json::JsonValue;
use sky::mcp_server::{NATIVE_PINS, verify_standalone};

use super::util::{self, n, obj, s, strings};
use super::{Opts, config, engine, selection};

fn bounded(opts: &Opts, key: &str, default: u64, max: u64) -> Result<u64, String> {
    match opts.one(key) {
        None => Ok(default),
        Some(text) => text
            .parse::<u64>()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| format!("--{key} must be between 1 and {max}")),
    }
}

pub fn init(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    create_registration(base, opts, false)
}

pub fn init_attached(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    let registration = create_registration(base, opts, true)?;
    if let Err(error) = super::project_config::attach(base, opts, &registration) {
        super::remove_orphan_policy(base, &registration)
            .map_err(|cleanup| format!("{error}; failed to remove orphan policy: {cleanup}"))?;
        return Err(error);
    }
    Ok(registration)
}

fn create_registration(base: &Path, opts: &Opts, attached: bool) -> Result<JsonValue, String> {
    let base = base.canonicalize().map_err(|e| e.to_string())?;
    let config = config::load(&base)?;
    let project = Path::new(opts.one("project").ok_or("--project is required")?)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if project.starts_with(&base) || base.starts_with(&project) {
        return Err("Project and installation must be disjoint".into());
    }
    let engine = engine::for_provider(&base, opts.one("engine"), &config.provider_name)?;
    let checks = opts.all("check");
    sky::admission::validate_check_count(checks.len())?;
    for (index, check) in checks.iter().enumerate() {
        let argv = selection::parse_command(check)
            .map_err(|error| sky::admission::check_error(index, error))?;
        if engine == engine::Engine::Host {
            sky::command::host_check_supported(&argv)?;
        }
    }
    let mut writes = opts.all("write");
    let creates = opts.all("create");
    let pinned = opts.all("check-input");
    let reads = opts.all("read");
    let scoped = opts.flag("scoped");
    if !scoped && !reads.is_empty() {
        return Err("--read requires --scoped".into());
    }
    let names: BTreeSet<_> = reads
        .iter()
        .chain(&writes)
        .chain(&pinned)
        .cloned()
        .collect();
    let names: Vec<_> = names.into_iter().collect();
    let build = opts.all("include-build-file");
    let selected = selection::select_for_task(
        &project,
        scoped.then_some(names.as_slice()),
        &writes,
        opts.flag("exclude-media"),
        &build,
    )?;
    // Resolve against the registration snapshot, not a second read of the
    // directory. Discovery excludes pinned checks from both source set modes.
    if let Some(literal) = opts.one("session-edit-contains") {
        writes.push(selected.unique_match(&reads, literal)?);
    } else if opts.one("max-changed-files").is_some() {
        for name in &reads {
            selected.source_text(name)?;
        }
    }
    let scope = selection::validate_scope(&project, &selected, &writes, &creates, scoped)?;
    let mut check_inputs = Vec::new();
    for name in pinned.into_iter().collect::<BTreeSet<_>>() {
        let input = selected
            .files
            .get(&name)
            .ok_or_else(|| format!("Missing check input: {name}"))?;
        if scope.writable.contains(&name) {
            return Err(format!("Check input must be read-only: {name}"));
        }
        check_inputs.push((name, s(&input.sha256)));
    }
    let mut policy = obj(vec![
        ("schema", n(2)),
        (
            "project",
            s(project.to_str().ok_or("Non-Unicode project path")?),
        ),
        (
            "installation",
            s(base.to_str().ok_or("Non-Unicode installation path")?),
        ),
        ("engine", s(engine.name())),
        ("allow_apply", JsonValue::Bool(false)),
        ("nested_workers", JsonValue::Bool(false)),
        (
            "native_subagents_disabled_in_project_config",
            JsonValue::Bool(opts.flag("codex")),
        ),
        ("write", strings(&writes)),
        ("create", strings(&creates)),
        ("checks", strings(&checks)),
        ("check_inputs", JsonValue::Object(check_inputs)),
        (
            "check_timeout",
            n(bounded(opts, "check-timeout", 120, 120)?),
        ),
        ("max_jobs", n(bounded(opts, "max-jobs", 8, 64)?)),
        ("max_parallel", n(bounded(opts, "max-parallel", 2, 8)?)),
    ]);
    if let Some(name) = opts.one("return-file") {
        selection::validate_relative(name)?;
        if !writes.iter().chain(&creates).any(|p| p == name) {
            return Err("--return-file must name an exact --write or --create file".into());
        }
        util::set_field(&mut policy, "return_file", s(name));
    }
    if attached {
        // Each attachment owns its own revocable policy, even for an identical scope.
        // Manual clients and concurrent attachment attempts cannot share this file.
        util::set_field(&mut policy, "integration_id", s(super::unique_id()));
    }
    if scoped {
        util::set_field(&mut policy, "scoped_inputs", strings(&names));
    }
    // Set internally by a source_set without a literal target.
    if let Some(raw) = opts.one("max-changed-files") {
        if !scoped {
            return Err("--max-changed-files requires --scoped".into());
        }
        let limit = raw
            .parse::<u64>()
            .ok()
            .filter(|n| (1..=64).contains(n))
            .ok_or("Invalid --max-changed-files")?;
        util::set_field(&mut policy, "max_changed_files", n(limit));
    }
    if opts.flag("exclude-media") {
        util::set_field(&mut policy, "exclude_media", JsonValue::Bool(true));
    }
    if !build.is_empty() {
        util::set_field(&mut policy, "include_build_files", strings(&build));
    }
    if opts.flag("parent-feedback") {
        if !cfg!(feature = "study-parent-feedback") {
            return Err("Build sky-rs with study-parent-feedback".into());
        }
        util::set_field(&mut policy, "parent_feedback", JsonValue::Bool(true));
    }
    if opts.flag("codex-handoff-only") {
        if !opts.flag("codex") || opts.flag("parent-feedback") {
            return Err("Handoff requires --codex without parent feedback".into());
        }
        util::set_field(&mut policy, "handoff_only", JsonValue::Bool(true));
    }
    if let Some(session) = opts.one("session-identity") {
        util::set_field(&mut policy, "session", s(session));
    }
    if opts.one("max-context-bytes").is_some() {
        let context_bytes = bounded(
            opts,
            "max-context-bytes",
            sky::sealed::DEFAULT_CONTEXT_BUDGET,
            sky::sealed::MAX_CONTEXT_BUDGET,
        )?;
        util::set_field(&mut policy, "max_context_bytes", n(context_bytes));
    }
    if let Some(model) = opts.one("model") {
        let resolved = config.with_model(model)?;
        util::set_field(&mut policy, "model", s(resolved.model));
    }
    for &(key, file) in NATIVE_PINS {
        if file == "runtime/python.path"
            && !base.join(file).try_exists().map_err(|e| e.to_string())?
        {
            util::set_field(&mut policy, key, s("absent"));
            continue;
        }
        let text = sky::contract::read_control_file(&base.join(file))?;
        util::set_field(&mut policy, key, s(sky::sha256::hex(text.as_bytes())));
    }
    let exe = super::install::installed_executable(&base)?;
    let bytes = sky::json::stringify(&policy);
    let sha = sky::sha256::hex(bytes.as_bytes());
    let folder = base.join("policies");
    util::ensure_dir(&folder, 0o700)?;
    let path = folder.join(format!("{sha}.json"));
    if attached || !path.try_exists().map_err(|e| e.to_string())? {
        util::write_new(&path, bytes.as_bytes(), 0o600)?;
    }
    verify_standalone(&path, &sha, exe.clone())?;
    registration(&path, &sha, &exe, &config.client_env())
}

pub(super) fn registration(
    path: &Path,
    sha: &str,
    exe: &Path,
    env_vars: &[String],
) -> Result<JsonValue, String> {
    let path = path.to_str().ok_or("Non-Unicode policy path")?;
    let mut env_vars = env_vars.to_vec();
    super::registration::forward_codex_env(&mut env_vars);
    let args = [
        "serve",
        "--standalone",
        "--policy",
        path,
        "--policy-sha256",
        sha,
    ];
    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("policy", s(path)),
        ("policy_sha256", s(sha)),
        (
            "mcp",
            obj(vec![
                (
                    "command",
                    s(exe.to_str().ok_or("Non-Unicode executable path")?),
                ),
                ("args", JsonValue::Array(args.into_iter().map(s).collect())),
                ("env_vars", strings(&env_vars)),
                ("startup_timeout_sec", n(20)),
                (
                    "tool_timeout_sec",
                    n(sky::mcp_server::TERMINAL_TOOL_TIMEOUT_SECONDS),
                ),
            ]),
        ),
    ]))
}

pub fn remove(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    if !opts.flag("yes") {
        return Err("Revoking a registration requires --yes and --policy-sha256".into());
    }
    let hash = opts
        .one("policy-sha256")
        .ok_or("--policy-sha256 is required")?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("Invalid SHA-256".into());
    }
    let folder = base
        .canonicalize()
        .map_err(|err| err.to_string())?
        .join("policies");
    let file = format!("{hash}.json");
    if let Some(path) = opts.one("policy")
        && Path::new(path) != folder.join(&file)
    {
        return Err("Policy is outside this installation or its name does not match".into());
    }
    // Only remove the content-addressed operator policy; retained runs belong
    // to the operator and revocation does not cancel an already running job.
    util::remove_operator_file(&folder.join(&file), hash, 4 * 1024 * 1024)?;
    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("revoked", s(hash)),
    ]))
}

pub fn doctor(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    let path = Path::new(opts.one("policy").ok_or("--policy is required")?);
    let sha = opts
        .one("policy-sha256")
        .ok_or("--policy-sha256 is required")?;
    let exe = super::install::installed_executable(base)?;
    let policy = verify_standalone(path, sha, exe)?;
    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("policy", policy),
        ("model_calls", n(0)),
    ]))
}
