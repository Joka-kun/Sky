// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Draft native launcher for Sky.
//!
//! `sky-rs` is the reviewable Rust replacement for `beta/sky.py`. It reuses the
//! existing `sky` library for contract sealing, the model loop, host checks,
//! and filesystem primitives. See `docs/sky-rs-port.md`.

#![forbid(unsafe_code)]

mod accounts;
mod agent;
mod antigravity;
mod benchmark;
mod bootstrap;
mod config;
mod contract;
mod engine;
mod google;
mod guided;
mod image;
mod info_hook;
mod info_skill;
mod install;
mod live_log;
mod net;
mod oauth;
mod oauth_store;
mod project_config;
mod provider;
mod receipt;
mod registration;
mod relay;
mod remote;
mod responses;
mod runner;
mod selection;
mod session_mcp;
mod telemetry;
mod telemetry_report;
mod toml_mini;
mod util;
mod verify_image;
mod work;
mod worker;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default, Debug)]
pub struct Opts {
    pub values: BTreeMap<String, Vec<String>>,
    pub flags: BTreeSet<String>,
}

impl Opts {
    pub fn one(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|values| values.last())
            .map(String::as_str)
    }

    pub fn all(&self, name: &str) -> Vec<String> {
        self.values.get(name).cloned().unwrap_or_default()
    }

    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }
}

struct CommandSpec {
    booleans: &'static [&'static str],
    values: &'static [&'static str],
    positional_run: bool,
}

fn command_spec(command: &str) -> Option<CommandSpec> {
    let spec = match command {
        "login" | "logout" => CommandSpec {
            booleans: &["headless", "token-stdin"],
            values: &["base", "provider", "account", "base-url", "subscription"],
            positional_run: false,
        },
        "target-add" => CommandSpec {
            booleans: &["controller"],
            values: &["base", "target", "host", "remote-base", "policy-sha256"],
            positional_run: false,
        },
        "target-list" | "target-remove" | "remote-check" | "remote-config" | "remote-run"
        | "__remote-worker" => CommandSpec {
            booleans: if command == "remote-config" {
                &["codex"]
            } else {
                &[]
            },
            values: match command {
                "remote-run" => &["base", "target", "request-id", "task"],
                "__remote-worker" => &["base", "policy-sha256"],
                "target-list" => &["base"],
                _ => &["base", "target"],
            },
            positional_run: false,
        },
        "setup" => CommandSpec {
            booleans: &["chatgpt", "headless", "native-sandbox", "pull-image"],
            values: &[
                "base",
                "base-url",
                "model",
                "provider",
                "agy-bin",
                "account",
                "google-project",
                "google-location",
                "key-env",
                "image",
                "project",
                "engine",
                "engine-endpoint",
                "reasoning-effort",
                "effort",
                "model-turn-seconds",
                "max-output-tokens",
                "python",
            ],
            positional_run: false,
        },
        "doctor" => CommandSpec {
            booleans: &["check-model"],
            values: &["base", "project"],
            positional_run: false,
        },
        "config" => CommandSpec {
            booleans: &[],
            values: &["base", "max-output-tokens"],
            positional_run: false,
        },
        "run" => CommandSpec {
            booleans: &["apply", "stdio", "task-stdin", "scoped", "exclude-media"],
            values: &[
                "base",
                "project",
                "write",
                "create",
                "check",
                "check-timeout",
                "max-context-bytes",
                "max-changed-files",
                "task",
                "task-file",
                "cancel-file",
                "engine",
                "model",
                "reasoning-effort",
                "effort",
                "read",
                "include-build-file",
                "scoped-input-manifest",
                "pinned-check-inputs",
                "check-input",
                "mcp-input-policy",
                "mcp-input-policy-sha256",
                "parent-feedback-control",
            ],
            positional_run: false,
        },
        "work" => CommandSpec {
            booleans: &["prepare", "reuse"],
            values: &["base", "workspace", "engine", "model"],
            positional_run: false,
        },
        "watch" => CommandSpec {
            booleans: &["follow"],
            values: &["base", "run"],
            positional_run: true,
        },
        "uninstall" => CommandSpec {
            booleans: &["yes", "purge"],
            values: &["base"],
            positional_run: false,
        },
        "chatgpt-models" | "chatgpt-logout" => CommandSpec {
            booleans: &[],
            values: &["base"],
            positional_run: false,
        },
        "chatgpt-login" => CommandSpec {
            booleans: &["new-account", "headless"],
            values: &["base"],
            positional_run: false,
        },
        "sky-info-hook" => CommandSpec {
            booleans: &[],
            values: &[],
            positional_run: false,
        },
        "agent-config" => CommandSpec {
            booleans: &["codex", "compact-replies", "unregister"],
            values: &["base", "client"],
            positional_run: false,
        },
        "agent-init" => CommandSpec {
            booleans: &[
                "compact-replies",
                "scoped",
                "exclude-media",
                "parent-feedback",
                "codex",
                "codex-handoff-only",
                "project-local",
            ],
            values: &[
                "base",
                "client",
                "project",
                "write",
                "create",
                "read",
                "include-build-file",
                "check",
                "return-file",
                "check-input",
                "check-timeout",
                "max-context-bytes",
                "max-jobs",
                "max-parallel",
                "engine",
                "model",
            ],
            positional_run: false,
        },
        "agent-doctor" => CommandSpec {
            booleans: &[],
            values: &["base", "project", "policy", "policy-sha256"],
            positional_run: false,
        },
        "agent-remove" => CommandSpec {
            booleans: &["yes"],
            values: &["base", "project", "policy", "policy-sha256"],
            positional_run: false,
        },
        "serve" => CommandSpec {
            booleans: &["standalone", "session-projects", "compact-replies"],
            values: &[
                "base",
                "target",
                "policy",
                "policy-sha256",
                "prepared-request",
                "prepared-sha256",
                "allow-model",
                "max-context-bytes",
            ],
            positional_run: false,
        },
        "onboard" => CommandSpec {
            booleans: &[],
            values: &["base", "engine"],
            positional_run: false,
        },
        "connect" => CommandSpec {
            booleans: &[
                "scoped",
                "exclude-media",
                "parent-feedback",
                "codex",
                "codex-handoff-only",
            ],
            values: &[
                "base",
                "project",
                "write",
                "create",
                "read",
                "include-build-file",
                "check",
                "check-input",
                "check-timeout",
                "max-context-bytes",
                "max-jobs",
                "max-parallel",
                "engine",
                "model",
                "policy",
                "policy-sha256",
            ],
            positional_run: false,
        },
        "demo" => CommandSpec {
            booleans: &["allow-model-calls"],
            values: &["base", "engine"],
            positional_run: false,
        },
        "benchmark" => CommandSpec {
            booleans: &["allow-model-calls"],
            values: &[
                "base",
                "against",
                "codex-home",
                "codex-bin",
                "model",
                "reasoning-effort",
                "engine",
            ],
            positional_run: false,
        },
        "install" => CommandSpec {
            booleans: &["configure", "no-telemetry"],
            values: &["prefix", "sha256", "telemetry"],
            positional_run: false,
        },
        "telemetry" => CommandSpec {
            booleans: &["logs"],
            values: &["base", "days"],
            positional_run: false,
        },
        "__usage-upload" => CommandSpec {
            booleans: &[],
            values: &["base"],
            positional_run: false,
        },
        "verify" => CommandSpec {
            booleans: &[],
            values: &["base"],
            positional_run: false,
        },
        "prepare-image" => CommandSpec {
            booleans: &["allow-unlocked", "legacy-peer-deps", "with-3d-tools"],
            values: &["base", "project", "output", "tag"],
            positional_run: false,
        },
        "prepare-engine" => CommandSpec {
            booleans: &["install-engine"],
            values: &[],
            positional_run: false,
        },
        "verify-image" => CommandSpec {
            booleans: &[],
            values: &["base", "image", "check"],
            positional_run: false,
        },
        "__model-worker" => CommandSpec {
            booleans: &[],
            values: &["run", "import-sha256"],
            positional_run: false,
        },
        _ => return None,
    };
    Some(spec)
}

fn parse(raw: &[String]) -> Result<(String, Opts), String> {
    if raw.first().is_some_and(|arg| arg == "--version") {
        return Ok(("--version".into(), Opts::default()));
    }
    if raw
        .first()
        .is_some_and(|arg| arg == "-h" || arg == "--help")
    {
        return Ok(("__help".into(), Opts::default()));
    }
    let command = raw
        .first()
        .ok_or("missing command; try sky-rs --help")?
        .clone();
    if command.starts_with('-') {
        return Err(format!("unknown global option '{command}'"));
    }
    let spec = command_spec(&command)
        .ok_or_else(|| format!("unknown command '{command}'; try sky-rs --help"))?;
    let configure = (command == "install" && raw.iter().any(|v| v == "--configure"))
        .then(|| command_spec("setup").unwrap());
    let mut opts = Opts::default();
    let mut index = 1;
    while index < raw.len() {
        let arg = &raw[index];
        if arg == "-h" || arg == "--help" {
            opts.flags.insert("help".into());
            return Ok((command, opts));
        }
        if arg == "--version" {
            return Err(format!(
                "unknown option '--version' for command '{command}'"
            ));
        }
        let Some(name) = arg.strip_prefix("--") else {
            if command == "telemetry" && !arg.starts_with('-') && opts.one("action").is_none() {
                opts.values.insert("action".into(), vec![arg.clone()]);
                index += 1;
                continue;
            }
            if spec.positional_run && !arg.starts_with('-') && opts.one("run").is_none() {
                opts.values.insert("run".into(), vec![arg.clone()]);
                index += 1;
                continue;
            }
            if arg.starts_with('-') {
                return Err(format!("unknown option '{arg}' for command '{command}'"));
            }
            return Err(format!("unexpected positional argument '{arg}'"));
        };
        let (name, inline) = match name.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (name, None),
        };
        if spec.booleans.contains(&name)
            || configure
                .as_ref()
                .is_some_and(|s| s.booleans.contains(&name))
        {
            if inline.is_some() {
                return Err(format!("--{name} does not take a value"));
            }
            opts.flags.insert(name.to_string());
        } else if spec.values.contains(&name)
            || (name != "base"
                && name != "account"
                && configure.as_ref().is_some_and(|s| s.values.contains(&name)))
        {
            let value = match inline {
                Some(value) => value,
                None => {
                    index += 1;
                    let value = raw
                        .get(index)
                        .cloned()
                        .ok_or_else(|| format!("--{name} requires a value"))?;
                    if value.starts_with("--") || value == "-h" {
                        return Err(format!("--{name} requires a value"));
                    }
                    value
                }
            };
            opts.values.entry(name.to_string()).or_default().push(value);
        } else {
            return Err(format!("unknown option '--{name}' for command '{command}'"));
        }
        index += 1;
    }
    if matches!(command.as_str(), "agent-doctor" | "agent-remove")
        && opts.one("project").is_some()
        && (opts.one("policy").is_some() || opts.one("policy-sha256").is_some())
    {
        return Err("Choose --project or the policy arguments, not both".into());
    }
    if matches!(command.as_str(), "setup" | "install") && opts.one("provider") == Some("chatgpt") {
        opts.values.remove("provider");
        opts.flags.insert("chatgpt".into());
    }
    if let Some(levels) = opts.values.remove("effort") {
        if command != "run" && opts.one("provider") != Some("antigravity") {
            return Err("--effort requires --provider antigravity".into());
        }
        if levels.len() != 1 || opts.one("reasoning-effort").is_some() {
            return Err("Supply only one effort level".into());
        }
        opts.values.insert("reasoning-effort".into(), levels);
    }
    if command == "run" {
        runner::expand_mcp_inputs(&mut opts)?;
    }
    Ok((command, opts))
}

const RUN_ERROR_NEXT_STEP: &str =
    "Run doctor; include run RESULT.json/stderr.log in a private bug report. Never attach keys.";

const GLOBAL_HELP: &str = r#"usage: sky-rs [-h] [--version] COMMAND ...

Sky v5 Beta — bounded repository work.

commands:
  setup             configure a fresh installation
  doctor            verify installation, isolation, disk and model route
  run               run one bounded repository task
  work              run TASK.md in a dedicated workspace
  watch             print structured run events as NDJSON
  agent-config      print or install client MCP registration
  sky-info-hook     read a Codex UserPromptSubmit event from stdin
  agent-init        create a fixed-project delegation policy
  agent-doctor      verify a policy or project integration
  agent-remove      revoke a policy or remove project integration
  serve             run the MCP stdio server
  onboard           interactively create and verify a project policy
  connect           verify an MCP policy connection
  demo              run one explicit model-backed demo
  benchmark         compare Codex and Codex+Sky (uses model quota)
  login / logout    manage ChatGPT, Google, OmniRoute or OMP accounts
  target-add        register a named, policy-pinned SSH runner
  target-list       list SSH targets
  target-remove     remove one SSH target
  remote-check      verify SSH runner and pinned scope
  remote-run        delegate a task to one named target
  remote-config     print MCP registration for selected targets
  chatgpt-login     sign in this installation to ChatGPT
  chatgpt-models    list available ChatGPT models
  chatgpt-logout    clear the installation ChatGPT session
  install           install this binary into a new prefix
  telemetry         view usage settings or disable with telemetry off
  verify            verify an owned installation
  config            adjust a limit on an existing installation
  prepare-image     build a pinned offline check image
  prepare-engine    install or start a local container engine
  verify-image      prove a check image provides the declared check tools
  uninstall         remove an owned installation

Use `sky-rs COMMAND --help` for command-specific usage.
"#;

fn help_text(command: &str) -> &'static str {
    match command {
        "setup" => {
            r#"usage: sky-rs setup [-h] [--base DIR] [--engine ENGINE] [model options]

Configure a fresh installation. On Linux and Windows choose --engine docker or
--engine podman for external Windows checks (host supports only sky-file-check). Use --image REPOSITORY@sha256:DIGEST; --engine host is an
explicit unsandboxed opt-in for trusted checks only. On macOS the native sandbox
is the default, or use --native-sandbox.

model options:
  --chatgpt                    use the installation ChatGPT session
  --headless                   print OAuth URL and SSH forwarding instructions
  --provider NAME              google, omniroute, omp, controller, custom or opencode-go
  --google-project ID          Vertex AI project (optional --google-location REGION)
  --account NAME               saved gateway profile (repeat for round-robin)
  --provider antigravity       external agy worker (scoped candidates only)
  --agy-bin PATH               absolute path to the installed agy CLI
  --provider controller        runner receives inference over SSH from the controller
  --provider loopback-responses  use a local streaming Responses gateway per worker
  --base-url URL               provider or local gateway URL
  --model MODEL                model name
  --key-env NAME               environment variable containing the API key
  --reasoning-effort LEVEL     fixed reasoning effort (HTTP default: high)
  --effort LEVEL               agy alias for --reasoning-effort. Use low,
                               medium, high, xhigh or max where supported
  --model-turn-seconds 30..900 ChatGPT turn budget; requires --chatgpt
  --max-output-tokens N        output budget per model response (default 24000,
                               max 64000); reasoning is charged against it

engine options:
  --project DIR                bind an approved container image to one project
                               on an already configured OCI installation
  --pull-image                 pull the immutable image
  --engine-endpoint ENDPOINT   local socket/pipe, or wsl://DISTRO for Docker in WSL2 on Windows
  --python PATH                Python used by host/native checks
"#
        }
        "config" => {
            r#"usage: sky-rs config [-h] [--base DIR] --max-output-tokens N

Change the per-response output budget on an existing installation, in place.

setup runs once and refuses to run again, because an installation's model,
engine and image are meant to be fixed. A tuning limit is different: an
operator should be able to adjust it without rebuilding everything. This
command exposes only that one field and leaves every other setting untouched.

Accepted range is 1..64000. The value bounds a single model response, and a
reasoning model charges its thinking against the same budget, so a low ceiling
can cut a reply short and surface as OUTPUT_LIMIT.
"#
        }
        "doctor" => {
            r#"usage: sky-rs doctor [-h] [--base DIR] [--project DIR] [--check-model]

Verify installation integrity, configured isolation, disk space and credential
presence. Pass --project DIR to verify the OCI image resolved for that project.
--check-model sends one bounded completion and may use quota.
"#
        }
        "run" => {
            r#"usage: sky-rs run [-h] --project DIR --check COMMAND
                  (--task TEXT | --task-stdin | --task-file PATH) [options]

Run one bounded repository task and return a verified candidate. Repeat --check,
--write, --create, --read and --include-build-file as needed.

required:
  --project DIR                project directory
  --check COMMAND              acceptance check command (repeatable)
  --task TEXT                  inline task
  --task-stdin                 read a short UTF-8 task from stdin
  --task-file PATH             selected read-only task file

options:
  --write PATH                 existing writable file (repeatable)
  --create PATH                permitted new file (repeatable)
  --check-timeout 1..120       per-check timeout in seconds (default: 120)
  --max-context-bytes 1..512000  worker context budget in bytes (default: 192000)
  --apply                      apply the verified candidate to the project
  --engine ENGINE              installed engine or explicit host
  --model MODEL                pin an operator-selected model for this policy (default: config.json)
  --scoped                     snapshot only declared inputs
  --exclude-media              omit common media files
  --read PATH                  additional exact scoped input (repeatable)
  --reasoning-effort LEVEL     agy only, replace the model effort for one run
  --effort LEVEL               agy alias for --reasoning-effort
  --check-input PATH           private check input for agy (repeatable)
  --stdio                      use the framed stdio model relay
"#
        }
        "work" => {
            r#"usage: sky-rs work [-h] [--base DIR] [--workspace DIR] [--prepare | --reuse] [--engine ENGINE] [--model MODEL]

Run TASK.md with files from Inputs and save a Markdown report. --prepare creates
the workspace root and Inputs directory without running a task.
--reuse returns a previously verified report only if TASK.md, supported Inputs,
settings and report still match. Use it when all freshness dependencies (such
as dates or external data) are captured in those files. It prints the verified
Markdown, path and SHA-256, with zero model calls. Exit 1 means no unique match.
Run work without --reuse for a new report.
"#
        }
        "watch" => {
            r#"usage: sky-rs watch [-h] [--base DIR] [RUN_ID] [--follow]

Print structured events from events.jsonl as newline-delimited JSON. Without
RUN_ID the latest run with recorded events is selected. --follow waits until a
run_done event or RESULT.json.
"#
        }
        "uninstall" => {
            r#"usage: sky-rs uninstall [-h] [--base DIR] --yes [--purge]

Remove an owned installation. Nonempty run evidence also requires --purge.
"#
        }
        "login" | "logout" => {
            "sky-rs login|logout [--base DIR] --provider chatgpt|google [--headless]\nsky-rs login --provider omniroute|omp --account NAME [--base-url URL] --token-stdin\nsky-rs login --provider omp --subscription PROVIDER (uses omp auth-broker login)\nsky-rs logout --provider omniroute|omp --account NAME\n"
        }
        "target-add" | "target-remove" | "target-list" | "remote-config" | "remote-check"
        | "remote-run" => remote::HELP,
        "chatgpt-login" => {
            r#"usage: sky-rs chatgpt-login [-h] [--base DIR] [--new-account] [--headless]

Open official browser sign-in for this installation.
"#
        }
        "chatgpt-models" => {
            r#"usage: sky-rs chatgpt-models [-h] [--base DIR]

List models available to this installation's ChatGPT session.
"#
        }
        "chatgpt-logout" => {
            r#"usage: sky-rs chatgpt-logout [-h] [--base DIR]

Clear this installation's ChatGPT session and attempt remote revocation.
"#
        }
        "sky-info-hook" => {
            r#"usage: sky-rs sky-info-hook

Read one Codex UserPromptSubmit event. Give the parent a short routing hint
even for abstract prompts. Sky mentions also get sky-info. No network or delegation.
SKY_DELEGATION selects auto (default), ask or manual.
"#
        }
        "agent-config" => {
            r#"usage: sky-rs agent-config [-h] [--base DIR] [--codex [--unregister] | --client NAME [--compact-replies]]

To switch between installations, use --codex --unregister --base OLD_PREFIX
with the new binary first. Only the current profile is affected. Unchanged
managed entries are removed. The installation and run history stay in place.

Print MCP settings for this installation. --client prints a native configuration fragment
for pi, omp, hermes, dsh, opencode or command-code. --codex registers Sky MCP,
sky, sky-review, sky-doctor, sky-cost, sky-info and the UserPromptSubmit hook.
Sky Auto is the default. Set SKY_DELEGATION=ask or manual before starting Codex.
Check info_skill.status and info_hook.status. Review the hook in /hooks after
restart. Sky preserves custom skills and leaves hook trust to you.
For enabled Code Mode, registrations default unset exec waits to 300s profile-wide.
Explicit waits take precedence. Restart the client to load changes.
"#
        }
        "agent-init" => {
            r#"usage: sky-rs agent-init [-h] --project DIR --check COMMAND [scope options]

Create a fixed-project delegation policy. Repeat --check, --write, --create,
--read, --check-input and --include-build-file as needed.

scope options:
  --client NAME                print native fixed-policy MCP configuration for the client
  --compact-replies            move diagnostic fields into MCP metadata for this client
  --write PATH                 existing writable file
  --create PATH                permitted new file
  --scoped                     snapshot only declared inputs
  --exclude-media              omit common media files
  --check-input PATH           pin a read-only acceptance input
  --check-timeout 1..120       per-check timeout (default: 120)
  --max-jobs 1..64             job budget (default: 8)
  --max-parallel 1..8          parallel worker limit (default: 2)
  --max-context-bytes 1..512000  worker context budget in bytes (default: 192000)
  --engine ENGINE              installed engine or explicit host
  --model MODEL                pin an operator-selected model for this policy (default: config.json)

integration options:
  --codex                      install project Codex MCP settings
  --project-local              install project instructions without Codex settings
  --codex-handoff-only         restrict Codex to read-only plan handoff
  --parent-feedback            enable the study parent-feedback flow
"#
        }
        "agent-doctor" => {
            r#"usage: sky-rs agent-doctor [-h] [--base DIR] (--project DIR | --policy PATH --policy-sha256 HASH)

Verify a fixed policy or a project integration without making model calls.
"#
        }
        "agent-remove" => {
            r#"usage: sky-rs agent-remove [-h] [--base DIR] (--project DIR | --yes [--policy PATH] --policy-sha256 HASH)

Remove a project integration or revoke a content-addressed policy.
"#
        }
        "serve" => {
            r#"usage: sky-rs serve [-h] (--policy PATH --policy-sha256 HASH | --session-projects) [--standalone] [--compact-replies]

Or: sky-rs serve --target NAME [--target NAME ...]
Run the headless MCP stdio server. stdout contains only protocol messages.
Fixed policy only:
  --prepared-request FILE --prepared-sha256 HASH
      Bind one operator-supplied JSON request (policy_sha256, request_id, task).
      sky_run takes no arguments and returns a compact receipt. No auto-apply.
Session options:
  --allow-model NAME           permit this worker model override (repeatable)
  --max-context-bytes N        session context ceiling in bytes (default: 192000, max: 512000)
"#
        }
        "onboard" => {
            r#"usage: sky-rs onboard [-h] [--base DIR] [--engine ENGINE]

Interactively create a fixed-project policy and verify its MCP connection. No
model completion is requested.
"#
        }
        "connect" => {
            r#"usage: sky-rs connect [-h] [--base DIR] [--policy PATH --policy-sha256 HASH | scope options]

Verify a fixed-policy MCP connection. Without --policy, scope options are used
to create the policy first, as in agent-init.
"#
        }
        "demo" => {
            r#"usage: sky-rs demo [-h] [--base DIR] [--engine ENGINE] --allow-model-calls

Run one disposable model-backed task end to end. This may consume model quota.
"#
        }
        "benchmark" => {
            r#"usage: sky-rs benchmark [-h] --against codex --codex-home DIR --model MODEL
                       --allow-model-calls [--codex-bin PATH] [--reasoning-effort LEVEL]

Run two real model-backed comparison arms and write BENCHMARK.json. This may
consume substantial quota. Use the archive helper sky_costs.py with --rates
to estimate both arms offline, including reported cache hits and worker usage.
"#
        }
        "telemetry" => {
            r#"usage: sky-rs telemetry [status|off|on|preview|local|diagnose] [--base DIR]

status   show the effective choice and latest delivery attempt, without connecting
off      stop uploads, discard the installation key, remember off for future installs
on       enable for future tasks, using a fresh key after an opt-out
preview  show the report eligible to be sent, without uploading it
local    inspect local run receipts, including periods with telemetry off
         [--days 1..30] [--logs] (never uploads)
diagnose local failures by code, observed model attempts, delivery and usage
         coverage [--days 1..30]. Includes offline periods. Never uploads.

Reports go to nexcoreai.ru (Russia) after tasks. They include a random key,
version, OS, outcomes, hour, durations, error codes, usage and cache counters.
No code, prompts, model names or paths. DO_NOT_TRACK=1 or SKY_TELEMETRY=off
suppresses collection for the current process. Off does not delete prior uploads.
"#
        }
        "install" => {
            r#"usage: sky-rs install [-h] --prefix DIR [--sha256 HEX] [--configure SETUP_OPTIONS]
                     [--no-telemetry | --telemetry on|off]

Sky offers an opt-out at install. Telemetry defaults to on for new users.
Noninteractive installs use the saved default. Pass --no-telemetry to disable.
After tasks, Sky sends usage and error counters to nexcoreai.ru (Russia).
Run sky-rs telemetry --help for details. Disable later with sky-rs telemetry off.

Install the current executable and five skills (including skills/sky-info/SKILL.md) into a new private
absolute prefix. --sha256 checks the running binary before installation.
Run agent-config --codex after setup to register them in a Codex profile.
With --configure choose setup options here, including --provider, --headless
and --engine. For saved accounts run login then setup separately. See setup --help.
"#
        }
        "verify" => {
            r#"usage: sky-rs verify [-h] [--base DIR]

Verify the installation receipt, executable and bundled skill digests.
"#
        }
        "prepare-image" => {
            r#"usage: sky-rs prepare-image [-h] [--base DIR] --project DIR --output FILE --tag TAG
                          [--allow-unlocked] [--legacy-peer-deps] [--with-3d-tools]

Build a pinned offline check image. Supports Node, Rust, Go, and Python
(requirements.lock / requirements.txt) manifests, plus opt-in headless 3D
software OpenGL/EGL check libraries (--with-3d-tools). This is an
operator-only networked/build action, never a worker action.
"#
        }
        "prepare-engine" => {
            r#"usage: sky-rs prepare-engine [-h] --install-engine

Install or start the local container engine. This may request OS permissions
and network access; it is an explicit operator-only action.
On Windows, exit 3010 (restart_required) means restart Windows and rerun
prepare-engine. Only start polling Docker after exit 0 (wait_for_engine).
"#
        }
        "verify-image" => {
            r#"usage: sky-rs verify-image [-h] [--base DIR] --image TAG|sha256:ID
                          (--check COMMAND)...

Resolve every declared acceptance command's executable inside a restricted
container, before any worker model is called. Exits 1 with
CHECK_EXECUTABLE_MISSING when the image does not provide one of them.

This does not run the acceptance commands themselves; it proves their tools
exist, which is what a run would otherwise discover only after spending model
budget. Repeat --check once per command.
"#
        }
        "__model-worker" => {
            "usage: sky-rs __model-worker --run DIR\n\nInternal worker entry point; do not run directly.\n"
        }
        _ => GLOBAL_HELP,
    }
}

fn base_path_candidate(opts: &Opts) -> Result<PathBuf, String> {
    opts.one("base")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("SKY_BASE").map(PathBuf::from))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent()?.parent().map(Path::to_path_buf))
        })
        .ok_or_else(|| "cannot resolve installation base; pass --base".to_string())
}

fn absolute_logical_path(candidate: PathBuf) -> Result<PathBuf, String> {
    if candidate.is_absolute() {
        Ok(candidate)
    } else {
        let cwd = std::env::current_dir().map_err(|e| format!("cannot resolve cwd: {e}"))?;
        Ok(cwd.join(candidate))
    }
}

fn base_path(opts: &Opts) -> Result<PathBuf, String> {
    let candidate = base_path_candidate(opts)?;
    if candidate.exists() {
        std::fs::canonicalize(&candidate).map_err(|e| format!("--base does not resolve: {e}"))
    } else {
        absolute_logical_path(candidate)
    }
}

fn owned_installation_base_path(opts: &Opts) -> Result<PathBuf, String> {
    // verify/uninstall own the final symlink decision. Canonicalizing here would
    // erase a symlinked --base before install.rs can fail closed on it.
    absolute_logical_path(base_path_candidate(opts)?)
}

fn dispatch_base_path(command: &str, opts: &Opts) -> Result<PathBuf, String> {
    if matches!(
        command,
        "setup" | "verify" | "uninstall" | "telemetry" | "__usage-upload"
    ) {
        owned_installation_base_path(opts)
    } else {
        base_path(opts)
    }
}

fn unique_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        nanos,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Persists the MCP job receipt for a `sky-rs run` worker process.
///
/// Interactive runs have no status file and never write a receipt; an
/// MCP-spawned worker records its own terminal state so the server may exit
/// while the worker is still finishing.
fn write_run_receipt(base: &Path, outcome: &Result<(sky::json::JsonValue, i32), String>) {
    let Some(folder) = sky::mcp_server::worker_job_folder() else {
        return;
    };
    let (result, code) = match outcome {
        Ok((result, code)) => (result.clone(), *code),
        Err(error) => (
            util::obj(vec![
                ("ok", sky::json::JsonValue::Bool(false)),
                ("error", util::s(error)),
                ("next_step", util::s(RUN_ERROR_NEXT_STEP)),
            ]),
            2,
        ),
    };
    if let Some(install) = base.to_str() {
        sky::mcp_server::write_worker_final(&folder, Some(install), &result, code);
    }
}

fn print_json(value: &sky::json::JsonValue) {
    println!("{}", sky::json::stringify(value));
}

fn print_error_json(value: &sky::json::JsonValue) {
    eprintln!("{}", sky::json::stringify(value));
}

fn valid_run_id(id: &str) -> bool {
    id.len() == 36
        && id.starts_with("run-")
        && id.as_bytes()[4..]
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
}

fn remove_orphan_policy(base: &Path, registration: &sky::json::JsonValue) -> Result<(), String> {
    let policy = util::require_str(registration, "policy")?;
    let sha = util::require_str(registration, "policy_sha256")?;
    let name = format!("{sha}.json");
    let folder = base.join("policies");
    if Path::new(&policy) != folder.join(&name) {
        return Err("Refusing to clean up an unexpected policy path".into());
    }
    util::remove_operator_file(&folder.join(&name), &sha, 4 * 1024 * 1024)
}

fn dispatch(command: &str, opts: &Opts) -> Result<i32, String> {
    if command == "sky-info-hook" {
        info_hook::run();
        return Ok(0);
    }
    if command == "prepare-engine" {
        return bootstrap::run(opts);
    }
    if command == "__model-worker" {
        return Ok(worker::run(opts));
    }
    let prepared = opts.one("prepared-request").is_some() || opts.one("prepared-sha256").is_some();
    if command == "serve"
        && prepared
        && (opts.one("target").is_some() || opts.flag("session-projects"))
    {
        return Err("Prepared requests require a fixed local policy".into());
    }
    if command == "serve" && opts.one("target").is_some() {
        return remote::serve(&base_path(opts)?, opts);
    }
    if command == "serve" {
        if opts.flag("session-projects") {
            if opts.one("policy").is_some() || opts.one("policy-sha256").is_some() {
                return Err("Choose fixed policy or session projects".into());
            }
            return session_mcp::serve(&base_path(opts)?, opts);
        }
        if opts.one("allow-model").is_some() || opts.one("max-context-bytes").is_some() {
            return Err("Session grants require --session-projects; set fixed policy limits with agent-init".into());
        }
        let policy = opts
            .one("policy")
            .ok_or("serve requires --policy <path> --policy-sha256 <sha>")?;
        let sha = opts
            .one("policy-sha256")
            .ok_or("serve requires --policy <path> --policy-sha256 <sha>")?;
        let binary = std::env::current_exe().map_err(|e| e.to_string())?;
        if prepared {
            return sky::mcp_server::serve_standalone_prepared(
                Path::new(policy),
                sha,
                binary,
                Path::new(
                    opts.one("prepared-request")
                        .ok_or("Missing --prepared-request")?,
                ),
                opts.one("prepared-sha256")
                    .ok_or("Missing --prepared-sha256")?,
            );
        }
        return Ok(sky::mcp_server::serve_standalone_with_replies(
            Path::new(policy),
            sha,
            binary,
            opts.flag("compact-replies"),
        ));
    }
    if command == "install" {
        let prefix = Path::new(
            opts.one("prefix")
                .ok_or("Supply --prefix /new/installation")?,
        );
        if opts.flag("configure") {
            config::create_config(opts)?;
        }
        let mut receipt = install::install_with_options(prefix, opts.one("sha256"), opts)?;
        if opts.flag("configure") {
            let report = config::setup(prefix, opts).map_err(|error| {
                format!(
                    "Installed at {}. Run setup there to retry configuration. {error}",
                    prefix.display()
                )
            })?;
            util::set_field(&mut receipt, "setup", report);
        }
        print_json(&receipt);
        return Ok(0);
    }

    let client = opts
        .one("client")
        .map(registration::NativeClient::parse)
        .transpose()?;
    if opts.flag("compact-replies") && client.is_none() {
        return Err("--compact-replies requires --client for registration".into());
    }
    if client.is_some()
        && ["codex", "codex-handoff-only", "project-local"]
            .iter()
            .any(|name| opts.flag(name))
    {
        return Err("Choose --client or Codex project/profile registration".into());
    }
    let base = dispatch_base_path(command, opts)?;
    match command {
        "telemetry" => {
            print_json(&telemetry::command(&base, opts)?);
            Ok(0)
        }
        "__usage-upload" => {
            let _ = telemetry::background(&base);
            Ok(0)
        }
        "login" | "logout" => {
            print_json(&accounts::manage(&base, opts, command == "login")?);
            Ok(0)
        }
        "target-add" | "target-remove" | "target-list" | "remote-config" | "remote-run"
        | "remote-check" | "__remote-worker" => remote::command(command, &base, opts),
        "verify" => {
            print_json(&install::verify(&base)?);
            Ok(0)
        }
        "prepare-image" => image::prepare(&base, opts),
        "verify-image" => verify_image::verify(&base, opts),
        "benchmark" => benchmark::run(&base, opts),
        "agent-config" => {
            if opts.flag("unregister") {
                if !opts.flag("codex") {
                    return Err("--unregister requires --codex".into());
                }
                print_json(&registration::unregister(&base)?);
            } else if let Some(client) = client {
                print_json(
                    &client.config(registration::entry(&base)?, opts.flag("compact-replies")),
                );
            } else {
                println!("{}", registration::configure(&base, opts)?);
            }
            Ok(0)
        }
        "uninstall" => {
            print_json(&install::uninstall(&base, opts)?);
            Ok(0)
        }
        "work" => work::run(&base, opts),
        "watch" => {
            let runs = base.join("runs");
            let target = match opts.one("run") {
                Some(id) if valid_run_id(id) => runs.join(id),
                Some(_) => return Err("Invalid run ID".into()),
                None => live_log::latest_run(&runs)?,
            };
            if !target.is_dir() {
                return Err("Run does not exist".into());
            }
            live_log::run_watch(&target, !opts.flag("follow"))
        }
        "chatgpt-models" => {
            let models = oauth::models(&base)?;
            print_json(&util::obj(vec![("models", util::strings(&models))]));
            Ok(0)
        }
        "chatgpt-login" => {
            oauth::login_mode(&base, opts.flag("new-account"), opts.flag("headless"))?;
            print_json(&util::obj(vec![("ok", sky::json::JsonValue::Bool(true))]));
            Ok(0)
        }
        "chatgpt-logout" => {
            let confirmed = oauth::logout(&base)?;
            print_json(&util::obj(vec![
                ("ok", sky::json::JsonValue::Bool(true)),
                (
                    "remote_revocation_confirmed",
                    sky::json::JsonValue::Bool(confirmed),
                ),
            ]));
            Ok(0)
        }
        "onboard" => {
            print_json(&guided::onboard(&base, opts)?);
            Ok(0)
        }
        "connect" => {
            print_json(&guided::connect(&base, opts)?);
            Ok(0)
        }
        "demo" => {
            let report = guided::demo(&base, opts)?;
            print_json(&report);
            Ok(
                if report.get("ok").and_then(sky::json::JsonValue::as_bool) == Some(true) {
                    0
                } else {
                    2
                },
            )
        }
        "agent-remove" => {
            if let Some(project) = opts.one("project") {
                print_json(&project_config::inspect(&base, project, true)?);
                return Ok(0);
            }
            print_json(&agent::remove(&base, opts)?);
            Ok(0)
        }
        "agent-init" => {
            let integrate = opts.flag("codex") || opts.flag("project-local");
            let reg = if integrate {
                agent::init_attached(&base, opts)?
            } else {
                agent::init(&base, opts)?
            };
            if let Some(client) = client {
                let policy = util::require_str(&reg, "policy")?;
                let sha = util::require_str(&reg, "policy_sha256")?;
                print_json(&client.config(
                    registration::policy_entry(&base, &policy, &sha)?,
                    opts.flag("compact-replies"),
                ));
            } else {
                print_json(&reg);
            }
            Ok(0)
        }
        "agent-doctor" => {
            if let Some(project) = opts.one("project") {
                print_json(&project_config::inspect(&base, project, false)?);
                return Ok(0);
            }
            print_json(&agent::doctor(&base, opts)?);
            Ok(0)
        }
        "setup" => {
            print_json(&config::setup(&base, opts)?);
            Ok(0)
        }
        "doctor" => {
            let (value, code) = config::doctor(&base, opts)?;
            print_json(&value);
            Ok(code)
        }
        "run" => {
            let _lease = sky::mcp_server::acquire_worker_lease()?;
            let outcome = runner::run(&base, opts);
            write_run_receipt(&base, &outcome);
            outcome.map(|(_, code)| code)
        }
        "config" => {
            print_json(&config::set_output_tokens(&base, opts)?);
            Ok(0)
        }
        other => Err(format!("unknown command '{other}'")),
    }
}

fn decode_argv(raw: Vec<std::ffi::OsString>) -> Result<Vec<String>, String> {
    raw.into_iter()
        .enumerate()
        .map(|(index, arg)| {
            arg.into_string()
                .map_err(|_| format!("argument {} must be valid UTF-8", index + 1))
        })
        .collect()
}

fn real_main() -> i32 {
    let raw = match decode_argv(std::env::args_os().skip(1).collect()) {
        Ok(raw) => raw,
        Err(error) => {
            print_error_json(&util::obj(vec![
                ("ok", sky::json::JsonValue::Bool(false)),
                ("error", util::s(error)),
                ("next_step", util::s("Run sky-rs --help for command usage.")),
            ]));
            return 2;
        }
    };
    let (command, opts) = match parse(&raw) {
        Ok(value) => value,
        Err(error) => {
            print_error_json(&util::obj(vec![
                ("ok", sky::json::JsonValue::Bool(false)),
                ("error", util::s(error)),
                ("next_step", util::s("Run sky-rs --help for command usage.")),
            ]));
            return 2;
        }
    };
    if command == "__help" {
        print!("{GLOBAL_HELP}");
        return 0;
    }
    if opts.flag("help") {
        print!("{}", help_text(&command));
        return 0;
    }
    if command == "--version" || opts.flag("version") {
        let mut fields = vec![
            ("ok", sky::json::JsonValue::Bool(true)),
            ("version", util::s(VERSION)),
            ("name", util::s("sky-rs")),
        ];
        if let Some(commit) = option_env!("SKY_BUILD_COMMIT") {
            fields.push(("source_commit", util::s(commit)));
        }
        print_json(&util::obj(fields));
        return 0;
    }
    match dispatch(&command, &opts) {
        Ok(code) => code,
        Err(error) => {
            let next = if matches!(command.as_str(), "setup" | "doctor") {
                "Resolve the reported failure and rerun the same setup step."
            } else if command == "run" {
                RUN_ERROR_NEXT_STEP
            } else if command == "work" {
                "Run sky-rs setup --help for configuration or sky-rs work --help for workspace options."
            } else {
                "Run sky-rs --help for command usage."
            };
            print_error_json(&util::obj(vec![
                ("ok", sky::json::JsonValue::Bool(false)),
                ("error", util::s(error)),
                ("next_step", util::s(next)),
            ]));
            2
        }
    }
}

fn main() {
    std::process::exit(real_main());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn option_token_is_not_swallowed_as_a_value() {
        let error = parse(&argv(&["setup", "--model", "--chatgpt"])).unwrap_err();
        assert_eq!(error, "--model requires a value");
    }

    #[test]
    fn inline_option_like_value_remains_explicit() {
        let (_, opts) = parse(&argv(&["setup", "--model=--chatgpt"])).unwrap();
        assert_eq!(opts.one("model"), Some("--chatgpt"));
    }

    #[test]
    fn unknown_options_are_scoped_to_the_command() {
        let error = parse(&argv(&["doctor", "--model", "x"])).unwrap_err();
        assert_eq!(error, "unknown option '--model' for command 'doctor'");
        assert!(parse(&argv(&["setup", "--model", "x"])).is_ok());
    }

    #[test]
    fn watch_accepts_one_positional_run_and_help_is_recognized() {
        let (_, opts) = parse(&argv(&["watch", "run-abc", "--follow"])).unwrap();
        assert_eq!(opts.one("run"), Some("run-abc"));
        assert!(opts.flag("follow"));
        let (_, opts) = parse(&argv(&["run", "--help"])).unwrap();
        assert!(opts.flag("help"));
        assert!(help_text("run").contains("usage: sky-rs run"));
        assert!(GLOBAL_HELP.contains("usage: sky-rs"));
    }

    #[test]
    fn registration_commands_reject_mixed_targets_before_execution() {
        for command in ["agent-remove", "agent-doctor"] {
            for option in ["--policy", "--policy-sha256"] {
                assert!(parse(&argv(&[command, "--project", "a", option, "b"])).is_err());
            }
            assert!(parse(&argv(&[command, "--project", "a"])).is_ok());
            assert!(parse(&argv(&[command, "--policy", "b", "--policy-sha256", "h"])).is_ok());
        }
    }

    #[test]
    fn run_ids_match_the_python_shape() {
        assert!(valid_run_id("run-0123456789abcdef0123456789abcdef"));
        assert!(!valid_run_id("run-0123456789ABCDEF0123456789abcdef"));
        assert!(!valid_run_id("run-abc"));
        assert!(!valid_run_id("run-0123456789abcdef0123456789abcdeff"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_arguments_are_controlled_decode_errors() {
        use std::os::unix::ffi::OsStringExt;

        let error =
            decode_argv(vec![std::ffi::OsString::from_vec(b"bad-\xff".to_vec())]).unwrap_err();
        assert_eq!(error, "argument 1 must be valid UTF-8");
    }

    #[cfg(unix)]
    #[test]
    fn ownership_commands_preserve_the_logical_symlinked_base() {
        use std::os::unix::fs::symlink;

        let temp = util::TempDir::new().unwrap();
        let real = temp.path().join("real-install");
        let alias = temp.path().join("alias-install");
        std::fs::create_dir(&real).unwrap();
        symlink(&real, &alias).unwrap();
        let mut opts = Opts::default();
        opts.values
            .insert("base".into(), vec![alias.to_str().unwrap().into()]);

        assert_eq!(dispatch_base_path("verify", &opts).unwrap(), alias);
        assert_eq!(dispatch_base_path("uninstall", &opts).unwrap(), alias);
        assert_eq!(
            dispatch_base_path("doctor", &opts).unwrap(),
            real.canonicalize().unwrap()
        );
    }
}
