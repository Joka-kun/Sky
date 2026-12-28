// Tests use deterministic responses, temporary project trees and no provider keys.
use crate::provider::{ModelTurnResponse, ScriptedGateway, ToolCall};
use crate::types::{Contract, ProviderConfig, Receipt, SkyResult};
use crate::worker::{build_initial_user_message, execute_delegation, execute_delegation_batch};
use crate::workspace::{apply_verified_receipt, prepare_workspace, read_scoped};
use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn delegation_output_budget_preserves_explicit_limits() {
    let mut input =
        serde_json::json!({"project":"/tmp/project", "request_id":"budget", "task":"Edit"});
    let implicit: Contract = serde_json::from_value(input.clone()).unwrap();
    assert_eq!(implicit.max_output_tokens, 24_000);
    assert_eq!(
        Contract::default().max_output_tokens,
        implicit.max_output_tokens
    );
    assert_eq!(
        ProviderConfig::default().max_output_tokens,
        implicit.max_output_tokens
    );
    input["max_output_tokens"] = serde_json::json!(12000);
    let explicit: Contract = serde_json::from_value(input).unwrap();
    assert_eq!(explicit.max_output_tokens, 12_000);
}

struct Fixture {
    root: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "sky-turbo-regression-{}-{}-{}",
            NEXT.fetch_add(1, Ordering::Relaxed),
            std::process::id(),
            crate::worker::now_ns()
        ));
        fs::create_dir(&root).unwrap();
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("source.txt"), "before").unwrap();
        Self { root, project }
    }
    fn contract(&self, id: &str) -> Contract {
        Contract {
            project: self.project.display().to_string(),
            request_id: id.into(),
            task: "Update the sample".into(),
            write_paths: vec!["source.txt".into()],
            checks: vec![r#"test "$(cat source.txt)" = after"#.into()],
            ..Contract::default()
        }
    }
    fn run(&self, c: &Contract, edit: bool) -> SkyResult<Receipt> {
        let replies = if edit {
            vec![ModelTurnResponse {
                tool_calls: vec![ToolCall {
                    id: "edit".into(),
                    name: "batch_edit_verify".into(),
                    arguments_json: r#"{"edits":[{"path":"source.txt","content":"after"}]}"#.into(),
                }],
                ..ModelTurnResponse::default()
            }]
        } else {
            vec![]
        };
        execute_delegation(
            c,
            &ProviderConfig::default(),
            &self.root.join("runs"),
            &self.root.join("db"),
            &ScriptedGateway::new(replies),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        crate::store::close_store(&self.root.join("db"));
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn cache_reuses_only_verified_bytes_and_mints_a_new_token() {
    let f = Fixture::new();
    let rec = f.run(&f.contract("first"), true).unwrap();
    let next = f.run(&f.contract("second"), false).unwrap();
    assert!(next.usage.cache_hit);
    assert_eq!(next.usage.turns, 0);
    assert_eq!(next.usage.check_cache_hits, 0);
    assert_ne!(next.candidate_dir, rec.candidate_dir);
    assert_ne!(next.apply_token, rec.apply_token);
    assert!(apply_verified_receipt(&next, rec.apply_token.as_ref().unwrap()).is_err());
    let token = next.apply_token.as_ref().unwrap();
    assert_eq!(
        apply_verified_receipt(&next, token).unwrap(),
        ["source.txt"]
    );
    assert!(apply_verified_receipt(&next, token).is_err());
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "after"
    );
}

#[test]
fn stale_original_and_tampered_candidate_do_not_apply() {
    let f = Fixture::new();
    let rec = f.run(&f.contract("one"), true).unwrap();
    let token = rec.apply_token.as_ref().unwrap();
    let src = f.project.join("source.txt");
    fs::write(&src, "user edit").unwrap();
    assert!(apply_verified_receipt(&rec, token).is_err());
    assert_eq!(fs::read_to_string(&src).unwrap(), "user edit");
    fs::write(&src, "before").unwrap();
    fs::write(Path::new(&rec.candidate_dir).join("source.txt"), "other").unwrap();
    assert!(apply_verified_receipt(&rec, token).is_err());
    let mut c = f.contract("auto");
    c.auto_apply = true;
    assert!(f.run(&c, false).is_err());
    let row = crate::store::load_receipt(&f.root.join("db"), &c.project, "auto")
        .unwrap()
        .unwrap();
    assert_eq!(row.state, "FAILED");
    assert_eq!(fs::read_to_string(src).unwrap(), "before");
}

#[test]
fn duplicate_request_and_existing_create_do_not_destroy_data() {
    let f = Fixture::new();
    let c = f.contract("one");
    let rec = f.run(&c, true).unwrap();
    assert!(f.run(&c, true).is_err());
    assert_eq!(
        fs::read_to_string(Path::new(&rec.candidate_dir).join("source.txt")).unwrap(),
        "after"
    );
    let mut conflict = f.contract("two");
    conflict.create_paths = std::mem::take(&mut conflict.write_paths);
    assert!(f.run(&conflict, true).is_err());
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
}

#[test]
fn simultaneous_jobs_must_have_disjoint_paths_and_request_ids() {
    let f = Fixture::new();
    for (id, name) in [("b", "SOURCE.txt"), ("a", "other.py")] {
        let mut b = f.contract(id);
        b.write_paths = vec![name.into()];
        let err = execute_delegation_batch(
            &[f.contract("a"), b],
            &ProviderConfig::default(),
            &f.root.join("runs"),
            &f.root.join("db"),
            &ScriptedGateway::new(vec![]),
        )
        .unwrap_err();
        assert_eq!(err.code(), "INVALID_CONTRACT");
        assert!(!f.root.join("runs").exists());
    }
}

#[test]
fn check_only_inputs_are_not_worker_reads_or_prefills() {
    let f = Fixture::new();
    fs::write(f.project.join("test.py"), "CHECK_ONLY_SENTINEL = 42").unwrap();
    let mut c = f.contract("a");
    c.check_inputs = vec!["test.py".into()];
    let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
    assert!(!build_initial_user_message(&ws).contains("CHECK_ONLY_SENTINEL"));
    assert!(read_scoped(&ws, "test.py", 1, 1).is_err());
    assert!(ws.candidate_dir.join("test.py").is_file());
    c.read_paths = c.check_inputs.clone();
    assert!(crate::contract::validate_contract(&c).is_err());
}

#[cfg(unix)]
#[test]
fn no_links_back_to_project_or_outside_scope() {
    let f = Fixture::new();
    fs::write(f.project.join("helper.py"), "X = 1").unwrap();
    std::os::unix::fs::symlink(&f.root, f.project.join("linked")).unwrap();
    let mut c = f.contract("a");
    c.scope_dir = Some(".".into());
    let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
    assert!(!ws.candidate_dir.join("linked").exists());
    fs::write(ws.candidate_dir.join("helper.py"), "X = 2").unwrap();
    assert_eq!(
        fs::read_to_string(f.project.join("helper.py")).unwrap(),
        "X = 1"
    );
    for scope in ["linked", "..", "../project", "/"] {
        c.scope_dir = Some(scope.into());
        assert!(f.run(&c, false).is_err());
    }
    c.scope_dir = None;
    c.read_paths = vec!["linked/project/source.txt".into()];
    assert!(f.run(&c, false).is_err());
}

#[test]
fn check_timeout_covers_child_pipes() {
    let f = Fixture::new();
    let start = std::time::Instant::now();
    let check =
        crate::checks::run_check("limit", "sleep 5 & wait", &f.project, 150, false).unwrap();
    assert!(check.timed_out && !check.passed);
    assert!(start.elapsed() < std::time::Duration::from_secs(4));
}

#[cfg(not(windows))]
#[test]
fn warm_python_honors_deadline_and_restarts_for_next_job() {
    let f = Fixture::new();
    let first =
        crate::warm_py::run_warm_python("import time; time.sleep(5)", &f.project, "", 100).unwrap();
    assert_eq!(first.0, -1);
    let second = crate::warm_py::run_warm_python("print(42)", &f.project, "", 5000).unwrap();
    assert_eq!(second.2, "42\n");
}

#[cfg(target_os = "macos")]
#[test]
fn seatbelt_checks_are_read_only_and_compute_cannot_read_check_files() {
    let f = Fixture::new();
    let result =
        crate::checks::run_check("control", "cat source.txt", &f.project, 5000, true).unwrap();
    assert!(result.passed);
    assert_eq!(result.stdout, "before");
    let write =
        crate::checks::run_check("write", "echo changed > source.txt", &f.project, 5000, true)
            .unwrap();
    assert!(!write.passed);
    let mut contract = f.contract("compute-empty");
    contract.enable_sandbox = true;
    contract.check_inputs = vec!["guard.txt".into()];
    fs::write(f.project.join("guard.txt"), "check-only").unwrap();
    let ws = prepare_workspace(&contract, &f.root.join("runs")).unwrap();
    for path in [
        "source.txt",
        "../candidate/guard.txt",
        "../candidate/source.txt",
    ] {
        let code = format!("print(open({path:?}).read())");
        let compute = crate::checks::run_compute_python(&code, &ws, 5000).unwrap();
        assert!(!compute.0, "unexpected access to {path}");
        assert!(!ws.candidate_dir.parent().unwrap().join("compute").exists());
    }
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
}

#[test]
fn incomplete_or_unresolved_work_never_applies_even_with_an_empty_check() {
    let f = Fixture::new();
    let tool = |name: &str, args: &str| ModelTurnResponse {
        tool_calls: vec![ToolCall {
            id: "call".into(),
            name: name.into(),
            arguments_json: args.into(),
        }],
        ..Default::default()
    };
    let write = tool("code_write", r#"{"path":"source.txt","content":"after"}"#);
    let end = ModelTurnResponse::default();
    for (id, turns, expected) in [
        ("no-changes", vec![end.clone()], "INCOMPLETE_SUBMISSION"),
        ("turn-limit", vec![write.clone()], "TURN_LIMIT"),
        (
            "incomplete",
            vec![write.clone(), end.clone()],
            "INCOMPLETE_SUBMISSION",
        ),
        (
            "missing-content",
            vec![tool("code_write", r#"{"path":"source.txt"}"#), end.clone()],
            "TOOL_FAILED",
        ),
        (
            "inspect-after-error",
            vec![
                write.clone(),
                tool("batch_edit_verify", r#"{"edits":[]}"#),
                tool("compute_and_verify", r#"{"code":"print('inspect only')"}"#),
                end.clone(),
            ],
            "TOOL_FAILED",
        ),
        (
            "broken-batch",
            vec![
                tool(
                    "batch_edit_verify",
                    r#"{"edits":[{"path":"source.txt","content":"after"},{"path":"source.txt","target":"after"}]}"#,
                ),
                end,
            ],
            "TOOL_FAILED",
        ),
    ] {
        let mut c = f.contract(id);
        c.auto_apply = true;
        c.checks = vec!["true".into()];
        c.max_turns = turns.len();
        if id == "incomplete" {
            c.create_paths.push("extra.txt".into());
        }
        let receipt = execute_delegation(
            &c,
            &ProviderConfig::default(),
            &f.root.join("runs"),
            &f.root.join("db"),
            &ScriptedGateway::new(turns),
        )
        .unwrap();
        assert_eq!(receipt.error_code.as_deref(), Some(expected), "{id}");
        assert_eq!(receipt.state, "FAILED");
        assert!(receipt.apply_token.is_none() && receipt.applied_files.is_empty());
        assert_eq!(
            fs::read_to_string(f.project.join("source.txt")).unwrap(),
            "before"
        );
        if id == "broken-batch" || id == "missing-content" {
            assert!(receipt.changed_files.is_empty());
        }
    }
}

#[test]
fn sequential_edits_in_one_batch_use_the_previous_result() {
    let f = Fixture::new();
    let c = f.contract("batch");
    let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
    let edits = [
        serde_json::json!({"path":"source.txt","target":"before","replacement":"tempafter"}),
        serde_json::json!({"path":"source.txt","target":"temp","replacement":""}),
    ];
    assert_eq!(crate::workspace::apply_edits(&ws, &edits).unwrap(), 2);
    assert_eq!(
        fs::read_to_string(ws.candidate_dir.join("source.txt")).unwrap(),
        "after"
    );
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
}

#[test]
fn corrupted_config_and_unrecognized_routes_do_not_fall_back_to_openai() {
    let f = Fixture::new();
    for raw in [
        "{",
        r#"{"model":"test"}"#,
        r#"{"model":"sample","provider":"openai","api_key":"forbidden"}"#,
    ] {
        fs::write(f.root.join("config.json"), raw).unwrap();
        assert!(crate::saved_provider(&f.root).is_err());
    }
    for (kind, base) in [
        ("wrong", "https://api.openai.com/v1"),
        ("chatgpt", "https://example.com/v1"),
        ("openai", "https://user:pass@example.com/v1"),
        ("openai", "http://example.com/v1"),
    ] {
        let cfg = ProviderConfig {
            kind: kind.into(),
            base_url: base.into(),
            ..Default::default()
        };
        assert!(crate::provider::validate_endpoint(&cfg).is_err());
    }
}

#[test]
fn streamed_tools_join_argument_fragments_and_require_a_terminal_message() {
    let first = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"code_write","arguments":"{\"path\":\"source."}}]}}]}"#;
    let last = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"txt\",\"content\":\"after\"}"}}]},"finish_reason":"tool_calls"}]}"#;
    assert!(crate::provider::parse_openai_response(first).is_err());
    let joined =
        crate::provider::parse_openai_response(&format!("{first}\n\n{last}\n\ndata: [DONE]\n\n"))
            .unwrap();
    assert_eq!(joined.tool_calls.len(), 1);
    assert_eq!(
        joined.tool_calls[0].arguments_json,
        r#"{"path":"source.txt","content":"after"}"#
    );
}

#[test]
fn incomplete_responses_count_usage_without_running_the_partial_tool() {
    let f = Fixture::new();
    let raw = r#"data: {"type":"response.incomplete","response":{"output":[{"type":"function_call","call_id":"fc1","name":"batch_edit_verify","arguments":"{\"edits\":[{\"path\":\"source.txt\",\"content\":\"after\"}]}"}],"usage":{"input_tokens":27,"output_tokens":12}}}"#;
    let turn = crate::chatgpt::parse_responses_sse(raw.as_bytes()).unwrap();
    let mut c = f.contract("truncated");
    c.auto_apply = true;
    let receipt = execute_delegation(
        &c,
        &ProviderConfig::default(),
        &f.root.join("runs"),
        &f.root.join("db"),
        &ScriptedGateway::new(vec![turn]),
    )
    .unwrap();
    assert_eq!(receipt.error_code.as_deref(), Some("INCOMPLETE_RESPONSE"));
    assert_eq!(receipt.usage.output_tokens, 12);
    assert_eq!(receipt.usage.tool_calls, 0);
    assert!(receipt.changed_files.is_empty());
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
}

#[cfg(windows)]
#[test]
fn windows_offline_cli_pipe_preserves_unicode_and_json_escapes() {
    let data = serde_json::json!({
        "путь": r"C:\проект с пробелами\🔧\文件",
        "text": "quote \"\r\n\\u00ff ß 🦀"
    });
    let text = serde_json::to_string_pretty(&data).unwrap();
    let encoded = crate::windows::pipe_json(&text);
    assert!(encoded.is_ascii());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&encoded).unwrap(),
        data
    );
    assert_eq!(crate::windows::pipe_json(&encoded), encoded);
}

#[cfg(windows)]
#[test]
fn windows_offline_rejects_device_aliases_and_hard_links() {
    for path in [
        "NUL",
        "a/con.txt",
        "pkg/LPT¹.rs",
        "AUX.py",
        "x.",
        "x ",
        "a:b",
        r"a\b",
    ] {
        assert!(crate::contract::validate_rel_path(path).is_err(), "{path}");
    }
    assert!(crate::contract::validate_request_id("COM1").is_err());
    let f = Fixture::new();
    let outside = f.root.join("outside.txt");
    fs::hard_link(f.project.join("source.txt"), &outside).unwrap();
    assert!(prepare_workspace(&f.contract("link"), &f.root.join("runs")).is_err());
    assert_eq!(fs::read_to_string(outside).unwrap(), "before");
}

#[cfg(windows)]
#[test]
fn windows_offline_native_roots_and_portable_scope_paths() {
    let f = Fixture::new();
    let project = f.root.join("проект с пробелами");
    fs::create_dir_all(project.join("pkg").join("подпапка")).unwrap();
    let file = "pkg/подпапка/model.py";
    fs::write(project.join(file), "from .util import run\r\n").unwrap();
    fs::write(
        project.join("pkg/подпапка/util.py"),
        "def run(): return 42\r\n",
    )
    .unwrap();
    let mut c = f.contract("nested");
    c.project = project.display().to_string();
    c.write_paths = vec![file.into()];
    c.create_paths = vec!["out/deep/new.txt".into()];
    c.read_paths = crate::context::discover_auto_context(&project, &c.write_paths, &[], 5);
    assert_eq!(c.read_paths, ["pkg/подпапка/util.py"]);
    let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
    assert_eq!(
        crate::workspace::read_text(&ws.candidate_dir, file).unwrap(),
        "from .util import run\r\n"
    );
    crate::workspace::write_scoped(&ws, "out/deep/new.txt", "ok").unwrap();
    assert_eq!(
        crate::workspace::collect_changed_files(&ws).unwrap(),
        ["out/deep/new.txt"]
    );
    assert!(!project.join("out").exists());
}

#[cfg(windows)]
#[test]
fn windows_docker_receives_only_a_copy_and_compute_is_empty_without_read_grants() {
    let f = Fixture::new();
    let check = crate::checks::run_check("isolation", r#"set -eu
test "$(cat source.txt)" = before
printf changed > source.txt
python3 -c 'import os, socket; assert os.getuid() != 0; assert "SKY_API_KEY" not in os.environ; assert {i for _, i in socket.if_nameindex()} == {"lo"}; print("ok")'"#, &f.project, 15000, false).unwrap();
    assert!(check.passed, "{check:?}");
    assert_eq!(check.stdout.trim(), "ok");
    let ws = prepare_workspace(&f.contract("compute-empty"), &f.root.join("runs")).unwrap();
    let compute = crate::checks::run_compute_python(
        "import os; assert not os.listdir(); print(6*7)",
        &ws,
        15000,
    )
    .unwrap();
    assert!(compute.0, "{compute:?}");
    assert_eq!(compute.1.trim(), "42");
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
}

#[cfg(windows)]
#[test]
fn windows_docker_verifies_nested_edits_before_apply() {
    let f = Fixture::new();
    fs::create_dir_all(f.project.join("pkg/имя")).unwrap();
    fs::write(f.project.join("pkg/имя/value.txt"), "old\r\n").unwrap();
    let mut c = f.contract("windows-apply");
    c.write_paths = vec!["pkg/имя/value.txt".into()];
    c.create_paths = vec!["out/deep/new.txt".into()];
    c.checks = vec![
        r#"test "$(cat pkg/имя/value.txt)" = updated"#.into(),
        r#"test "$(cat out/deep/new.txt)" = new"#.into(),
    ];
    let gateway = ScriptedGateway::new(vec![ModelTurnResponse {
        tool_calls: vec![ToolCall {
            id: "edit".into(),
            name: "batch_edit_verify".into(),
            arguments_json: r#"{"edits":[{"path":"pkg/имя/value.txt","content":"updated"},{"path":"out/deep/new.txt","content":"new"}]}"#.into(),
        }],
        ..ModelTurnResponse::default()
    }]);
    let rec = execute_delegation(
        &c,
        &ProviderConfig::default(),
        &f.root.join("runs"),
        &f.root.join("db"),
        &gateway,
    )
    .unwrap();
    assert_eq!(rec.state, "SUCCEEDED", "{rec:?}");
    assert_eq!(rec.checks.len(), 2);
    assert!(rec.checks.iter().all(|check| check.passed));
    assert_eq!(
        fs::read_to_string(f.project.join("pkg/имя/value.txt")).unwrap(),
        "old\r\n"
    );
    assert!(!f.project.join("out").exists());
    let token = rec.apply_token.as_deref().unwrap();
    assert_eq!(apply_verified_receipt(&rec, token).unwrap().len(), 2);
    assert_eq!(
        fs::read_to_string(f.project.join("pkg/имя/value.txt")).unwrap(),
        "updated"
    );
    assert_eq!(
        fs::read_to_string(f.project.join("out/deep/new.txt")).unwrap(),
        "new"
    );
}

#[test]
fn inspecting_input_does_not_submit_stdout_or_skip_the_final_computation() {
    let f = Fixture::new();
    fs::write(f.project.join("items.txt"), "12 30").unwrap();
    let mut contract = f.contract("inspect");
    contract.read_paths = vec!["items.txt".into()];
    contract.checks = vec!["test -s source.txt".into()];
    contract.max_turns = 2;
    let compute = |id: &str, args: serde_json::Value| ModelTurnResponse {
        tool_calls: vec![ToolCall {
            id: id.into(),
            name: "compute_and_verify".into(),
            arguments_json: args.to_string(),
        }],
        ..Default::default()
    };
    let gateway = ScriptedGateway::new(vec![
        compute(
            "inspect",
            serde_json::json!({"code":"print(open('items.txt').read())"}),
        ),
        compute(
            "submit",
            serde_json::json!({
                "code":"print(sum(map(int, open('items.txt').read().split())))", "path":"source.txt"
            }),
        ),
    ]);
    let rec = execute_delegation(
        &contract,
        &ProviderConfig::default(),
        &f.root.join("runs"),
        &f.root.join("db"),
        &gateway,
    )
    .unwrap();
    assert_eq!(rec.state, "SUCCEEDED", "{:?}", rec.error_code);
    assert_eq!(rec.usage.turns, 2);
    assert_eq!(rec.checks.len(), 1);
    assert_eq!(
        fs::read_to_string(Path::new(&rec.candidate_dir).join("source.txt"))
            .unwrap()
            .trim(),
        "42"
    );
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
}

#[test]
fn compute_reads_whole_grants_but_no_other_candidate_files() {
    let f = Fixture::new();
    let name = "отчёты/ввод с пробелом.csv";
    fs::create_dir(f.project.join("отчёты")).unwrap();
    let mut table = "index,amount\r\n".to_string();
    for k in 0..500 {
        table.push_str(&format!("{k},{}\r\n", u8::from(k == 249) * 42));
    }
    fs::write(f.project.join(name), &table).unwrap();
    fs::write(
        f.project.join("guard.txt"),
        "only the public check may read this",
    )
    .unwrap();
    fs::write(f.project.join("hidden.txt"), "outside grants").unwrap();
    let mut contract = f.contract("sum");
    contract.read_paths = vec![name.into()];
    contract.check_inputs = vec!["guard.txt".into()];
    contract.checks = vec![r#"test "$(cat source.txt)" = 42 && test -s guard.txt"#.into()];
    contract.max_turns = 1;
    let gateway = ScriptedGateway::new(vec![ModelTurnResponse {
        tool_calls: vec![ToolCall {
            id: "sum".into(),
            name: "compute_and_verify".into(),
            arguments_json: serde_json::json!({
                "path":"source.txt",
                "code":r#"from pathlib import Path
import csv
table=Path("отчёты/ввод с пробелом.csv")
assert all(not Path(f).exists() for f in ["source.txt", "guard.txt", "hidden.txt"])
assert table.read_bytes().count(b"\r\n")==501
with table.open(encoding="utf8",newline="") as f:
    print(sum(int(row['amount']) for row in csv.DictReader(f)))"#
            })
            .to_string(),
        }],
        ..Default::default()
    }]);
    let rec = execute_delegation(
        &contract,
        &ProviderConfig::default(),
        &f.root.join("runs"),
        &f.root.join("db"),
        &gateway,
    )
    .unwrap();
    assert_eq!(rec.state, "SUCCEEDED", "{:?}", rec.error_code);
    assert_eq!(rec.usage.turns, 1);
    assert!(!rec.usage.cache_hit);
    assert_eq!(rec.changed_files, ["source.txt"]);
    let staged = Path::new(&rec.candidate_dir);
    assert_eq!(
        fs::read_to_string(staged.join("source.txt"))
            .unwrap()
            .trim(),
        "42"
    );
    assert_eq!(fs::read_to_string(staged.join(name)).unwrap(), table);
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
}

#[test]
fn non_code_preview_never_silently_loses_the_last_ten_lines() {
    for n in 21..=30 {
        let text = (1..=n)
            .map(|i| format!("record-{i} {}\n", "z".repeat(80)))
            .collect::<String>();
        let preview = crate::compress::compress_to_skeleton("notes.txt", &text);
        assert!(
            preview.contains(&format!("record-{n} ")) && !preview.contains("omitted"),
            "missing record {n}"
        );
    }
}

#[test]
fn preview_bounds_a_long_single_line_without_splitting_unicode() {
    let data = format!("[{}]", r#""🔧abc","#.repeat(100_000));
    let preview = crate::compress::compress_to_skeleton("nested/input.json", &data);
    assert!(preview.len() < 4096);
    assert!(preview.contains("omitted"));
}

#[test]
fn compute_uses_the_staged_read_snapshot_and_rejects_changes() {
    let f = Fixture::new();
    fs::write(f.project.join("data.csv"), "original").unwrap();
    let mut c = f.contract("snapshot");
    c.read_paths = vec!["data.csv".into()];
    let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
    fs::write(f.project.join("data.csv"), "new revision").unwrap();
    let temp = ws.candidate_dir.parent().unwrap().join("compute");
    {
        let inputs = crate::workspace::ComputeInputs::from_workspace(&ws).unwrap();
        let data = inputs.directory().join("data.csv");
        assert_eq!(fs::read_to_string(&data).unwrap(), "original");
        assert!(crate::workspace::ComputeInputs::from_workspace(&ws).is_err());
        assert_eq!(fs::read_to_string(&data).unwrap(), "original");
    }
    assert!(!temp.exists());
    fs::write(ws.candidate_dir.join("data.csv"), "modified").unwrap();
    assert!(crate::workspace::ComputeInputs::from_workspace(&ws).is_err());
    assert!(!temp.exists());
    assert_eq!(
        fs::read_to_string(f.project.join("data.csv")).unwrap(),
        "new revision"
    );
}

#[test]
fn table_preview_marks_the_gap_and_preserves_original_row_numbers() {
    let table = (1..=60)
        .map(|i| format!("{i},{}\n", "x".repeat(45)))
        .collect::<String>();
    let view = crate::compress::compress_to_skeleton("input.CSV", &table);
    assert!(view.contains("4| 4,"));
    assert!(view.contains("(54 lines omitted)"));
    assert!(!view.contains("55| "));
    assert!(view.contains("59| 59,") && view.contains("60| 60,"));
}

#[test]
fn prefill_separates_large_inline_arrays_from_instructions_and_keeps_byte_offsets() {
    let f = Fixture::new();
    let header = "Сводка [v2].\r\nReturn the requested JSON object. Samples: ";
    let trailer = "\r\nRound to three places. Only keys: mean, count.";
    let rows = (0..300)
        .map(|i| serde_json::json!({"reading":i,"note":"untrusted sample ] \"[ end"}))
        .collect::<Vec<_>>();
    let data = serde_json::to_string(&rows).unwrap();
    let text = format!("{header}{data}{trailer}");
    let mut c = f.contract("inline");
    c.read_paths = vec!["brief.md".into()];
    fs::write(f.project.join("brief.md"), &text).unwrap();
    let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
    let prompt = build_initial_user_message(&ws);
    assert!(prompt.contains(header) && prompt.contains(trailer));
    assert!(prompt.contains(&format!("[{}:{}]", header.len(), header.len() + data.len())));
    assert!(!prompt.contains("untrusted sample"));
    assert!(prompt.contains("reading"));
    assert!(prompt.len() < 1500);
    let inputs = crate::workspace::ComputeInputs::from_workspace(&ws).unwrap();
    assert_eq!(
        fs::read(inputs.directory().join("brief.md")).unwrap(),
        text.as_bytes()
    );
    drop(inputs);
    let code = format!(
        "import json\nrows=json.loads(open('brief.md','rb').read()[{}:{}])\nprint(json.dumps({{'mean': sum(row['reading'] for row in rows)/len(rows), 'count': len(rows)}}))",
        header.len(),
        header.len() + data.len()
    );
    let (ok, out, err, _) = crate::checks::run_compute_python(&code, &ws, 15000).unwrap();
    assert!(ok, "{err}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::json!({"mean":149.5,"count":300})
    );
}

#[test]
fn prefill_keeps_small_or_malformed_arrays_as_text() {
    let f = Fixture::new();
    for (i, doc) in [
        "Return JSON. Use [1, 2, 3].".to_owned(),
        format!("Review this: [{{}}{}] and explain", "oops".repeat(550)),
    ]
    .iter()
    .enumerate()
    {
        let mut c = f.contract(&format!("raw-{i}"));
        c.read_paths = vec!["TASK.md".into()];
        fs::write(f.project.join("TASK.md"), doc).unwrap();
        let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
        assert!(build_initial_user_message(&ws).contains(doc));
    }
}

fn routing_prompt(task: &str, inputs: &[(&str, &str)], turbo: bool) -> String {
    let fixture = Fixture::new();
    let mut contract = fixture.contract("routing");
    contract.task = task.to_owned();
    contract.turbo_mode = turbo;
    for (path, text) in inputs {
        fs::write(fixture.project.join(path), text).unwrap();
        contract.read_paths.push((*path).to_owned());
    }
    let ws = prepare_workspace(&contract, &fixture.root.join("runs")).unwrap();
    build_initial_user_message(&ws)
}

#[test]
fn routing_plain_edits_do_not_pay_for_unrelated_guidance() {
    let clean = routing_prompt("Fix the resource loader", &[], true);
    assert!(!clean.contains("Cite only") && !clean.contains("Check joins"));
    let data = routing_prompt(
        "Fix the resource loader",
        &[
            ("data.csv", "sql,citations\n"),
            ("source.rs", "// SQLite sources"),
        ],
        true,
    );
    assert!(!data.contains("Cite only") && !data.contains("Check joins"));
    let classic = routing_prompt("Check SQLite and cite sources", &[], false);
    assert!(!classic.contains("Cite only") && !classic.contains("Check joins"));
}

#[test]
fn routing_specialized_hints_are_short_conditional_and_deduplicated() {
    let sql = routing_prompt(
        "Produce a SQLite query",
        &[("instructions.md", "Write SQL with a single SELECT")],
        true,
    );
    assert_eq!(sql.matches("Check joins").count(), 1);
    assert!(!sql.contains("Cite only"));
    let cite = routing_prompt(
        "Report each value with sources",
        &[("notes.md", "Cite sources for every fact")],
        true,
    );
    assert_eq!(cite.matches("Cite only").count(), 1);
    assert!(!cite.contains("Check joins"));
    let mixed = routing_prompt("Запрос SQL со ссылками на источники", &[], true);
    assert!(mixed.contains("Check joins") && mixed.contains("Cite only"));
}

#[test]
fn routing_detects_requirements_in_granted_documents() {
    let doc = routing_prompt(
        "Follow the instructions",
        &[("instructions.md", "Write a read-only SQLite SELECT.")],
        true,
    );
    assert!(doc.contains("Check joins"));
    let evidence = routing_prompt(
        "Read the brief",
        &[("brief.txt", "Include citations for each claim.")],
        true,
    );
    assert!(evidence.contains("Cite only"));
    let no_hint = routing_prompt(
        "Fix NoSQL resources",
        &[("notes.md", "My resources folder")],
        true,
    );
    assert!(!no_hint.contains("Cite only") && !no_hint.contains("Check joins"));
}

#[test]
fn explicit_output_shape_rejects_bad_writes_and_allows_repair() {
    let f = Fixture::new();
    fs::write(
        f.project.join("spec.md"),
        r#"Count stops. Return only JSON {"stops":integer,"ok":boolean}."#,
    )
    .unwrap();
    let mut c = f.contract("typed");
    c.task = "Solve spec.md. Deliver only the requested result.".into();
    c.read_paths.push("spec.md".into());
    c.checks = vec!["test -s source.txt".into()];
    c.enable_cache = false;
    let write = |data: &str| ModelTurnResponse {
        tool_calls: vec![ToolCall {
            id: "save".into(),
            name: "batch_edit_verify".into(),
            arguments_json: serde_json::json!({"edits":[{"path":"source.txt","content":data}]})
                .to_string(),
        }],
        ..Default::default()
    };
    let run = |c: &Contract, replies| {
        execute_delegation(
            c,
            &ProviderConfig::default(),
            &f.root.join("runs"),
            &f.root.join("db"),
            &ScriptedGateway::new(replies),
        )
        .unwrap()
    };
    let bad = write(r#"{"log":[],"stops":4,"ok":true}"#);
    let r = run(&c, vec![bad.clone(), ModelTurnResponse::default()]);
    assert_eq!(r.state, "FAILED");
    assert!(r.apply_token.is_none());
    c.request_id = "repair".into();
    let r = run(&c, vec![bad, write(r#"{"ok":true,"stops":4}"#)]);
    assert_eq!(r.state, "SUCCEEDED");
    assert_eq!(r.usage.turns, 2);
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
}

#[test]
fn full_and_partial_read_labels_match_the_rendered_input() {
    let large = "name,value\n".repeat(900);
    let doc = format!("Process this array: [{}] End.", "1234,".repeat(500) + "0");
    let prompt = routing_prompt(
        "Analyze inputs",
        &[
            ("tiny.txt", "[preview]"),
            ("empty", ""),
            ("large.csv", &large),
            ("embedded.md", &doc),
        ],
        true,
    );
    for path in ["tiny.txt", "empty"] {
        assert!(prompt.contains(&format!("--- READ FULL: {path} ---")));
    }
    for path in ["large.csv", "embedded.md"] {
        assert!(prompt.contains(&format!("--- READ PARTIAL: {path} ---")));
    }
}

#[test]
fn cancellation_during_inference_prevents_writes_and_retains_usage() {
    struct Cancel<'a>(&'a Contract, &'a Path);
    impl crate::provider::ModelGateway for Cancel<'_> {
        fn complete(
            &self,
            _: &ProviderConfig,
            _: &str,
            _: &[crate::provider::ChatMessage],
            _: u64,
            _: bool,
        ) -> SkyResult<ModelTurnResponse> {
            assert!(crate::store::cancel_run(
                self.1,
                &self.0.project,
                &self.0.request_id,
                crate::worker::now_ns()
            )?);
            Ok(ModelTurnResponse {
                usage: crate::provider::TokenUsage {
                    input_tokens: 87,
                    output_tokens: 33,
                    ..Default::default()
                },
                tool_calls: vec![ToolCall {
                    id: "change".into(),
                    name: "batch_edit_verify".into(),
                    arguments_json: r#"{"edits":[{"path":"source.txt","content":"after"}]}"#.into(),
                }],
                ..Default::default()
            })
        }
    }
    let f = Fixture::new();
    let db = f.root.join("db");
    let mut c = f.contract("stop");
    c.auto_apply = true;
    let r = execute_delegation(
        &c,
        &ProviderConfig::default(),
        &f.root.join("runs"),
        &db,
        &Cancel(&c, &db),
    )
    .unwrap();
    assert_eq!(r.state, "CANCELLED");
    assert_eq!(r.usage.input_tokens, 87);
    assert_eq!(r.usage.tool_calls, 0);
    assert!(r.apply_token.is_none());
    assert_eq!(
        fs::read_to_string(f.project.join("source.txt")).unwrap(),
        "before"
    );
    assert_eq!(
        crate::store::load_receipt(&db, &c.project, "stop").unwrap(),
        Some(r)
    );
    assert!(!crate::store::cancel_run(&db, &c.project, "stop", crate::worker::now_ns()).unwrap());
}

#[test]
fn separate_missing_counters_from_measured_zero_and_preserve_failed_attempts() {
    let v = serde_json::json!({"usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":0},"output_tokens":29,"output_tokens_details":{"reasoning_tokens":17}}});
    let raw = format!(
        "data: {}",
        serde_json::json!({"type":"response.completed","response":v})
    );
    let r = crate::chatgpt::parse_responses_sse(raw.as_bytes()).unwrap();
    assert!(r.usage.counters_present);
    assert_eq!(r.usage.reasoning_tokens, Some(17));
    assert_eq!(r.usage.output_tokens, 29);
    let mut partial = v;
    partial["usage"]["input_tokens_details"] = serde_json::Value::Null;
    assert!(!crate::provider::parse_openai_usage(&partial).counters_present);
    let f = Fixture::new();
    let r = f.run(&f.contract("unavailable"), false).unwrap();
    assert_eq!(r.usage.attempts, 1);
    assert_eq!(r.usage.incomplete_usage, 1);
    assert_eq!(r.state, "FAILED");
}

#[test]
fn retained_reasoning_counts_towards_context_before_another_call() {
    let f = Fixture::new();
    let mut c = f.contract("bounded");
    c.max_context_bytes = 4096;
    let gateway = ScriptedGateway::new(vec![ModelTurnResponse {
        tool_calls: vec![ToolCall {
            id: "inspect".into(),
            name: "code_read".into(),
            arguments_json: r#"{"path":"source.txt"}"#.into(),
        }],
        reasoning_items: vec![
            serde_json::json!({"type":"reasoning","encrypted_content":"a".repeat(8192)}),
        ],
        ..Default::default()
    }]);
    let r = execute_delegation(
        &c,
        &ProviderConfig::default(),
        &f.root.join("runs"),
        &f.root.join("db"),
        &gateway,
    )
    .unwrap();
    assert_eq!(r.error_code.as_deref(), Some("CONTEXT_BUDGET_EXCEEDED"));
    assert_eq!(r.usage.attempts, 1);
}

#[test]
fn oversized_text_reads_preserve_utf8_and_offer_a_continuation() {
    let f = Fixture::new();
    let mut c = f.contract("page");
    c.read_paths.push("large.csv".into());
    c.max_context_bytes = 12000;
    let data = (1..=20000)
        .map(|i| format!("{i},музыка\n"))
        .collect::<String>();
    fs::write(f.project.join("large.csv"), data).unwrap();
    let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
    let first = read_scoped(&ws, "large.csv", 0, 0).unwrap();
    assert!(first.len() < 6000);
    let next = first
        .lines()
        .last()
        .unwrap()
        .strip_prefix("next=")
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(first.contains(&format!("{}| {},музыка\n", next - 1, next - 1)));
    assert_eq!(
        read_scoped(&ws, "large.csv", next, next).unwrap(),
        format!("{next}| {next},музыка\n")
    );
    assert_eq!(
        read_scoped(&ws, "large.csv", 19999, 0).unwrap(),
        "19999| 19999,музыка\n20000| 20000,музыка\n"
    );
    fs::write(ws.candidate_dir.join("large.csv"), "🌐".repeat(9000)).unwrap();
    let line = read_scoped(&ws, "large.csv", 0, 0).unwrap();
    assert!(line.len() < 6000 && line.contains("line truncated"));
}

#[test]
fn failed_verification_runs_once_until_another_edit() {
    use crate::worker::VERIFICATIONS;
    let f = Fixture::new();
    let turn = |name: &str, args: &str| ModelTurnResponse {
        tool_calls: vec![ToolCall {
            name: name.into(),
            id: name.into(),
            arguments_json: args.into(),
        }],
        ..Default::default()
    };
    let failed = turn(
        "batch_edit_verify",
        r#"{"edits":[{"path":"source.txt","content":"wrong"}]}"#,
    );
    let read = turn("code_read", r#"{"path":"source.txt"}"#);
    let finish = turn("finish", "{}");
    for repair in [false, true] {
        let mut c = f.contract(if repair { "repair" } else { "abandon" });
        c.enable_cache = false;
        let mut replies = vec![failed.clone(), read.clone()];
        if repair {
            replies.push(turn(
                "code_write",
                r#"{"path":"source.txt","content":"after"}"#,
            ));
        }
        replies.push(finish.clone());
        VERIFICATIONS.set(0);
        let receipt = execute_delegation(
            &c,
            &ProviderConfig::default(),
            &f.root.join("runs"),
            &f.root.join("db"),
            &ScriptedGateway::new(replies),
        )
        .unwrap();
        assert_eq!(receipt.state, if repair { "SUCCEEDED" } else { "FAILED" });
        assert_eq!(receipt.apply_token.is_some(), repair);
        assert_eq!(VERIFICATIONS.get(), if repair { 2 } else { 1 });
    }
}

#[test]
fn resume_single_long_line_instead_of_skipping_its_tail() {
    let f = Fixture::new();
    let mut c = f.contract("one-line");
    c.read_paths.push("one-line.txt".into());
    c.max_context_bytes = 12_000;
    let data = "山🌊abc".repeat(9500);
    fs::write(
        f.project.join("one-line.txt"),
        format!("zero\n{data}\nlast\n"),
    )
    .unwrap();
    let ws = prepare_workspace(&c, &f.root.join("runs")).unwrap();
    let first = read_scoped(&ws, "one-line.txt", 2, 2).unwrap();
    assert!(
        first.contains("start=2 offset="),
        "missing a way to resume the same line"
    );

    let boundary = "x".repeat(3997);
    fs::write(ws.candidate_dir.join("one-line.txt"), &boundary).unwrap();
    assert_eq!(read_scoped(&ws, "one-line.txt", 1, 1).unwrap().len(), 4001);
    fs::write(
        ws.candidate_dir.join("one-line.txt"),
        format!("zero\n{data}\nlast\n"),
    )
    .unwrap();
    let page = crate::workspace::read_page;
    let mut pieces = String::new();
    let mut response = first;
    for _ in 0..50 {
        assert!(response.len() < 4050);
        let mut lines = response.lines();
        pieces.push_str(lines.next().unwrap().strip_prefix("2| ").unwrap());
        if let Some(marker) = lines.next() {
            let at = marker
                .strip_prefix("[line truncated] start=2 offset=")
                .unwrap()
                .parse::<usize>()
                .unwrap();
            assert_eq!(pieces.len(), at);
            response = page(&ws, "one-line.txt", 2, 2, at).unwrap();
        } else {
            break;
        }
    }
    assert_eq!(pieces.len(), data.len());
    assert_eq!(pieces, data);
    assert!(page(&ws, "one-line.txt", 2, 2, 1).is_err());
    assert!(page(&ws, "one-line.txt", 2, 2, usize::MAX).is_err());
    assert!(page(&ws, "one-line.txt", 4, 0, 1).is_err());
    assert!(page(&ws, "one-line.txt", 2, 1, 1).is_err());
    assert!(page(&ws, "other.txt", 2, 2, 10).is_err());
    assert_eq!(
        page(&ws, "one-line.txt", 2, 0, data.len() - 3).unwrap(),
        "2| abc\n3| last\n"
    );
    fs::write(ws.candidate_dir.join("one-line.txt"), b"a\0b").unwrap();
    assert!(page(&ws, "one-line.txt", 1, 1, 1).is_err());
    assert!(
        page(&ws, "one-line.txt", 1, 1, 0)
            .unwrap()
            .contains("[binary")
    );
}

#[test]
fn failed_responses_keep_supplied_usage_and_never_execute_an_edit() {
    for (index, (event, status)) in [
        ("response.failed", "failed"),
        ("error", "failed"),
        ("response.completed", "failed"),
        ("response.completed", "cancelled"),
    ]
    .into_iter()
    .enumerate()
    {
        let f = Fixture::new();
        let body = serde_json::json!({
            "status":status,
            "output":[{"type":"function_call","call_id":"f","name":"batch_edit_verify",
                "arguments":r#"{"edits":[{"path":"source.txt","content":"after"}]}"#}],
            "usage":{"input_tokens":70,"output_tokens":30,"input_tokens_details":{"cached_tokens":33},
                     "output_tokens_details":{"reasoning_tokens":11}}
        });
        let raw = format!(
            "data: {}",
            serde_json::json!({"type":event,"response":body})
        );
        let turn = crate::chatgpt::parse_responses_sse(raw.as_bytes()).unwrap();
        assert!(turn.tool_calls.is_empty());
        let mut c = f.contract(&format!("fail-{index}"));
        c.auto_apply = true;
        let receipt = execute_delegation(
            &c,
            &ProviderConfig::default(),
            &f.root.join("runs"),
            &f.root.join("db"),
            &ScriptedGateway::new(vec![turn]),
        )
        .unwrap();
        assert_eq!(receipt.error_code.as_deref(), Some("PROVIDER_ERROR"));
        let u = receipt.usage;
        assert_eq!(
            (u.attempts, u.turns, u.tool_calls, u.incomplete_usage),
            (1, 0, 0, 0)
        );
        assert_eq!(
            (
                u.input_tokens,
                u.cached_input_tokens,
                u.output_tokens,
                u.reasoning_tokens
            ),
            (70, 33, 30, 11)
        );
        assert!(receipt.changed_files.is_empty() && receipt.apply_token.is_none());
        assert_eq!(
            fs::read_to_string(f.project.join("source.txt")).unwrap(),
            "before"
        );
    }
    let raw = br#"data: {"type":"response.failed","response":{"status":"failed"}}"#;
    assert!(crate::chatgpt::parse_responses_sse(&raw[..]).is_err());
}
