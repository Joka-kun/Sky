mod ast_edit;
mod bench;
mod chatgpt;
mod checks;
mod compress;
mod context;
mod contract;
mod mcp;
mod output_shape;
mod provider;
#[cfg(test)]
mod regressions;
mod store;
mod types;
#[cfg(not(windows))]
mod warm_py;
#[cfg(windows)]
mod windows;
mod worker;
mod workspace;

use crate::bench::{format_bench_summary, run_ab_benchmark};
#[cfg(test)]
use crate::mcp::handle_mcp_line;
use crate::provider::HttpGateway;
use crate::store::{init_store, list_receipts, load_receipt};
use crate::types::{Contract, ProviderConfig, SKY_TURBO_VERSION};
use crate::worker::execute_delegation;
use serde_json::json;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn default_base_dir() -> PathBuf {
    if let Ok(v) = std::env::var("SKY_TURBO_HOME")
        && !v.is_empty()
    {
        return PathBuf::from(v);
    }
    #[cfg(windows)]
    return windows::default_base();
    #[cfg(not(windows))]
    if let Ok(h) = std::env::var("HOME")
        && !h.is_empty()
    {
        return PathBuf::from(h).join(".sky-turbo");
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(".sky-turbo")
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedProvider {
    provider: String,
    model: String,
    base_url: Option<String>,
    reasoning_effort: Option<String>,
    max_output_tokens: Option<u64>,
}

fn saved_provider(base_dir: &Path) -> Result<ProviderConfig, &'static str> {
    let mut cfg = ProviderConfig::default();
    let path = base_dir.join("config.json");
    if !path
        .try_exists()
        .map_err(|_| "Cannot inspect Turbo configuration")?
    {
        return Ok(cfg);
    }
    let text = crate::workspace::read_text(base_dir, "config.json")
        .map_err(|_| "Cannot read Turbo configuration")?;
    let saved: SavedProvider = serde_json::from_str(&text)
        .map_err(|_| "Invalid Turbo configuration. Check provider, model and base_url.")?;
    cfg.kind = saved.provider;
    cfg.model = saved.model;
    if let Some(url) = saved.base_url {
        cfg.base_url = url;
    }
    if let Some(effort) = saved.reasoning_effort {
        cfg.reasoning_effort = effort;
    }
    if let Some(limit) = saved.max_output_tokens {
        cfg.max_output_tokens = limit;
    }
    Ok(cfg)
}

fn load_provider_for_base(base_dir: &Path) -> Result<ProviderConfig, &'static str> {
    let mut cfg = saved_provider(base_dir)?;

    // Environment overrides
    if let Ok(kind) = std::env::var("SKY_PROVIDER")
        && !kind.is_empty()
    {
        cfg.kind = kind;
    }
    if cfg.kind == "anthropic" && cfg.base_url.trim_end_matches('/') == "https://api.openai.com/v1"
    {
        cfg.base_url = "https://api.anthropic.com/v1".into();
        if cfg.model == "gpt-4.1-mini" {
            cfg.model = "claude-sonnet-4-5".into();
        }
    }
    if let Ok(u) = std::env::var("SKY_BASE_URL")
        && !u.is_empty()
    {
        cfg.base_url = u;
    }
    if let Ok(m) = std::env::var("SKY_MODEL")
        && !m.is_empty()
    {
        cfg.model = m;
    }
    if let Ok(r) = std::env::var("SKY_REASONING_EFFORT")
        && !r.is_empty()
    {
        cfg.reasoning_effort = r;
    }
    let endpoint = cfg.base_url.trim_end_matches('/');
    let default_key = match (cfg.kind.as_str(), endpoint) {
        ("openai", "https://api.openai.com/v1") => std::env::var("OPENAI_API_KEY").ok(),
        ("anthropic", "https://api.anthropic.com/v1") => std::env::var("ANTHROPIC_API_KEY").ok(),
        _ => None,
    };
    cfg.api_key = std::env::var("SKY_API_KEY")
        .ok()
        .or(default_key)
        .unwrap_or_default();
    if cfg.kind == "chatgpt" {
        cfg.chatgpt_base_dir = base_dir.display().to_string();
    }
    crate::provider::validate_endpoint(&cfg)
        .map_err(|_|"Invalid Turbo provider, model, token limit or endpoint. Check config.json and SKY_* variables.")?;
    Ok(cfg)
}

fn print_help() {
    println!(
        "sky-turbo {SKY_TURBO_VERSION} — High-speed, low-cost Sky Core in Rust\n\n\
         Commands:\n\
           doctor [--base DIR]            Check store, sandbox and provider settings (JSON)\n\
           setup --chatgpt-from DIR [--model M] [--reasoning-effort E]\n\
           agent-config [--codex]         Print drop-in MCP config for Codex / stdio clients\n\
           run --project DIR --request-id ID --task TEXT [--write F] [--create F] [--read F] [--check-input F] --check CMD [--return-file F] [--apply] [--sandbox] [--auto-context] [--base DIR] [--no-turbo] [--no-cache]\n\
           serve [--base DIR]             Run stdio JSON-RPC 2.0 MCP server\n\
           receipt --project DIR --request-id ID\n\
           list [--limit N]\n\
           bench                          Run scripted offline A/B estimates\n\
           version                        Print version"
    );
}

// Only CLI pipes need this compatibility path. MCP always uses UTF-8 JSON-RPC.
fn print_cli_json(value: impl std::fmt::Display) {
    #[cfg(windows)]
    {
        use std::io::IsTerminal;
        if !io::stdout().is_terminal() {
            println!("{}", windows::pipe_json(&value.to_string()));
            return;
        }
    }
    println!("{value}");
}

fn run_doctor(base_dir: &Path, db_path: &Path, provider: &ProviderConfig) -> ExitCode {
    let engine = crate::checks::engine_name();
    let ok = init_store(db_path).is_ok()
        && engine.is_ok()
        && crate::provider::validate_endpoint(provider).is_ok();
    let chatgpt_session = crate::chatgpt::session_file_path(base_dir).exists();
    let out = json!({
        "ok": ok,
        "version": SKY_TURBO_VERSION,
        "base": base_dir.display().to_string(),
        "store": db_path.display().to_string(),
        "provider": provider.kind,
        "model": provider.model,
        "reasoning_effort": provider.reasoning_effort,
        "chatgpt_session_present": chatgpt_session,
        "api_key_configured": !provider.api_key.is_empty(),
        "checks_engine": engine.as_ref().copied().unwrap_or("unavailable"),
        "checks_error": engine.err().map(|e| e.to_string()),
        "compute_tool": "python3",
        "cache": "blake3-sqlite-wal+static-prefix-kv"
    });
    print_cli_json(out);
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_setup(args: &[String], base_dir: &Path) -> ExitCode {
    let mut from_dir = String::new();
    let mut provider = "chatgpt".to_string();
    let mut base_url = String::new();

    let mut model = "gpt-6-luna".to_string();
    let mut reasoning_effort = "high".to_string();
    let mut i = 1;
    while i + 1 < args.len() {
        match args[i].as_str() {
            "--chatgpt-from" => from_dir = args[i + 1].clone(),
            "--provider" => provider = args[i + 1].clone(),
            "--base-url" => base_url = args[i + 1].clone(),
            "--api-key" => {
                eprintln!("Use SKY_API_KEY in the environment. Turbo does not store API keys.");
                return ExitCode::from(2);
            }
            "--model" => model = args[i + 1].clone(),
            "--reasoning-effort" => reasoning_effort = args[i + 1].clone(),
            "--base" => {}
            _ => {
                eprintln!("Unknown setup option");
                return ExitCode::from(2);
            }
        }
        i += 2;
    }
    if i != args.len() || (!from_dir.is_empty() && provider != "chatgpt") {
        eprintln!("Check setup arguments. A session requires the chatgpt provider.");
        return ExitCode::from(2);
    }
    let mut check = ProviderConfig {
        kind: provider.clone(),
        model: model.clone(),
        ..ProviderConfig::default()
    };
    if !base_url.is_empty() {
        check.base_url = base_url.clone();
    }
    if let Err(e) = crate::provider::validate_endpoint(&check) {
        eprintln!("{e}");
        return ExitCode::from(2);
    }
    if base_dir.join("config.json").symlink_metadata().is_ok() || base_dir.join("auth").is_symlink()
    {
        eprintln!("Choose a fresh Turbo base. Existing configuration is preserved.");
        return ExitCode::FAILURE;
    }
    if let Err(e) = std::fs::create_dir_all(base_dir.join("auth")) {
        eprintln!("mkdir failed: {e}");
        return ExitCode::FAILURE;
    }
    if !from_dir.is_empty() {
        let src = Path::new(&from_dir).join("auth").join("chatgpt.json");
        let dst = base_dir.join("auth").join("chatgpt.json");
        let imported = crate::workspace::read_text(Path::new(&from_dir), "auth/chatgpt.json")
            .and_then(|data| crate::workspace::new_file(&dst, data.as_bytes()));
        if let Err(e) = imported {
            eprintln!(
                "failed to import ChatGPT session from '{}': {e}",
                src.display()
            );
            return ExitCode::FAILURE;
        }
    }
    let mut cfg = json!({
        "provider": provider,
        "model": model,
        "reasoning_effort": reasoning_effort,
        "max_output_tokens": check.max_output_tokens
    });
    if !base_url.is_empty() {
        cfg["base_url"] = json!(base_url);
    }
    if let Err(e) = crate::workspace::new_file(
        &base_dir.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap().as_bytes(),
    ) {
        eprintln!("write config.json failed: {e}");
        return ExitCode::FAILURE;
    }
    print_cli_json(
        json!({"ok": true, "base": base_dir.display().to_string(), "provider": provider, "model": model, "reasoning_effort": reasoning_effort}),
    );
    ExitCode::SUCCESS
}

fn run_agent_config(args: &[String], base_dir: &Path) -> ExitCode {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "sky-turbo".into());
    let base_s = base_dir.display().to_string();
    let mut env_vars = vec![
        "SKY_PROVIDER",
        "SKY_MODEL",
        "SKY_BASE_URL",
        "SKY_API_KEY",
        "SKY_REASONING_EFFORT",
    ];
    if cfg!(windows) {
        env_vars.extend(["ProgramFiles", "SKY_TURBO_IMAGE"]);
    }
    let codex_toml = format!(
        "[mcp_servers.sky_turbo]\ncommand = {}\nargs = [\"serve\", \"--base\", {}]\nenv_vars = {}\n",
        json!(exe),
        json!(base_s),
        json!(env_vars)
    );
    let wants_codex = args.iter().any(|a| a == "--codex");
    let out = json!({
        "ok": true,
        "mcp": {
            "command": exe,
            "args": ["serve", "--base", base_s]
        },
        "codex_toml": codex_toml,
        "codex_hint": if wants_codex { "Add codex_toml to ~/.codex/config.toml" } else { "Pass --codex for Codex instructions" }
    });
    print_cli_json(serde_json::to_string_pretty(&out).unwrap());
    ExitCode::SUCCESS
}

fn write_reply(reply: Option<String>) -> io::Result<()> {
    if let Some(reply) = reply {
        let mut out = io::stdout().lock();
        writeln!(out, "{reply}")?;
        out.flush()?;
    }
    Ok(())
}

fn run_serve(provider: &ProviderConfig, runs_root: &Path, db_path: &Path) -> ExitCode {
    use std::sync::mpsc::{TrySendError, sync_channel};
    // Keep mutations serial. Status and cancellation must remain usable while
    // a provider call is outstanding, even if another delegation is queued.
    let mut pending = mcp::Pending::default();
    let dispatch = |root: &serde_json::Value, queued| {
        write_reply(mcp::handle_request(
            root,
            queued,
            provider,
            runs_root,
            db_path,
            &HttpGateway,
        ))
    };
    let result = std::thread::scope(|scope| -> io::Result<()> {
        let (tx, rx) = sync_channel(8);
        let work = scope.spawn(move || -> io::Result<()> {
            for (root, _tickets) in rx {
                dispatch(&root, false)?;
            }
            Ok(())
        });
        for line in io::stdin().lock().lines() {
            let root = match mcp::parse_request(&line?) {
                Ok(root) => root,
                Err(reply) => {
                    write_reply(reply)?;
                    continue;
                }
            };
            let name = root
                .pointer("/params/name")
                .and_then(serde_json::Value::as_str);
            if root["method"] == "tools/call"
                && matches!(
                    name,
                    Some("sky_delegate" | "sky_run" | "sky_delegate_batch" | "sky_apply")
                )
            {
                let tickets = pending.track(&root);
                match tx.try_send((root, tickets)) {
                    Ok(()) => (),
                    Err(TrySendError::Full((req, _))) => write_reply(mcp::busy_reply(&req))?,
                    Err(TrySendError::Disconnected(_)) => {
                        return Err(io::Error::other("Sky worker stopped"));
                    }
                }
            } else {
                dispatch(&root, pending.contains(&root))?;
            }
        }
        drop(tx);
        work.join()
            .map_err(|_| io::Error::other("Sky worker panicked"))?
    });
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_delegate_cli(
    args: &[String],
    provider: &ProviderConfig,
    runs_root: &Path,
    db_path: &Path,
) -> ExitCode {
    let mut contract = Contract {
        request_id: format!("cli-{}-{}", std::process::id(), crate::worker::now_ns()),
        ..Contract::default()
    };
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--apply" => {
                contract.auto_apply = true;
                i += 1;
            }
            "--no-turbo" => {
                contract.turbo_mode = false;
                i += 1;
            }
            "--no-cache" => {
                contract.enable_cache = false;
                i += 1;
            }
            "--sandbox" => {
                contract.enable_sandbox = true;
                i += 1;
            }
            "--auto-context" => {
                contract.auto_context = true;
                i += 1;
            }
            "--auto-checks" => {
                contract.auto_checks = true;
                i += 1;
            }
            flag if i + 1 < args.len() => {
                let val = args[i + 1].clone();
                match flag {
                    "--project" => contract.project = val,
                    "--request-id" => contract.request_id = val,
                    "--task" => contract.task = val,
                    "--read" => contract.read_paths.push(val),
                    "--check-input" => contract.check_inputs.push(val),
                    "--write" => contract.write_paths.push(val),
                    "--create" => contract.create_paths.push(val),
                    "--check" => contract.checks.push(val),
                    "--return-file" => contract.return_file = Some(val),
                    "--scope-dir" => contract.scope_dir = Some(val),
                    "--query" => contract.query = Some(val),
                    "--base" => {}
                    _ => {
                        eprintln!("Unknown run option");
                        return ExitCode::from(2);
                    }
                }
                i += 2;
            }
            _ => {
                eprintln!("Expected a run option and its value");
                return ExitCode::from(2);
            }
        }
    }

    let gw = HttpGateway;
    match execute_delegation(&contract, provider, runs_root, db_path, &gw) {
        Ok(rec) => {
            print_cli_json(serde_json::to_string(&rec).unwrap_or_default());
            if rec.state == "SUCCEEDED" {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            print_cli_json(json!({"error": e.code(), "message": e.to_string()}));
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "--help" | "-h" | "help") {
        print_help();
        return ExitCode::SUCCESS;
    }
    if matches!(args[0].as_str(), "version" | "--version" | "-V") {
        println!("sky-turbo {SKY_TURBO_VERSION}");
        return ExitCode::SUCCESS;
    }

    let mut base_dir = default_base_dir();
    let mut i = 1;
    while i + 1 < args.len() {
        if args[i] == "--base" {
            base_dir = PathBuf::from(&args[i + 1]);
            i += 2;
        } else {
            i += 1;
        }
    }
    #[cfg(windows)]
    let _base_guard = match windows::open_base(&base_dir) {
        Ok(root) => root,
        Err(error) => {
            eprintln!("Choose a dedicated private Turbo directory on a local drive. {error}");
            return ExitCode::FAILURE;
        }
    };
    if base_dir.is_symlink()
        || base_dir.join("sky.db").is_symlink()
        || base_dir.join("runs").is_symlink()
        || base_dir.join("config.json").is_symlink()
        || base_dir.join("auth").is_symlink()
        || crate::chatgpt::session_file_path(&base_dir).is_symlink()
        || base_dir.join("bin/sky-rs").is_file()
    {
        eprintln!("Use a dedicated Turbo data directory without symlinks.");
        return ExitCode::FAILURE;
    }
    #[cfg(unix)]
    if matches!(args[0].as_str(), "run" | "setup" | "serve" | "doctor") {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !base_dir.exists()
            && let Err(err) = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&base_dir)
        {
            eprintln!("Cannot create Turbo directory: {err}");
            return ExitCode::FAILURE;
        }
        if !base_dir
            .metadata()
            .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o077 == 0)
        {
            eprintln!("Choose a private Turbo directory (mode 0700).");
            return ExitCode::FAILURE;
        }
    }
    let runs_root = base_dir.join("runs");
    let db_path = base_dir.join("sky.db");
    let provider = if matches!(args[0].as_str(), "doctor" | "run" | "serve") {
        match load_provider_for_base(&base_dir) {
            Ok(config) => config,
            Err(message) => {
                eprintln!("{message}");
                return ExitCode::from(2);
            }
        }
    } else {
        ProviderConfig::default()
    };

    match args[0].as_str() {
        "doctor" => run_doctor(&base_dir, &db_path, &provider),
        "setup" => run_setup(&args, &base_dir),
        "agent-config" => run_agent_config(&args, &base_dir),
        "serve" => run_serve(&provider, &runs_root, &db_path),
        "run" => run_delegate_cli(&args, &provider, &runs_root, &db_path),
        "receipt" => {
            let mut project = "";
            let mut req_id = "";
            let mut i = 1;
            while i + 1 < args.len() {
                if args[i] == "--project" {
                    project = &args[i + 1];
                } else if args[i] == "--request-id" {
                    req_id = &args[i + 1];
                }
                i += 2;
            }
            match load_receipt(&db_path, project, req_id) {
                Ok(Some(r)) => {
                    print_cli_json(serde_json::to_string(&r).unwrap_or_default());
                    ExitCode::SUCCESS
                }
                _ => {
                    println!("{{\"error\":\"NOT_FOUND\"}}");
                    ExitCode::FAILURE
                }
            }
        }
        "list" => {
            let mut limit = 20usize;
            if args.len() >= 3 && args[1] == "--limit" {
                limit = args[2].parse().unwrap_or(20);
            }
            match list_receipts(&db_path, limit) {
                Ok(rows) => {
                    print_cli_json(serde_json::to_string(&rows).unwrap_or_default());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "bench" => match run_ab_benchmark() {
            Ok(rows) => {
                print!("{}", format_bench_summary(&rows));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("bench failed: {e}");
                ExitCode::FAILURE
            }
        },
        other => {
            eprintln!("unknown command '{other}' (run 'sky-turbo --help')");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::{compress_to_skeleton, distill_check_output, strip_ansi};
    use crate::contract::{security_name_fold, sha256_hex, validate_contract, validate_rel_path};
    use crate::provider::{ModelTurnResponse, ScriptedGateway, ToolCall, parse_openai_response};
    use std::fs;

    #[test]
    fn sha256_and_security_fold() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(security_name_fold("Straße"), "strasse");
        assert_eq!(security_name_fold("ﬁle.PY"), "file.py");
    }

    #[test]
    fn contract_rejects_traversal_and_case_collision() {
        assert!(validate_rel_path("../etc/passwd").is_err());
        assert!(validate_rel_path("/abs/path").is_err());
        let bad = Contract {
            project: std::env::temp_dir().join("demo").display().to_string(),
            request_id: "r1".into(),
            task: "test".into(),
            write_paths: vec!["Foo.py".into()],
            create_paths: vec!["foo.py".into()],
            checks: vec!["true".into()],
            ..Contract::default()
        };
        assert!(validate_contract(&bad).is_err());
    }

    #[test]
    fn compressor_and_distiller_work() {
        assert_eq!(strip_ansi("\x1b[31mFAIL\x1b[0m"), "FAIL");
        let mut src = String::from("import os\n\n");
        for i in 0..25 {
            src.push_str(&format!("def fn_{i}(x: int, weight: float) -> float:\n"));
            for j in 0..6 {
                src.push_str(&format!(
                    "    accumulator_{j} = (x + {j}) * weight + 0.00125\n"
                ));
            }
            src.push_str("    return accumulator_5\n\n");
        }
        let skel = compress_to_skeleton("big.py", &src);
        assert!(skel.contains("def fn_0("));
        assert!(skel.len() * 10 < src.len() * 4);

        let mut log = String::new();
        for i in 0..100 {
            log.push_str(&format!("\x1b[32mPASS\x1b[0m test_{i} ok\n"));
        }
        log.push_str("\x1b[31mFAIL\x1b[0m AssertionError: expected 42\n");
        let dist = distill_check_output(&log, "");
        assert!(dist.contains("AssertionError: expected 42"));
        assert!(!dist.contains("\x1b["));
    }

    #[test]
    fn sse_openai_parser_handles_chatgpt_bridge() {
        let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"compute_and_verify\",\"arguments\":\"{\\\"code\\\":\\\"print(42)\\\",\\\"path\\\":\\\"ans.txt\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"input_tokens\":310,\"output_tokens\":40,\"input_tokens_details\":{\"cached_tokens\":128}}}\n\ndata: [DONE]\n\n";
        let resp = parse_openai_response(sse).unwrap();
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "compute_and_verify");
        assert_eq!(resp.usage.input_tokens, 310);
        assert_eq!(resp.usage.cached_input_tokens, 128);
    }

    #[test]
    fn fused_compute_and_verify_completes_in_1_turn() {
        let base =
            std::env::temp_dir().join(format!("sky-turbo-test-compute-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let proj = base.join("project");
        let runs = base.join("runs");
        let db = base.join("sky.db");
        fs::create_dir_all(&proj).unwrap();

        let gw = ScriptedGateway::new(vec![ModelTurnResponse {
            content: "Computing exact answer".into(),
            tool_calls: vec![ToolCall {
                id: "t1".into(),
                name: "compute_and_verify".into(),
                arguments_json: r#"{"code":"import json; print(json.dumps({'ans': 6 * 7}))","path":"answer.txt","summary":"computed 42"}"#.into(),
            }],
            finish_reason: "tool_calls".into(),
            ..ModelTurnResponse::default()
        }]);

        let c = Contract {
            project: proj.display().to_string(),
            request_id: "compute-1".into(),
            task: "Compute 6*7".into(),
            create_paths: vec!["answer.txt".into()],
            checks: vec![r#"python3 -B -c "import json, pathlib; assert json.loads(pathlib.Path('answer.txt').read_text()) == {'ans': 42}""#.into()],
            return_file: Some("answer.txt".into()),
            ..Contract::default()
        };

        let rec = execute_delegation(&c, &ProviderConfig::default(), &runs, &db, &gw).unwrap();
        assert_eq!(rec.state, "SUCCEEDED");
        assert_eq!(rec.usage.turns, 1);
        assert!(rec.verified_artifact.is_some());

        // Repeat hits BLAKE3 cache at 0 turns!
        let mut repeat = c.clone();
        repeat.request_id = "compute-2".into();
        let rec2 =
            execute_delegation(&repeat, &ProviderConfig::default(), &runs, &db, &gw).unwrap();
        assert_ne!(rec2.candidate_dir, rec.candidate_dir);
        assert_ne!(rec2.apply_token, rec.apply_token);
        assert_eq!(rec2.state, "SUCCEEDED");
        assert!(rec2.usage.cache_hit);
        assert_eq!(rec2.usage.turns, 0);

        crate::store::close_store(&db);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn offline_benchmark_exercises_scripted_turn_and_cache_paths() {
        let rows = run_ab_benchmark().unwrap();
        assert_eq!(rows.len(), 5);
        let base_toks: u64 = rows.iter().map(|r| r.base_tokens).sum();
        let turbo_toks: u64 = rows.iter().map(|r| r.turbo_tokens).sum();
        assert!(turbo_toks * 3 < base_toks);
    }

    #[test]
    fn auto_context_discovers_python_and_rust_imports() {
        let base = std::env::temp_dir().join(format!("sky-turbo-ctx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(base.join("app.py"), "from helper import calc\n").unwrap();
        fs::write(base.join("helper.py"), "def calc(x): return x + 1\n").unwrap();
        fs::write(base.join("src/main.rs"), "use crate::util::run;\n").unwrap();
        fs::write(base.join("src/util.rs"), "pub fn run() {}\n").unwrap();

        let found = crate::context::discover_auto_context(
            &base,
            &["app.py".into(), "src/main.rs".into()],
            &[],
            8,
        );
        assert!(found.contains(&"helper.py".to_string()));
        assert!(found.contains(&"src/util.rs".to_string()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn native_responses_sse_parser_extracts_tool_and_cache_usage() {
        let sse = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"function_call\",\"call_id\":\"fc_1\",\"name\":\"compute_and_verify\",\"arguments\":\"{\\\"code\\\":\\\"print(1)\\\",\\\"path\\\":\\\"a.txt\\\"}\"}],\"usage\":{\"input_tokens\":512,\"output_tokens\":48,\"input_tokens_details\":{\"cached_tokens\":384}}}}\n\n";
        let resp = crate::chatgpt::parse_responses_sse(sse.as_bytes()).unwrap();
        assert_eq!(resp.tool_calls.len(), 1);
        assert_eq!(resp.tool_calls[0].name, "compute_and_verify");
        assert_eq!(resp.usage.input_tokens, 512);
        assert_eq!(resp.usage.cached_input_tokens, 384);
        assert_eq!(resp.usage.output_tokens, 48);
    }

    #[test]
    fn zero_search_inline_diff_sky_apply_and_batch_mcp_work_end_to_end() {
        let base =
            std::env::temp_dir().join(format!("sky-turbo-e2e-parent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let proj = base.join("project");
        let runs = base.join("runs");
        let db = base.join("sky.db");
        fs::create_dir_all(&proj).unwrap();
        fs::write(
            proj.join("billing.py"),
            "def total_cents(price, qty):\n    return price * qty + 1\n",
        )
        .unwrap();
        fs::write(
            proj.join("test_billing.py"),
            "import unittest\nfrom billing import total_cents\nclass T(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(total_cents(10, 4), 40)\n",
        )
        .unwrap();

        let gw = ScriptedGateway::new(vec![ModelTurnResponse {
            content: "Fixing billing.py".into(),
            tool_calls: vec![ToolCall {
                id: "b1".into(),
                name: "batch_edit_verify".into(),
                arguments_json: r#"{"edits":[{"path":"billing.py","target":"price * qty + 1","replacement":"price * qty"}],"summary":"fixed off-by-one"}"#.into(),
            }],
            finish_reason: "tool_calls".into(),
            ..ModelTurnResponse::default()
        }]);

        // Parent passes ONLY scope_dir + query — 0 filenames, 0 checks!
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "sky_delegate",
                "arguments": {
                    "project": proj.display().to_string(),
                    "request_id": "zero-search-1",
                    "task": "Fix total_cents off-by-one bug",
                    "scope_dir": ".",
                    "query": "total_cents",
                    "auto_checks": true
                }
            }
        });
        let reply = handle_mcp_line(
            &req.to_string(),
            &ProviderConfig::default(),
            &runs,
            &db,
            &gw,
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&reply).unwrap();
        let rec: serde_json::Value =
            serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(rec["state"].as_str().unwrap(), "SUCCEEDED");
        let diff = rec["unified_diff"].as_str().unwrap();
        assert!(diff.contains("--- a/billing.py"));
        assert!(diff.contains("-    return price * qty + 1"));
        assert!(diff.contains("+    return price * qty"));
        let token = rec["apply_token"].as_str().unwrap();

        // Source untouched before sky_apply
        assert!(
            fs::read_to_string(proj.join("billing.py"))
                .unwrap()
                .contains("+ 1")
        );

        // Apply via MCP sky_apply using apply_token (0 extra read turns!)
        let apply_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "sky_apply",
                "arguments": {
                    "project": proj.display().to_string(),
                    "request_id": "zero-search-1",
                    "apply_token": token
                }
            }
        });
        let apply_reply = handle_mcp_line(
            &apply_req.to_string(),
            &ProviderConfig::default(),
            &runs,
            &db,
            &gw,
        )
        .unwrap();
        assert!(apply_reply.contains("billing.py"));
        assert!(
            !fs::read_to_string(proj.join("billing.py"))
                .unwrap()
                .contains("+ 1")
        );

        crate::store::close_store(&db);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn focused_hunk_prefill_and_auto_apply_work_on_large_package() {
        let base = std::env::temp_dir().join(format!("sky-turbo-focus-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let proj = base.join("project");
        let runs = base.join("runs");
        let db = base.join("sky.db");
        fs::create_dir_all(proj.join("pkg")).unwrap();
        fs::write(proj.join("pkg/__init__.py"), "from .mod_a import helper\n").unwrap();
        fs::write(proj.join("pkg/mod_a.py"), "def helper(): return 7\n").unwrap();
        // > 9 KiB file so focused hunk extractor activates
        let mut big = String::new();
        for i in 0..300 {
            big.push_str(&format!("def pad_{i}():\n    return {i}\n\n"));
        }
        big.push_str(
            "def target_fn(x):\n    from pkg import helper\n    return x + helper() + 1\n",
        );
        fs::write(proj.join("pkg/big.py"), &big).unwrap();

        let focused = crate::compress::compress_focused_write_file(
            "pkg/big.py",
            &big,
            Some("target_fn"),
            "fix target_fn",
        );
        assert!(focused.contains("def target_fn(x):"));
        assert!(focused.contains("return x + helper() + 1"));
        assert!(focused.len() < big.len());

        let gw = ScriptedGateway::new(vec![ModelTurnResponse {
            content: "Fixing target_fn".into(),
            tool_calls: vec![ToolCall {
                id: "f1".into(),
                name: "batch_edit_verify".into(),
                arguments_json: r#"{"edits":[{"path":"pkg/big.py","target":"return x + helper() + 1","replacement":"return x + helper()"}],"summary":"fixed"}"#.into(),
            }],
            finish_reason: "tool_calls".into(),
            ..ModelTurnResponse::default()
        }]);
        let c = Contract {
            project: proj.display().to_string(),
            request_id: "focus-auto-1".into(),
            task: "Fix target_fn".into(),
            scope_dir: Some("pkg".into()),
            query: Some("target_fn".into()),
            checks: vec![
                r#"python3 -B -c "from pkg.big import target_fn; assert target_fn(5) == 12""#
                    .into(),
            ],
            auto_apply: true,
            ..Contract::default()
        };
        let rec = execute_delegation(&c, &ProviderConfig::default(), &runs, &db, &gw).unwrap();
        assert_eq!(rec.state, "SUCCEEDED");
        assert_eq!(rec.applied_files, vec!["pkg/big.py".to_string()]);
        assert!(
            fs::read_to_string(proj.join("pkg/big.py"))
                .unwrap()
                .contains("return x + helper()\n")
        );
        crate::store::close_store(&db);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn ast_symbol_and_line_edits_work_for_python_and_rust() {
        let py = "def keep():\n    return 1\n\ndef buggy(\n    x,\n):\n    return x + 1\n\ndef after():\n    return 2\n";
        let fixed_py = crate::ast_edit::replace_symbol_block(
            "mod.py",
            py,
            "buggy",
            "def buggy(x):\n    return x\n",
        )
        .unwrap();
        assert!(fixed_py.contains("def keep():"));
        assert!(fixed_py.contains("def buggy(x):\n    return x\n"));
        assert!(fixed_py.contains("def after():"));
        assert!(!fixed_py.contains("x + 1"));

        let rs = "pub fn a() -> i32 {\n    let s = \"}\"; // fake brace\n    1 + 1\n}\npub fn b() -> i32 { 2 }\n";
        let fixed_rs =
            crate::ast_edit::replace_symbol_block("lib.rs", rs, "a", "pub fn a() -> i32 { 42 }")
                .unwrap();
        assert!(fixed_rs.contains("pub fn a() -> i32 { 42 }"));
        assert!(fixed_rs.contains("pub fn b() -> i32 { 2 }"));

        let line_ed = crate::ast_edit::replace_line_range(py, 7, 7, "    return x * 2").unwrap();
        assert!(line_ed.contains("return x * 2"));
    }

    #[cfg(not(windows))]
    #[test]
    fn warm_python_daemon_executes_and_isolates_modules() {
        let parsed = crate::warm_py::parse_inline_python_check(
            r#"PYTHONPATH=src python3 -B -c "import sys; print(1+1)""#,
        )
        .unwrap();
        assert_eq!(parsed.0, "src");
        assert_eq!(parsed.1, "import sys; print(1+1)");
        assert!(crate::warm_py::parse_inline_python_check("python3 -c 'print(1)' | cat").is_none());

        let base = std::env::temp_dir().join(format!("sky-turbo-warm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("mymod.py"), "VAL = 1\n").unwrap();

        let (c1, _, o1, _) =
            crate::warm_py::run_warm_python("import mymod; print(mymod.VAL)", &base, "", 5000)
                .unwrap();
        assert_eq!(c1, 0);
        assert_eq!(o1.trim(), "1");

        // Update file on disk and verify sys.modules was cleaned (fresh import sees VAL = 2!)
        fs::write(base.join("mymod.py"), "VAL = 2\n").unwrap();
        let (c2, ms2, o2, _) =
            crate::warm_py::run_warm_python("import mymod; print(mymod.VAL)", &base, "", 5000)
                .unwrap();
        assert_eq!(c2, 0);
        assert_eq!(o2.trim(), "2");
        assert!(ms2 < 50, "warm python call should be fast, took {ms2}ms");

        let _ = fs::remove_dir_all(&base);
    }
}
