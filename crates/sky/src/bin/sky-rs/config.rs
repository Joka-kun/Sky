// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! `setup` and `doctor` for the draft launcher.
//!
//! The launcher creates a temporary worker route for the configured protocol
//! and retains the upstream key.

use sky::container_engine::expected_image_architecture;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use sky::json::JsonValue;

use super::provider::{self, Bridge};
use super::util::{self, n, obj, opt_s, s};
use super::{Opts, VERSION};
use super::{accounts, engine, google};

#[derive(Debug, Clone)]
pub struct ConfigFile {
    pub provider_name: String,
    pub accounts: Vec<String>,
    pub chatgpt: bool,
    pub(super) turn_seconds: u64,
    pub base_url: String,
    pub model: String,
    pub model_source: &'static str,
    pub api_key_env: String,
    pub max_output_tokens: u64,
    pub reasoning_effort: String,
    omit_none_effort: bool,
}

impl ConfigFile {
    pub fn client_env(&self) -> Vec<String> {
        match self.provider_name.as_str() {
            "google" => vec![
                "SKY_GOOGLE_CLIENT_ID".into(),
                "SKY_GOOGLE_CLIENT_SECRET".into(),
            ],
            "controller" | "chatgpt" | "antigravity" => vec![],
            _ if !self.accounts.is_empty() => vec![],
            _ => vec![self.api_key_env.clone()],
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.provider_name == "antigravity" {
            crate::antigravity::validate_model(&self.model)?;
        }
        if self.provider_name == "google" {
            google::validate(&self.base_url)?
        }
        if !self.accounts.is_empty() {
            accounts::gateway(&self.provider_name)?;
            if self.accounts.len() > 32
                || self
                    .accounts
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    != self.accounts.len()
            {
                return Err("Use up to 32 distinct gateway profiles".into());
            }
            for a in &self.accounts {
                accounts::name(a)?;
            }
        }
        let mut worker = self.clone();
        if self.provider_name != "gateway" || self.base_url.starts_with("https://") {
            provider::endpoint(&self.base_url, &self.provider_name)?;
            worker.base_url = "http://127.0.0.1:1/v1".into();
        }
        sky::model_client::Config::parse(&worker.text()).map(|_| ())
    }

    pub fn with_model(&self, model: &str) -> Result<Self, String> {
        let mut updated = self.clone();
        updated.model = model.to_owned();
        if updated.provider_name == "antigravity" {
            updated.reasoning_effort = crate::antigravity::effort(model).unwrap_or("none").into();
        }
        updated.model_source = "override";
        updated
            .validate()
            .map_err(|e| format!("Invalid model override: {e}"))?;
        Ok(updated)
    }

    pub fn worker_route(&self, base: &Path) -> Result<(Self, Option<Bridge>), String> {
        if self.provider_name == "antigravity" {
            return Err("Antigravity requires a local scoped agent run".into());
        }
        let bridge = if self.chatgpt {
            Bridge::chatgpt(base.to_owned(), &self.model, self.turn_seconds)?
        } else if self.provider_name == "google" {
            google::validate(&self.base_url)?;
            Bridge::with_secret(&self.base_url, &self.model, google::token(base)?, "google")?
        } else if self.provider_name == "controller" {
            let port = std::env::var("SKY_CONTROLLER_PORT")
                .ok()
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|v| *v != 0)
                .ok_or("This worker needs an SSH controller")?;
            Bridge::start(
                &format!("http://127.0.0.1:{port}/v1"),
                &self.model,
                "SKY_CONTROLLER_TOKEN",
                "controller",
            )?
        } else if !self.accounts.is_empty() {
            Bridge::with_secret(
                &self.base_url,
                &self.model,
                accounts::select(base, self, true)?,
                &self.provider_name,
            )?
        } else {
            Bridge::start(
                &self.base_url,
                &self.model,
                &self.api_key_env,
                &self.provider_name,
            )?
        };
        let mut worker = self.clone();
        // Only the custom/gateway adapter treats "none" as an omitted field.
        // Both Responses adapters and the stdio relay forward an explicit "none".
        worker.omit_none_effort = bridge.omit_none_effort;
        worker.chatgpt = false;
        worker.base_url = bridge.url.clone();
        worker.api_key_env = "SKY_WORKER_ROUTE_TOKEN".into();
        Ok((worker, Some(bridge)))
    }

    pub fn to_json_value(&self) -> JsonValue {
        self.worker_json(false)
    }

    fn worker_json(&self, prefix_requested: bool) -> JsonValue {
        let mut value = obj(vec![
            ("base_url", s(self.base_url.clone())),
            ("model", s(self.model.clone())),
            ("api_key_env", s(self.api_key_env.clone())),
            ("max_output_tokens", n(self.max_output_tokens)),
            ("reasoning_effort", s(self.reasoning_effort.clone())),
            (
                "economy",
                obj(vec![
                    ("selective_inputs", JsonValue::Bool(true)),
                    (
                        "prefill_sources",
                        JsonValue::Bool(cfg!(feature = "standalone-client") && !prefix_requested),
                    ),
                    ("prefill_references", JsonValue::Bool(false)),
                    ("lazy_tools", JsonValue::Bool(true)),
                    ("compact_inputs", JsonValue::Bool(true)),
                    // Keep age-based history masking opt-in. Replacing an old tool
                    // result breaks the cached prefix without freeing canonical space.
                    // The loop still compacts history at the context budget.
                    ("brief", JsonValue::Bool(true)),
                ]),
            ),
        ]);
        if self.omit_none_effort {
            util::set_field(&mut value, "omit_none_effort", JsonValue::Bool(true));
        }
        value
    }

    pub fn text(&self) -> String {
        // An explicit prefix selects the existing single-file path. Do not
        // pre-read a different file if that path is outside this task's scope.
        // Leave the saved setup independent of the current session.
        sky::json::stringify(&self.worker_json(std::env::var_os("SKY_PREFIX_READ").is_some()))
    }
}

pub fn load(base: &Path) -> Result<ConfigFile, String> {
    let path = base.join("config.json");
    let text =
        util::read_text(&path, 1_048_576).map_err(|e| format!("Sky setup is incomplete: {e}"))?;
    parse_text(&text)
}

pub fn parse_text(text: &str) -> Result<ConfigFile, String> {
    let raw = util::parse_json(text)?;
    let installed_url = util::require_str(&raw, "base_url")?;
    let base_url = match (raw.get("provider"), raw.get("upstream_url")) {
        (None, None) => installed_url,
        (Some(kind), None) if kind.as_str() == Some("chatgpt") => "http://127.0.0.1:1/v1".into(),
        (Some(kind), Some(url))
            if matches!(
                kind.as_str(),
                Some(
                    "custom"
                        | "opencode-go"
                        | provider::LOOPBACK_RESPONSES
                        | "google"
                        | "omniroute"
                        | "omp"
                        | "controller"
                        | "antigravity"
                )
            ) =>
        {
            let url = url.as_str().ok_or("Invalid upstream URL")?;
            url.to_owned()
        }
        _ => return Err("Unsupported provider configuration".into()),
    };
    if raw.get("provider").is_none() && !base_url.starts_with("https://") {
        sky::model_client::Config::parse(text)?;
    }
    // The core config parser is the single validator for routes, key names,
    // model names, token limits and reasoning effort.
    let mut config = ConfigFile {
        accounts: match raw.get("accounts") {
            None => Vec::new(),
            Some(JsonValue::Array(items)) => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or("Invalid account"))
                .collect::<Result<Vec<_>, _>>()?,
            _ => return Err("Expected gateway account names".into()),
        },
        provider_name: raw
            .get("provider")
            .and_then(JsonValue::as_str)
            .unwrap_or(if base_url.starts_with("https://") {
                "custom"
            } else {
                "gateway"
            })
            .to_owned(),
        chatgpt: raw.get("provider").and_then(JsonValue::as_str) == Some("chatgpt"),
        turn_seconds: turn_budget(
            raw.get("model_turn_seconds")
                .map(|v| v.as_u64().unwrap_or(0)),
        )?,
        base_url,
        model: util::require_str(&raw, "model")?,
        model_source: "config",
        api_key_env: util::require_str(&raw, "api_key_env")?,
        max_output_tokens: raw
            .get("max_output_tokens")
            .and_then(JsonValue::as_u64)
            .ok_or("missing max_output_tokens")?,
        omit_none_effort: false,
        reasoning_effort: raw
            .get("reasoning_effort")
            .and_then(JsonValue::as_str)
            .unwrap_or("high")
            .to_string(),
    };
    // The first adapter always stored the HTTP default "high" even
    // for a Medium slug. Never upgrade an existing installation on load.
    if config.provider_name == "antigravity" {
        config.reasoning_effort = crate::antigravity::effort(&config.model)
            .unwrap_or("none")
            .into();
    }
    config.validate()?;
    Ok(config)
}

fn turn_budget(seconds: Option<u64>) -> Result<u64, String> {
    let seconds = seconds.unwrap_or(300);
    if !(30..=900).contains(&seconds) {
        return Err("--model-turn-seconds must be in 30..900".into());
    }
    Ok(seconds)
}

pub(super) fn create_config(opts: &Opts) -> Result<ConfigFile, String> {
    if opts.flag("chatgpt")
        && ["provider", "base-url", "key-env"]
            .iter()
            .any(|k| opts.one(k).is_some())
    {
        return Err("ChatGPT uses its own fixed issuer and route".into());
    }
    let kind = opts.one("provider").unwrap_or("");
    if opts.flag("headless") && !opts.flag("chatgpt") && kind != "google" {
        return Err("--headless requires Google or ChatGPT".into());
    }
    if kind != "google"
        && (opts.one("google-project").is_some() || opts.one("google-location").is_some())
    {
        return Err("Google options require --provider google".into());
    }
    if kind == "antigravity" {
        if ["account", "max-output-tokens"]
            .iter()
            .any(|k| opts.one(k).is_some())
        {
            return Err("Antigravity manages its own account and output limit".into());
        }
    } else if opts.one("agy-bin").is_some() {
        return Err("--agy-bin requires --provider antigravity".into());
    }
    if matches!(kind, "google" | "controller" | "antigravity")
        && (opts.one("base-url").is_some() || opts.one("key-env").is_some())
    {
        return Err("This provider uses its own fixed route".into());
    }
    if opts.one("account").is_some() && opts.one("key-env").is_some() {
        return Err("Choose saved accounts or a gateway environment key".into());
    }
    let preset = match opts.one("provider") {
        Some("opencode-go") => true,
        None
        | Some(
            "custom"
            | provider::LOOPBACK_RESPONSES
            | "controller"
            | "omniroute"
            | "omp"
            | "google"
            | "antigravity",
        ) => false,
        Some(other) => return Err(format!("Unknown provider: {other}")),
    };
    let base_url = match kind {
        "google" => google::endpoint(
            opts.one("google-project")
                .ok_or("Supply --google-project")?,
            opts.one("google-location").unwrap_or("us-central1"),
        )?,
        "controller" | "antigravity" => "http://127.0.0.1:1/v1".to_string(),
        "omniroute" | "omp" => opts
            .one("base-url")
            .unwrap_or(accounts::gateway(kind)?)
            .to_string(),
        _ => opts
            .one("base-url")
            .unwrap_or(if preset {
                "https://opencode.ai/zen/go/v1"
            } else {
                "http://127.0.0.1:20128/v1"
            })
            .to_string(),
    };
    if opts.one("provider").is_some() {
        provider::endpoint(&base_url, kind)?;
        if preset && base_url.trim_end_matches('/') != "https://opencode.ai/zen/go/v1" {
            return Err(
                "Use --provider custom and an explicit --key-env for a different endpoint".into(),
            );
        }
    }
    let model = opts
        .one("model")
        .or(preset.then_some("deepseek-v4.1-flash"))
        .or(opts
            .flag("chatgpt")
            .then_some(super::oauth::PREFERRED_MODEL))
        .ok_or("Use setup --model to select a provider model.")?
        .to_string();
    let api_key_env = opts
        .one("key-env")
        .unwrap_or(if preset {
            "OPENCODE_API_KEY"
        } else {
            match kind {
                "omniroute" => "OMNIROUTE_API_KEY",
                "omp" => "OMP_AUTH_GATEWAY_TOKEN",
                "controller" => "SKY_CONTROLLER_TOKEN",
                _ => "SKY_API_KEY",
            }
        })
        .to_string();
    let (model, reasoning_effort) = if kind == "antigravity" {
        let id = match opts.one("reasoning-effort") {
            Some(level) => crate::antigravity::variant(&model, level)?,
            None => model,
        };
        let level = crate::antigravity::effort(&id)
            .unwrap_or("none")
            .to_string();
        (id, level)
    } else {
        (
            model,
            opts.one("reasoning-effort").unwrap_or("high").to_string(),
        )
    };
    // Apply the default only when creating a configuration. Existing limits
    // (including an explicit 12000) remain authoritative across upgrades.
    let max_output_tokens = match opts.one("max-output-tokens") {
        Some(text) => {
            let value: u64 = text
                .parse()
                .map_err(|_| "max output tokens must be an integer")?;
            if !(1..=sky::model_client::MAX_OUTPUT_TOKENS_CEILING).contains(&value) {
                return Err(format!(
                    "--max-output-tokens must be between 1 and {}",
                    sky::model_client::MAX_OUTPUT_TOKENS_CEILING
                ));
            }
            value
        }
        None => sky::model_client::DEFAULT_MAX_OUTPUT_TOKENS,
    };
    let turn_seconds = match opts.one("model-turn-seconds") {
        Some(_) if !opts.flag("chatgpt") => {
            return Err("--model-turn-seconds requires --chatgpt".into());
        }
        Some(text) => turn_budget(Some(text.parse().map_err(
            |_| "Model turn budget must be an integer between 30 and 900 seconds.",
        )?))?,
        None => turn_budget(None)?,
    };
    let config = ConfigFile {
        accounts: opts.all("account"),
        provider_name: if opts.flag("chatgpt") {
            "chatgpt"
        } else {
            opts.one("provider")
                .unwrap_or(if base_url.starts_with("https://") {
                    "custom"
                } else {
                    "gateway"
                })
        }
        .to_owned(),
        chatgpt: opts.flag("chatgpt"),
        turn_seconds,
        base_url,
        model,
        model_source: "config",
        api_key_env,
        max_output_tokens,
        reasoning_effort,
        omit_none_effort: false,
    };
    config
        .validate()
        .map_err(|e| format!("Invalid setup configuration: {e}"))?;
    Ok(config)
}

fn bounded_pipe(mut reader: impl Read) -> std::io::Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.by_ref().take(1_048_577).read_to_end(&mut data)?;
    Ok(data)
}

fn inspect_image_architecture(mut command: Command, image: &str) -> Result<(), String> {
    // container_engine::provision intentionally does not expose the inspected
    // Architecture field. Reuse its pinned/sanitized engine command for one
    // follow-up inspection rather than trusting a mutable image reference.
    let mut child = command
        .args(["image", "inspect", image])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "Cannot start OCI CLI".to_string())?;
    let stdout = child.stdout.take().ok_or("Missing engine stdout")?;
    let stderr = child.stderr.take().ok_or("Missing engine stderr")?;
    let stdout_reader = std::thread::spawn(move || bounded_pipe(stdout));
    let stderr_reader = std::thread::spawn(move || bounded_pipe(stderr));
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|_| "Cannot wait for OCI process".to_string())?
        {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("OCI image inspection timed out".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| "OCI reader stopped".to_string())?
        .map_err(|_| "Cannot read OCI stdout".to_string())?;
    let _stderr = stderr_reader
        .join()
        .map_err(|_| "OCI reader stopped".to_string())?
        .map_err(|_| "Cannot read OCI stderr".to_string())?;
    if stdout.len() > 1_048_576 {
        return Err("Invalid image inspection".into());
    }
    if !status.success() {
        return Err("The pinned worker image could not be inspected after download.".into());
    }
    let text = std::str::from_utf8(&stdout).map_err(|_| "Invalid image inspection")?;
    let rows = sky::json::parse_control(text).map_err(|_| "Invalid image inspection")?;
    let inspected = rows
        .as_array()
        .and_then(|items| items.first())
        .ok_or("Invalid image inspection")?;
    let architecture = inspected
        .get("Architecture")
        .and_then(JsonValue::as_str)
        .ok_or("Invalid image inspection")?;
    let expected = expected_image_architecture();
    if architecture != expected {
        return Err(format!(
            "Expected volume-free linux/{expected} toolchain image"
        ));
    }
    Ok(())
}

/// Idempotent setup write: an identical existing file is a tolerated partial
/// prefix (skip), different content is a hard error, otherwise publish
/// atomically and record for rollback. Mirrors beta/sky.py setup items.
fn write_setup_item(path: &Path, bytes: &[u8], written: &mut Vec<PathBuf>) -> Result<(), String> {
    if let Ok(existing) = std::fs::read(path) {
        if existing == bytes {
            return Ok(());
        }
        return Err(format!(
            "Partial setup data differs from this setup: {}",
            path.display()
        ));
    }
    util::write_new(path, bytes, 0o600)?;
    written.push(path.to_path_buf());
    Ok(())
}

fn credentials_saved(base: &Path) -> Result<bool, String> {
    let doc = crate::oauth_store::Session::open(base)?.load()?;
    Ok(doc
        .get("refresh_token")
        .and_then(JsonValue::as_str)
        .is_some_and(|s| !s.is_empty()))
}

fn chatgpt_catalog(base: &Path) -> Result<Vec<String>, String> {
    if !credentials_saved(base)? {
        super::oauth::login(base, false)?;
    }
    super::oauth::models(base)
}

pub fn setup(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    if let Some(project) = opts.one("project") {
        return setup_project_image(base, opts, project);
    }
    if opts.flag("headless") {
        setup_with_catalog(base, opts, |base| {
            if !credentials_saved(base)? {
                super::oauth::login_mode(base, false, true)?
            }
            super::oauth::models(base)
        })
    } else {
        setup_with_catalog(base, opts, chatgpt_catalog)
    }
}

/// Binds an operator-approved container image to one canonical project path
/// on an already-configured Docker/Podman installation without altering the
/// installation's default image or model settings.
fn setup_project_image(base: &Path, opts: &Opts, project_arg: &str) -> Result<JsonValue, String> {
    if opts.flag("chatgpt")
        || opts.flag("headless")
        || [
            "agy-bin",
            "account",
            "google-project",
            "google-location",
            "effort",
        ]
        .iter()
        .any(|key| opts.one(key).is_some())
        || opts.flag("native-sandbox")
        || opts.one("base-url").is_some()
        || opts.one("model").is_some()
        || opts.one("provider").is_some()
        || opts.one("key-env").is_some()
        || opts.one("reasoning-effort").is_some()
        || opts.one("model-turn-seconds").is_some()
        || opts.one("max-output-tokens").is_some()
        || opts.one("python").is_some()
        || opts.one("engine-endpoint").is_some()
    {
        return Err(
            "Project image binding only accepts --project, --image, --pull-image, and matching --engine."
                .into(),
        );
    }
    let image = opts.one("image").ok_or(
        "Project image binding requires --image repository@sha256:digest or sha256:digest",
    )?;
    super::install::verify(base).map_err(|error| {
        format!(
            "Expected an installed Sky prefix at {}: {error}",
            base.display()
        )
    })?;
    let base_canonical =
        std::fs::canonicalize(base).map_err(|e| format!("--base does not resolve: {e}"))?;
    if !base_canonical.join("config.json").exists() {
        return Err(
            "Configure the base installation with setup before binding project images.".into(),
        );
    }
    let project = std::fs::canonicalize(project_arg)
        .map_err(|e| format!("--project does not resolve: {e}"))?;
    if !project.is_dir() {
        return Err("--project must be an existing directory".into());
    }
    if project == base_canonical
        || project.starts_with(&base_canonical)
        || base_canonical.starts_with(&project)
    {
        return Err("Project and installation must be disjoint".into());
    }
    let project_str = project.to_str().ok_or("Non-Unicode project path")?;

    let engine_path = base_canonical.join("runtime/engine.json");
    let engine_text = sky::contract::read_control_file(&engine_path)
        .map_err(|e| format!("Base OCI engine is not configured: {e}"))?;
    let base_engine = sky::json::parse_control(&engine_text)
        .map_err(|_| "Invalid base OCI engine configuration".to_string())?;
    let kind = base_engine
        .get("engine")
        .and_then(JsonValue::as_str)
        .filter(|s| matches!(*s, "docker" | "podman"))
        .ok_or("Per-project images require a configured docker or podman installation")?;
    if let Some(requested) = opts.one("engine")
        && requested != kind
    {
        return Err(format!(
            "Requested --engine {requested} does not match installed engine {kind}"
        ));
    }
    let binary = PathBuf::from(
        base_engine
            .get("binary")
            .and_then(JsonValue::as_str)
            .ok_or("Missing pinned engine CLI in base engine configuration")?,
    );
    let endpoint = base_engine
        .get("endpoint")
        .and_then(JsonValue::as_str)
        .ok_or("Missing engine endpoint in base engine configuration")?;

    let profile =
        sky::container_engine::provision(kind, &binary, endpoint, image, opts.flag("pull-image"))?;
    inspect_image_architecture(
        sky::container_engine::Engine::load(&profile)?.command(),
        image,
    )?;
    let mut doc = util::parse_json(&profile.to_string())?;
    util::set_field(&mut doc, "project", s(project_str));
    let image_id = doc
        .get("image_id")
        .and_then(JsonValue::as_str)
        .ok_or("Provisioned OCI profile is missing image_id")?
        .to_string();

    let projects_dir = base_canonical.join(engine::PROJECT_PROFILES_DIR);
    util::ensure_dir(&projects_dir, 0o700)?;
    let target = engine::project_profile_path(&base_canonical, &project)?;
    let mut bytes = sky::json::stringify(&doc).into_bytes();
    bytes.push(b'\n');
    let staged = target.with_extension(format!("json.sky-stage-{}", super::unique_id()));
    util::write_new(&staged, &bytes, 0o600)?;
    if let Err(err) = util::atomic_rename(&staged, &target) {
        let _ = std::fs::remove_file(&staged);
        return Err(err);
    }

    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("version", s(VERSION)),
        ("project", s(project_str)),
        ("engine", s(kind)),
        ("image_id", s(image_id)),
        ("profile", s(target.display().to_string())),
    ]))
}

fn setup_with_catalog(
    base: &Path,
    opts: &Opts,
    chatgpt_catalog: fn(&Path) -> Result<Vec<String>, String>,
) -> Result<JsonValue, String> {
    let requested = opts.one("engine");
    let container = requested.filter(|s| matches!(*s, "podman" | "docker"));
    if requested
        .is_some_and(|s| !matches!(s, "podman" | "docker" | "native" | "native_macos" | "host"))
    {
        return Err("Unknown setup engine".into());
    }
    if opts.flag("native-sandbox")
        && requested.is_some_and(|s| !matches!(s, "native" | "native_macos"))
    {
        return Err("Choose one execution engine".into());
    }
    if container.is_none()
        && (opts.flag("pull-image")
            || opts.one("image").is_some()
            || opts.one("engine-endpoint").is_some())
    {
        return Err("Specify --engine docker or podman for an OCI installation".into());
    }
    let native = opts.flag("native-sandbox")
        || matches!(requested, Some("native" | "native_macos"))
        || requested.is_none() && cfg!(target_os = "macos");
    if native && !cfg!(target_os = "macos") {
        return Err("--native-sandbox is supported on macOS only.".into());
    }
    if requested.is_none() && !native {
        return Err(
            "Choose an isolated setup engine: pass --engine docker or --engine podman with a pinned image. \
             Use --engine host only as an explicit opt-in for trusted unsandboxed checks."
                .into(),
        );
    }
    let mut config = create_config(opts)?;
    if !cfg!(windows) && config.provider_name == "antigravity" && requested == Some("host") {
        return Err("Antigravity requires isolated Sky checks".into());
    }
    super::install::verify(base).map_err(|error| {
        format!(
            "Expected an installed Sky prefix at {}: {error}",
            base.display()
        )
    })?;
    let config_path = base.join("config.json");
    if config_path.exists() {
        return Err(
            "Already configured; use a fresh installation to change the beta configuration.".into(),
        );
    }
    let python = match opts.one("python") {
        Some(value) => {
            if value.contains(['\r', '\n']) {
                return Err("Python path must fit on one line".into());
            }
            let path = std::path::absolute(value)
                .map_err(|e| format!("Invalid Python path {value}: {e}"))?;
            if native && sky::command::is_virtualenv_python(&path) {
                return Err("The native sandbox cannot access a virtual environment. Select a system interpreter or a pinned container image.".into());
            }
            Some(sky::command::checked_python(&path)?.to_owned())
        }
        None => engine::find_executable("python3")
            .filter(|path| !native || !sky::command::is_virtualenv_python(path))
            .or_else(|| native.then(|| std::path::PathBuf::from("/usr/bin/python3")))
            .filter(|path| sky::command::checked_python(path).is_ok()),
    };
    util::ensure_dir(&base.join("runtime"), 0o700)?;

    let engine_name = container.unwrap_or(if native { "native_macos" } else { "host" });
    let engine_doc = if let Some(kind) = container {
        let endpoint = opts
            .one("engine-endpoint")
            .or_else(|| {
                if kind == "docker" && cfg!(windows) {
                    Some("npipe:////./pipe/dockerDesktopLinuxEngine")
                } else if kind == "docker" && cfg!(target_os = "linux") {
                    Some("unix:///var/run/docker.sock")
                } else {
                    None
                }
            })
            .ok_or("Specify --engine-endpoint unix:///absolute/path/to/local/socket")?;
        let binary = match sky::container_engine::wsl_launcher(kind, endpoint)? {
            Some(system_wsl) => system_wsl,
            None => engine::find_executable(kind)
                .ok_or("Container CLI not installed")?
                .canonicalize()
                .map_err(|e| e.to_string())?,
        };
        let image = opts
            .one("image")
            .ok_or("Container setup requires --image repository@sha256:digest")?;
        let profile = sky::container_engine::provision(
            kind,
            &binary,
            endpoint,
            image,
            opts.flag("pull-image"),
        )?;
        inspect_image_architecture(
            sky::container_engine::Engine::load(&profile)?.command(),
            image,
        )?;
        util::parse_json(&profile.to_string())?
    } else {
        obj(vec![
            ("engine", s(engine_name)),
            ("sandbox", s(if native { "seatbelt" } else { "none" })),
            ("container_profile", JsonValue::Null),
            ("container_required", JsonValue::Bool(false)),
            ("docker_required", JsonValue::Bool(false)),
        ])
    };
    if config.chatgpt {
        config.model = super::oauth::select_model(&chatgpt_catalog(base)?, opts.one("model"))?;
        config.validate()?;
    }
    let saved = if config.provider_name == "google" {
        if crate::oauth_store::Session::open(base)?
            .profiles()?
            .get("google")
            .is_none()
        {
            google::login(base, opts.flag("headless"))?;
        }
        google::token(base)?;
        true
    } else if !config.accounts.is_empty() {
        accounts::select(base, &config, false)?;
        true
    } else {
        config.chatgpt && credentials_saved(base)?
    };
    // Python setup contract (beta/sky.py): write config.json LAST, tolerate
    // an identical partial prefix, and unwind everything written if setup
    // fails — a failed setup must not wedge the installation.
    let mut written: Vec<PathBuf> = Vec::new();
    let setup_result = (|| -> Result<(), String> {
        let mut engine_bytes = sky::json::stringify(&engine_doc).into_bytes();
        engine_bytes.push(b'\n');
        write_setup_item(
            &base.join("runtime/engine.json"),
            &engine_bytes,
            &mut written,
        )?;

        if let Some(python) = python {
            let text = format!("{}\n", python.display());
            write_setup_item(
                &base.join("runtime/python.path"),
                text.as_bytes(),
                &mut written,
            )?;
        }

        if config.provider_name == "antigravity" {
            let executable = opts
                .one("agy-bin")
                .map(PathBuf::from)
                .or_else(|| engine::find_executable("agy"))
                .ok_or("Install agy or supply --agy-bin /absolute/path/to/agy")?;
            let pin = crate::antigravity::pin(&executable)?;
            write_setup_item(
                &base.join("runtime/antigravity.json"),
                pin.as_bytes(),
                &mut written,
            )?;
        }
        let mut stored = config.to_json_value();
        if config.chatgpt {
            util::set_field(&mut stored, "provider", s("chatgpt"));
            util::set_field(&mut stored, "model_turn_seconds", n(config.turn_seconds));
        } else if config.provider_name != "gateway" {
            util::set_field(&mut stored, "provider", s(&config.provider_name));
            util::set_field(&mut stored, "upstream_url", s(&config.base_url));
        }
        if !config.accounts.is_empty() {
            util::set_field(&mut stored, "accounts", util::strings(&config.accounts));
        }
        let mut config_bytes = sky::json::stringify(&stored).into_bytes();
        config_bytes.push(b'\n');
        write_setup_item(&config_path, &config_bytes, &mut written)?;
        Ok(())
    })();
    if let Err(err) = setup_result {
        for path in written.iter().rev() {
            let _ = std::fs::remove_file(path);
        }
        return Err(err);
    }

    let mut result = obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("version", s(VERSION)),
        ("configured", JsonValue::Bool(true)),
        ("model", s(config.model)),
        ("model_route", s("not_checked")),
        ("engine", s(engine_name)),
        ("container_profile", opt_s(container)),
        (
            "docker_required",
            JsonValue::Bool(container == Some("docker")),
        ),
        ("credentials_saved", JsonValue::Bool(saved)),
    ]);
    if let Some(name) = engine_doc
        .get("endpoint")
        .and_then(JsonValue::as_str)
        .and_then(|v| v.strip_prefix("wsl://"))
    {
        util::set_field(&mut result, "wsl_distribution", s(name));
    }
    Ok(result)
}

pub(super) fn report_run_disk(out: &mut JsonValue, free: Option<u64>) -> bool {
    use sky::admission::MIN_RUN_DISK_BYTES;
    let ready = free.is_some_and(|bytes| bytes >= MIN_RUN_DISK_BYTES);
    util::set_field(out, "run_disk_ready", JsonValue::Bool(ready));
    util::set_field(
        out,
        "run_disk_free_bytes",
        free.map(n).unwrap_or(JsonValue::Null),
    );
    util::set_field(out, "run_disk_min_bytes", n(MIN_RUN_DISK_BYTES));
    ready
}

fn probe_model(base: &Path, config: &ConfigFile) -> Result<(), String> {
    if config.chatgpt {
        return super::oauth::check_model(base, &config.model);
    }
    let (worker, bridge) = config.worker_route(base)?;
    let cfg = sky::model_client::Config::parse(&worker.text())?;
    let client = match &bridge {
        Some(b) => sky::model_client::Client::with_credential(cfg, b.token.clone())?,
        None => sky::model_client::Client::open(cfg)?,
    };
    let messages = util::parse_json(r#"[{"role":"user","content":"Reply with OK."}]"#)?;
    let tools = util::parse_json("[]")?;
    let cancel = AtomicBool::new(false);
    client
        .complete(
            &messages,
            &tools,
            sky::model_client::Deadline::after_secs(45)
                .ok_or("cannot compute model probe deadline")?,
            &cancel,
        )
        .map(|_| ())
}

pub(super) fn check_isolation(
    base: &Path,
    engine: &str,
    oci_profile: &Path,
    cancel: &AtomicBool,
    deadline: sky::model_client::Deadline,
) -> Result<(), String> {
    if engine == "host" {
        return Err(
            "Host checks are unsandboxed; doctor cannot verify worker isolation for --engine host"
                .into(),
        );
    }
    let probe = util::TempDir::new_in(base)?;
    let root = probe.path().canonicalize().map_err(|e| e.to_string())?;
    let workspace = root.join("workspace");
    let scratch = root.join("scratch");
    util::ensure_dir(&workspace, 0o700)?;
    util::ensure_dir(&scratch, 0o700)?;
    util::write_new(&workspace.join("input"), b"sky", 0o600)?;
    match engine {
        #[cfg(target_os = "macos")]
        "native_macos" => sky::command::probe_macos_sandbox_until(&root, cancel, deadline)?,
        "docker" | "podman" => {
            let row = sky::sealed::PolicyRow {
                id: "doctor".into(),
                argv: vec!["cat".into(), "input".into()],
                cwd: ".".into(),
                timeout: 30,
            };
            let paths = sky::command::CommandPaths {
                workspace: workspace.clone(),
                scratch,
                extra_read: Vec::new(),
            };
            let result = sky::container_engine::execute_profile(
                &row,
                &paths,
                cancel,
                deadline,
                oci_profile,
            )?;
            if result.exit_code != Some(0)
                || result.stdout != "sky"
                || result.output_truncated
                || result.timed_out
            {
                return Err("Container did not return the expected probe file".into());
            }
        }
        _ => return Err("Missing or unsupported check engine".into()),
    }
    if std::fs::read(workspace.join("input")).map_err(|_| "Probe input disappeared")? != b"sky" {
        return Err("Probe changed its sealed input".into());
    }
    Ok(())
}

pub fn doctor(base: &Path, opts: &Opts) -> Result<(JsonValue, i32), String> {
    super::install::verify(base)?;
    let config = load(base)?;
    let availability = engine::detect();
    let installed = engine::installed(base);
    let project = match opts.one("project") {
        Some(value) => Some(
            std::fs::canonicalize(value).map_err(|e| format!("--project does not resolve: {e}"))?,
        ),
        None => None,
    };
    let oci_profile = match &project {
        Some(proj) => engine::resolve_oci_profile(base, proj)?,
        None => base.join("runtime/engine.json"),
    };
    let (resolved_image, distro) = engine::profile_details(&oci_profile).unwrap_or_default();
    let project_images = engine::project_bindings(base)?;
    let controller = config.provider_name == "controller";
    let agent = config.provider_name == "antigravity";
    let key_available = if controller || agent {
        false
    } else if config.provider_name == "google" {
        google::token(base).is_ok()
    } else if !config.accounts.is_empty() {
        accounts::select(base, &config, false).is_ok()
    } else if config.chatgpt {
        credentials_saved(base)?
    } else {
        std::env::var_os(&config.api_key_env).is_some_and(|value| !value.is_empty())
    };
    let mut out = obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("version", s(VERSION)),
        ("native_core", s("sky-rs")),
        ("engine", opt_s(installed.as_deref())),
        ("image_id", opt_s(resolved_image.as_deref())),
        ("native_sandbox", JsonValue::Bool(availability.native_macos)),
        (
            "container_required",
            JsonValue::Bool(matches!(installed.as_deref(), Some("docker" | "podman"))),
        ),
        (
            "docker_required",
            JsonValue::Bool(installed.as_deref() == Some("docker")),
        ),
        (
            "podman_available",
            JsonValue::Bool(availability.podman.is_some()),
        ),
        (
            "docker_available",
            JsonValue::Bool(availability.docker.is_some()),
        ),
        (
            "python3",
            opt_s(availability.python3.as_ref().and_then(|p| p.to_str())),
        ),
        ("model", s(config.model.clone())),
        ("key_available", JsonValue::Bool(key_available)),
        ("model_route", s("not_checked")),
        ("model_probe_attempts", n(0)),
        ("container_cleanup_verified", JsonValue::Null),
    ]);
    if let Some(proj) = &project {
        util::set_field(&mut out, "project", s(proj.display().to_string()));
    }
    if !project_images.is_empty() {
        let rows = project_images
            .into_iter()
            .map(|(proj, image_id)| obj(vec![("project", s(proj)), ("image_id", s(image_id))]))
            .collect();
        util::set_field(&mut out, "project_images", JsonValue::Array(rows));
    }
    let mut ok = report_run_disk(&mut out, util::available_space(base).ok());
    let selected = installed.as_deref().unwrap_or("");
    if let Some(name) = &distro {
        util::set_field(&mut out, "wsl_distribution", s(name));
        util::set_field(&mut out, "docker_available", JsonValue::Bool(false));
    }
    if cfg!(windows) && agent && selected == "host" {
        // No interpreter or external program is allowed for acceptance.
        util::set_field(&mut out, "check_mode", s("builtin_only"));
    } else if let Err(error) = check_isolation(
        base,
        selected,
        &oci_profile,
        &AtomicBool::new(false),
        sky::model_client::Deadline::Unlimited,
    ) {
        ok = false;
        util::set_field(&mut out, "engine_error", s(error));
    } else if matches!(selected, "podman" | "docker") {
        if distro.is_some() {
            util::set_field(&mut out, "docker_available", JsonValue::Bool(true));
        }
        util::set_field(
            &mut out,
            "container_cleanup_verified",
            JsonValue::Bool(true),
        );
    }
    if agent {
        util::set_field(&mut out, "model_route", s("external_agent"));
        let readiness = crate::antigravity::executable(base).and_then(|exe| {
            if opts.flag("check-model") {
                Err("Antigravity does not support a model-only probe".to_string())
            } else {
                crate::antigravity::probe_settings(
                    &exe,
                    std::time::Instant::now() + std::time::Duration::from_secs(8),
                    || false,
                )
            }
        });
        if let Err(error) = readiness {
            ok = false;
            util::set_field(&mut out, "agent_error", s(error));
        }
    } else if controller {
        util::set_field(&mut out, "model_route", s("requires_ssh_controller"));
        if opts.flag("check-model") {
            ok = false;
        }
    } else if !key_available {
        ok = false;
        util::set_field(&mut out, "model_route", s("failed"));
        util::set_field(
            &mut out,
            "model_error",
            s(if config.chatgpt {
                "Missing ChatGPT session".to_string()
            } else if config.provider_name == "google" || !config.accounts.is_empty() {
                "Missing or invalid login profile".to_string()
            } else {
                format!("Missing API key in {}", config.api_key_env)
            }),
        );
    } else if ok && (opts.flag("check-model") || config.chatgpt) {
        match probe_model(base, &config) {
            Ok(()) => util::set_field(
                &mut out,
                "model_route",
                s(if config.chatgpt {
                    "catalog_verified"
                } else {
                    "ok"
                }),
            ),
            Err(error) => {
                ok = false;
                util::set_field(&mut out, "model_route", s("failed"));
                util::set_field(&mut out, "model_error", s(error));
            }
        }
        util::set_field(
            &mut out,
            "model_probe_attempts",
            n(u64::from(!config.chatgpt)),
        );
    }
    util::set_field(&mut out, "ok", JsonValue::Bool(ok));

    let run = base
        .join("runs")
        .join(format!("doctor-{}", super::unique_id()));
    util::ensure_dir(&run, 0o700)?;
    util::save_json(&run.join("RESULT.json"), &out)?;
    Ok((out, if ok { 0 } else { 1 }))
}

/// Changes one setting on an existing installation, in place.
///
/// `setup` refuses to run twice by design - an installation's model, engine and
/// image are meant to be fixed so a run cannot silently change what it spends or
/// where it executes. That rule is right for the identity of an installation but
/// wrong for tuning limits, which an operator should be able to adjust without
/// rebuilding everything.
///
/// So this deliberately exposes a *narrow* surface: only the per-response output
/// budget. It re-reads the current config, changes that one field, re-validates
/// the whole file through the normal parser, and writes it back. Everything else
/// is carried over untouched, including fields this build does not know about.
pub fn set_output_tokens(base: &Path, opts: &Opts) -> Result<JsonValue, String> {
    let text = opts
        .one("max-output-tokens")
        .ok_or("Supply --max-output-tokens N")?;
    let value: u64 = text
        .parse()
        .map_err(|_| "--max-output-tokens must be a positive integer")?;
    if !(1..=sky::model_client::MAX_OUTPUT_TOKENS_CEILING).contains(&value) {
        return Err(format!(
            "--max-output-tokens must be between 1 and {}",
            sky::model_client::MAX_OUTPUT_TOKENS_CEILING
        ));
    }

    let path = base.join("config.json");
    let current =
        util::read_text(&path, 1_048_576).map_err(|e| format!("Sky setup is incomplete: {e}"))?;
    let mut doc = util::parse_json(&current)?;
    if util::get_str(&doc, "provider") == Some("antigravity") {
        return Err("Antigravity manages its own output limit".into());
    }
    let previous = doc
        .get("max_output_tokens")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);

    util::set_field(&mut doc, "max_output_tokens", n(value));

    // Re-parse through the real loader so an edited file cannot become one that
    // `run` would reject later. If this fails, nothing is written.
    let candidate = sky::json::stringify(&doc);
    parse_text(&candidate).map_err(|e| format!("Refusing to write an invalid config: {e}"))?;

    let mut bytes = candidate.into_bytes();
    bytes.push(b'\n');
    // config.json already exists, so write_next cannot be used: it refuses to
    // replace. Write a sibling and rename over the original, which keeps the
    // file either fully old or fully new if the process dies mid-write.
    let staged = path.with_extension("json.sky-config");
    util::write_new(&staged, &bytes, 0o600)?;
    if let Err(e) = util::atomic_rename(&staged, &path) {
        let _ = std::fs::remove_file(&staged);
        return Err(e);
    }

    Ok(obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("previous_max_output_tokens", n(previous)),
        ("max_output_tokens", n(value)),
        ("ceiling", n(sky::model_client::MAX_OUTPUT_TOKENS_CEILING)),
        ("config", s(path.display().to_string())),
        (
            "note",
            s("This bounds one model response. Reasoning is charged against it."),
        ),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_budget_defaults_only_on_new_setup_and_respects_explicit_limits() {
        let mut opts = Opts::default();
        opts.values.insert("model".into(), vec!["fixture".into()]);
        let default = create_config(&opts).unwrap().max_output_tokens;
        assert_eq!(default, 24_000);
        assert!(super::super::help_text("setup").contains(&format!("default {default},")));
        for limit in [
            1,
            12_000,
            32_000,
            sky::model_client::MAX_OUTPUT_TOKENS_CEILING,
        ] {
            opts.values
                .insert("max-output-tokens".into(), vec![limit.to_string()]);
            assert_eq!(create_config(&opts).unwrap().max_output_tokens, limit);
        }
        for invalid in ["0", "64001", "-1"] {
            opts.values
                .insert("max-output-tokens".into(), vec![invalid.into()]);
            assert!(create_config(&opts).is_err());
        }
    }

    #[test]
    fn run_disk_report_matches_admission_including_unknown_space() {
        let minimum = sky::admission::MIN_RUN_DISK_BYTES;
        for (free, ready) in [
            (None, false),
            (Some(minimum - 1), false),
            (Some(minimum), true),
        ] {
            let mut out = obj(vec![]);
            assert_eq!(report_run_disk(&mut out, free), ready);
            assert_eq!(
                out.get("run_disk_ready").and_then(JsonValue::as_bool),
                Some(ready)
            );
            assert_eq!(
                out.get("run_disk_min_bytes").and_then(JsonValue::as_u64),
                Some(minimum)
            );
            assert_eq!(
                out.get("run_disk_free_bytes"),
                Some(&free.map(n).unwrap_or(JsonValue::Null))
            );
        }
    }

    #[test]
    fn chatgpt_setup_reports_credentials_saved_by_first_session() {
        let temp = util::TempDir::new().unwrap();
        let base = temp.path().join("install");
        super::super::install::install(&base, None).unwrap();
        let mut opts = Opts::default();
        opts.flags.insert("chatgpt".into());
        opts.values.insert("engine".into(), vec!["host".into()]);
        opts.values.insert("model".into(), vec!["fixture".into()]);
        let saved = base.join("auth/chatgpt.json");
        assert!(!saved.exists());
        let result = setup_with_catalog(&base, &opts, |base| {
            let session = crate::oauth_store::Session::open(base)?;
            session.save(&obj(vec![("refresh_token", s("synthetic-test-only"))]))?;
            Ok(vec!["fixture".into()])
        })
        .unwrap();
        assert_eq!(
            result.get("credentials_saved").unwrap().as_bool(),
            Some(saved.is_file())
        );
        assert!(saved.is_file());
    }

    #[test]
    fn chatgpt_setup_preserves_existing_model_on_reinstall() {
        let temp = util::TempDir::new().unwrap();
        let base = temp.path().join("install");
        super::super::install::install(&base, None).unwrap();
        let mut opts = Opts::default();
        opts.flags.insert("chatgpt".into());
        opts.values.insert("engine".into(), vec!["host".into()]);
        opts.values
            .insert("model".into(), vec!["gpt-6.2-sol".into()]);
        setup_with_catalog(&base, &opts, |_| Ok(vec!["gpt-6.2-sol".into()])).unwrap();
        let old = std::fs::read(base.join("config.json")).unwrap();
        opts.values.remove("model");
        let err = setup_with_catalog(&base, &opts, |_| panic!("already configured")).unwrap_err();
        assert!(err.contains("Already configured"));
        assert_eq!(std::fs::read(base.join("config.json")).unwrap(), old);
        assert_eq!(load(&base).unwrap().model, "gpt-6.2-sol");
    }

    #[test]
    fn chatgpt_uses_fixed_route_without_gateway_key() {
        let mut opts = Opts::default();
        opts.flags.insert("chatgpt".into());
        assert!(create_config(&opts).unwrap().chatgpt);
    }

    #[test]
    fn generated_worker_preserves_prior_tool_results_until_compaction() {
        let mut opts = Opts::default();
        opts.values.insert("model".into(), vec!["m".into()]);
        opts.values
            .insert("base-url".into(), vec!["http://127.0.0.1:1/v1".into()]);
        let config = create_config(&opts).unwrap();
        for prefix_requested in [false, true] {
            let worker = config.worker_json(prefix_requested);
            let economy = worker.get("economy").unwrap();
            assert!(economy.get("history_keep_turns").is_none());
        }
    }

    #[test]
    fn generated_prefill_is_enabled_only_for_the_standalone_client() {
        let mut opts = Opts::default();
        opts.values.insert("model".into(), vec!["m".into()]);
        opts.values
            .insert("base-url".into(), vec!["http://127.0.0.1:1/v1".into()]);
        let config = create_config(&opts).unwrap();
        let value = config.to_json_value();
        assert_eq!(
            value
                .get("economy")
                .and_then(|v| v.get("prefill_sources"))
                .and_then(JsonValue::as_bool),
            Some(cfg!(feature = "standalone-client"))
        );
        let worker = sky::json::parse(&config.text()).unwrap();
        assert_eq!(
            worker
                .get("economy")
                .and_then(|v| v.get("prefill_sources"))
                .and_then(JsonValue::as_bool),
            Some(
                cfg!(feature = "standalone-client")
                    && std::env::var_os("SKY_PREFIX_READ").is_none()
            )
        );
        sky::model_client::Config::parse(&config.text()).unwrap();
    }

    #[test]
    fn accepts_remote_https_without_contacting_provider() {
        let mut opts = Opts::default();
        opts.values.insert("model".into(), vec!["m".into()]);
        opts.values
            .insert("base-url".into(), vec!["https://example.test/v1".into()]);
        assert_eq!(
            create_config(&opts).unwrap().base_url,
            "https://example.test/v1"
        );
    }

    #[cfg(unix)]
    #[test]
    fn legacy_agy_uses_the_pinned_variant_over_the_http_default() {
        let config = parse_text(
            r#"{
          "provider":"antigravity", "model":"gemini-4-neon-medium",
          "base_url":"http://127.0.0.1:1/v1", "upstream_url":"http://127.0.0.1:1/v1",
          "api_key_env":"SKY_API_KEY", "max_output_tokens":12000, "reasoning_effort":"high"
        }"#,
        )
        .unwrap();
        assert_eq!(config.reasoning_effort, "medium");
        let carbon = config.with_model("gemini-4-carbon-low").unwrap();
        assert_eq!(carbon.reasoning_effort, "low");
        assert_eq!(config.model, "gemini-4-neon-medium");
    }

    #[test]
    fn model_turn_budget_requires_chatgpt() {
        let mut opts = Opts::default();
        opts.values.insert("model".into(), vec!["m".into()]);
        opts.values
            .insert("model-turn-seconds".into(), vec!["300".into()]);
        assert_eq!(
            create_config(&opts).unwrap_err(),
            "--model-turn-seconds requires --chatgpt"
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_setup_does_not_default_to_host() {
        let mut opts = Opts::default();
        opts.values.insert("model".into(), vec!["m".into()]);
        let error = setup(Path::new("/definitely/not/a/sky/install"), &opts).unwrap_err();
        assert!(error.contains("explicit opt-in"), "got: {error}");
    }

    #[test]
    fn native_flag_conflicts_with_host_engine() {
        let mut opts = Opts::default();
        opts.flags.insert("native-sandbox".into());
        opts.values.insert("engine".into(), vec!["host".into()]);
        opts.values.insert("model".into(), vec!["m".into()]);
        let error = setup(Path::new("/definitely/not/a/sky/install"), &opts).unwrap_err();
        assert_eq!(error, "Choose one execution engine");
    }

    #[test]
    fn image_architecture_matches_native_cpu() {
        let expected = if std::env::consts::ARCH == "aarch64" {
            "arm64"
        } else {
            "amd64"
        };
        assert_eq!(expected_image_architecture(), expected);
    }

    #[test]
    fn setup_project_rejects_base_flags_and_missing_image() {
        let mut opts = Opts::default();
        opts.values.insert("project".into(), vec!["/tmp".into()]);
        opts.values.insert("model".into(), vec!["m".into()]);
        opts.values.insert("image".into(), vec!["img".into()]);
        let err = setup(Path::new("/definitely/not/a/sky/install"), &opts).unwrap_err();
        assert!(err.contains("Project image binding only accepts"));

        let mut opts = Opts::default();
        opts.values.insert("project".into(), vec!["/tmp".into()]);
        let err = setup(Path::new("/definitely/not/a/sky/install"), &opts).unwrap_err();
        assert!(err.contains("requires --image"));
    }
}

#[cfg(test)]
mod audit_provider_tests {
    use super::*;
    #[test]
    fn loopback_responses_setup_is_shared_by_all_client_registrations() {
        use super::super::registration::{NativeClient, entry};
        let temp = util::TempDir::new().unwrap();
        let base = temp.path().join("install");
        super::super::install::install(&base, None).unwrap();
        let mut opts = Opts::default();
        let url = "http://127.0.0.1:9000/nested/v1/";
        for (k, v) in [
            ("engine", "host"),
            ("model", "fixture"),
            ("provider", "loopback-responses"),
            ("base-url", url),
            ("key-env", "SKY_TEST_KEY"),
            ("reasoning-effort", "medium"),
        ] {
            opts.values.insert(k.into(), vec![v.into()]);
        }
        setup(&base, &opts).unwrap();
        let cfg = load(&base).unwrap();
        assert_eq!(cfg.provider_name, "loopback-responses");
        assert_eq!(cfg.reasoning_effort, "medium");
        assert_eq!(cfg.base_url, url);
        assert_eq!(
            provider::endpoint(url, &cfg.provider_name).unwrap().path,
            "/nested/v1/responses"
        );
        assert_eq!(
            provider::endpoint(url, "custom").unwrap().path,
            "/nested/v1/chat/completions"
        );
        let registration = entry(&base).unwrap();
        assert_eq!(registration.env_vars, ["SKY_TEST_KEY"]);
        for name in ["pi", "omp", "dsh", "hermes", "opencode", "command-code"] {
            let client = NativeClient::parse(name).unwrap();
            let wire = client.config(entry(&base).unwrap(), true).to_string();
            assert!(wire.contains("SKY_TEST_KEY") && wire.contains("--session-projects"));
            assert!(wire.contains("--compact-replies") && !wire.contains(url));
        }
        let stored = std::fs::read_to_string(base.join("config.json")).unwrap();
        for remote in ["https://example.test/v1", "http://example.test/v1"] {
            opts.values.insert("base-url".into(), vec![remote.into()]);
            assert!(create_config(&opts).is_err());
            assert!(parse_text(&stored.replace(url, remote)).is_err());
        }
    }

    #[test]
    fn explicit_custom_provider_keeps_its_identity_and_endpoint() {
        for base_url in [
            "http://localhost:9000/v1/",
            "http://127.0.0.1:8080/nested/v2",
            "http://[::1]:9090/v1",
        ] {
            let raw = obj(vec![
                ("provider", s("custom")),
                ("base_url", s("http://127.0.0.1:1/v1")),
                ("upstream_url", s(base_url)),
                ("model", s("fixture")),
                ("api_key_env", s("SKY_API_KEY")),
                ("max_output_tokens", n(32)),
            ]);
            let config = parse_text(&raw.to_string()).unwrap();
            assert_eq!(config.provider_name, "custom");
            assert_eq!(config.base_url, base_url);
        }
        for url in ["https://example.test/v1?x=y", "http://example.test/v1"] {
            assert!(provider::endpoint(url, "custom").is_err());
        }
    }
}
