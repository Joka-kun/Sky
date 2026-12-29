// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{envelope, json, sealed};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicU64;
use std::{fs, path::PathBuf};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Fixture {
    fn open() -> (Self, Tools<'static, 'static>) {
        Self::open_in(&std::env::temp_dir().canonicalize().unwrap())
    }
    fn open_in(parent: &std::path::Path) -> (Self, Tools<'static, 'static>) {
        Self::with_source(parent, b"value = 0\n")
    }
    fn with_source(parent: &std::path::Path, value: &[u8]) -> (Self, Tools<'static, 'static>) {
        Self::with_named_source(parent, "value.py", value)
    }
    fn with_named_source(
        parent: &std::path::Path,
        name: &str,
        value: &[u8],
    ) -> (Self, Tools<'static, 'static>) {
        Self::with_check(parent, name, value, "pass")
    }
    fn with_check(
        parent: &std::path::Path,
        name: &str,
        value: &[u8],
        check: &str,
    ) -> (Self, Tools<'static, 'static>) {
        let root = parent.join(format!(
            "sky-request-deadline-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let fixture = Self(root);
        let project = fixture.0.join("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join(name), value).unwrap();
        let draft = sealed::parse_draft(&r#"{
                "schema_version":2,"task_id":"request-deadline","goal":"Set value to 7.",
                "inputs":["value.py"],"scope":{"write":["value.py"]},"commands":["run_qa"],"checks":["qa"],
                "context":{"summary":"Offline deadline regression."},
                "requirements":[{"source":"user","text":"Set value to 7.","checks":["qa"]}],
                "budgets":{"model_calls":8,"tool_calls":40,"seconds":120,"context_chars":128000}
            }"#.replace("value.py", name)).unwrap();
        let policy = sealed::parse_policy(&r#"{
                "read":["value.py"],"write":["value.py"],
                "commands":[{"id":"run_qa","argv":["python3","-I","-B","-c","pass"],"cwd":".","timeout":40}],
                "checks":[{"id":"qa","argv":["python3","-I","-B","-c","CHECK_BODY"],"cwd":".","timeout":40}],
                "budgets":{"model_calls":8,"tool_calls":40,"seconds":120,"context_chars":128000}
            }"#.replace("value.py", name).replace("CHECK_BODY", check)).unwrap();
        let contract = json::stringify(&envelope::seal(&project, &draft, &policy).unwrap());
        let prepared =
            Prepared::open(&project, &contract, &policy, &fixture.0.join("run")).unwrap();
        let tools = Tools::open(prepared, &fixture.0.join("session")).unwrap();
        (fixture, tools)
    }
}

fn resume_with_frames(
    tools: &mut Tools,
    budget: Duration,
    frames: Vec<String>,
) -> (crate::model_loop::Outcome, Vec<JsonValue>) {
    use crate::{
        model_client::{Client, Config},
        model_loop::{Limits, run_resume},
        model_resume_checkpoint::Session as Resume,
    };
    use std::{
        io::{Read as _, Write as _},
        net::TcpListener,
        time::Instant,
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected = frames.len();
    let gateway = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for frame in frames {
            let (mut sock, _) = listener.accept().unwrap();
            let response = format!("data: {frame}\n\ndata: [DONE]\n\n");
            let mut request = Vec::new();
            let mut one = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                sock.read_exact(&mut one).unwrap();
                request.push(one[0]);
            }
            let headers = std::str::from_utf8(&request).unwrap();
            let len: usize = headers
                .lines()
                .find_map(|s| s.strip_prefix("Content-Length: "))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut wire = vec![0; len];
            sock.read_exact(&mut wire).unwrap();
            requests.push(json::parse(std::str::from_utf8(&wire).unwrap()).unwrap());
            write!(sock,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{}",response.len(),response).unwrap();
        }
        requests
    });
    let config=Config::parse(&format!(r#"{{"base_url":"http://127.0.0.1:{port}/v1","model":"fixture","api_key_env":"FIXTURE","max_output_tokens":400}}"#)).unwrap();
    let client = Client::with_credential(config, "only-fixture-secret-no-network".into()).unwrap();
    let cancel = AtomicBool::new(false);
    let deadline = Instant::now() + budget;
    let nonce = [1; 32];
    let mut session = Resume::open(
        tools,
        Limits {
            max_turns: 5,
            max_tool_calls: 15,
            max_context_bytes: 128000,
        },
        nonce,
        deadline,
        &cancel,
    )
    .unwrap();
    let mut msgs = JsonValue::Array(vec![]);
    if let JsonValue::Array(xs) = &mut msgs {
        xs.push(json::parse(r#"{"role":"user","content":"read the selected file"}"#).unwrap());
    }
    let result = run_resume(&client, msgs, &mut session, nonce, deadline, &cancel);
    assert_eq!(result.turns.len(), expected, "{:?}", result.error);
    (result, gateway.join().unwrap())
}

#[test]
fn resume_loop_allows_correction_after_denied_read() {
    let (_f, mut tools) = Fixture::open();
    let frames = vec![
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","id":"r","function":{"name":"read","arguments":"{\"path\":\"missing.py\"}"}}]},"finish_reason":"tool_calls"}]}"#.into(),
        r#"{"choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"stop"}]}"#.into(),
    ];
    let (result, _) = resume_with_frames(&mut tools, Duration::from_secs(8), frames);
    assert_eq!(
        result.turns[0].tool_results[0]
            .get("code")
            .and_then(JsonValue::as_str),
        Some("DENIED")
    );
    assert_eq!(result.turns[1].finish_reason.as_deref(), Some("stop"));
}

#[cfg(target_os = "macos")]
#[test]
fn resume_retries_failed_completion_with_wire_only_feedback() {
    let runtime = crate::beta_runtime::testing::Fixture::new();
    let (_f, mut tools) =
        Fixture::with_check(&runtime.runs(), "value.py", b"value = 0\n", "fixture-fail");
    let frames = (1..=4).map(|i| {
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","id":"verify-N","function":{"name":"code_verify","arguments":"{\"complete\":true}"}}]},"finish_reason":"tool_calls"}]}"#
            .replace("verify-N", &format!("verify-{i}"))
    }).collect();
    let (result, requests) = resume_with_frames(&mut tools, Duration::from_secs(35), frames);
    assert_eq!(result.error.as_deref(), Some("NO_VERIFY_PROGRESS"));
    assert!(!json::stringify(&result.messages).contains("sky_notice"));
    for (i, request) in requests.iter().enumerate() {
        let messages = request.get("messages").unwrap().as_array().unwrap();
        assert_eq!(
            messages
                .iter()
                .filter(|m| m.get("role").and_then(JsonValue::as_str) == Some("user"))
                .count(),
            1
        );
        // The fixture exits with 1 and prints nothing. The next request sees
        // the silent-failure hint. Repetition guidance still takes two failures.
        let wire = json::stringify(request);
        assert_eq!(wire.contains("sky_notice"), i >= 1);
        assert_eq!(wire.contains("A check can fail without output"), i >= 1);
        assert_eq!(wire.contains("The same checks failed twice"), i >= 2);
        if i > 0 {
            let previous = requests[i - 1].get("messages").unwrap().as_array().unwrap();
            assert!(messages.starts_with(previous));
        }
    }
}

#[test]
fn code_compute_uses_only_admitted_bytes_and_consumes_one_call() {
    let bytes = b"part,stock\r\nframe,901\r\nwheel,17\r\n";
    let parent = std::env::temp_dir().canonicalize().unwrap();
    let (_fixture, mut tools) = Fixture::with_named_source(&parent, "inventory.csv", bytes);
    let cancel = AtomicBool::new(false);
    let ask = |id: &str, args: &str| {
        format!(r#"{{"id":"{id}","tool":"code_compute","arguments":{args}}}"#)
    };
    let denied = tools.dispatch(
        &ask("deny", r#"{"expr":"len(data)","path":"ungranted.csv"}"#),
        &cancel,
    );
    assert_eq!(
        denied.get("code").and_then(JsonValue::as_str),
        Some("DENIED")
    );
    assert!(denied.get("value").is_none());
    let reply = tools.dispatch(
        &ask(
            "sum",
            r#"{"expr":"sum(map(data,x.stock))","path":"inventory.csv"}"#,
        ),
        &cancel,
    );
    assert_eq!(reply.get("value").and_then(JsonValue::as_u64), Some(918));
    assert_eq!(
        reply.get("sha256").and_then(JsonValue::as_str),
        Some(crate::sha256::hex(bytes).as_str())
    );
    assert!(!tools.has_fresh_read("inventory.csv"));
    let err = tools.dispatch(&ask("bad", r#"{"expr":"1/0"}"#), &cancel);
    assert_eq!(
        err.get("code").and_then(JsonValue::as_str),
        Some("INVALID_ARGUMENTS")
    );
    let repaired = tools.dispatch(&ask("good", r#"{"expr":"1+1"}"#), &cancel);
    assert_eq!(repaired.get("value").and_then(JsonValue::as_u64), Some(2));
    assert_eq!(tools.used(), 4);
    assert!(!tools.is_terminal());
}

#[test]
fn ranked_choices_keep_the_source_receipt_and_apply_all_ties() {
    let parent = std::env::temp_dir().canonicalize().unwrap();
    let cancel = AtomicBool::new(false);
    for (bytes, expr, expected) in [
        (
            "sku,dept,units,gain\nQ,e,5,8\nJ,f,5,7\nA,e,5,8\nB,g,11,15\nY,a,12,15\n",
            r#"knapsack(["sku","dept","units","gain"],12,1)"#,
            r#"{"ids":["A","J"],"value":15,"used":11,"remaining":1}"#,
        ),
        (
            "key,s,t,d,a\nB,m,z,12,16\nX,p,z,3,14\nQ,p,t,2,4\nC,t,m,5,8\nA,p,m,1,11\n",
            r#"earliest_path(["key","s","t","d","a"],"p","z",1,1,["X"])"#,
            r#"{"ids":["A","B"],"arrival":16}"#,
        ),
    ] {
        let (_fixture, mut tools) =
            Fixture::with_named_source(&parent, "input.csv", bytes.as_bytes());
        let args = JsonValue::Object(vec![
            ("path".into(), JsonValue::String("input.csv".into())),
            ("expr".into(), JsonValue::String(expr.into())),
        ]);
        let raw = format!(
            r#"{{"id":"rank","tool":"code_compute","arguments":{}}}"#,
            json::stringify(&args)
        );
        let denied = tools.dispatch(&raw.replace("input.csv", "other.csv"), &cancel);
        assert_eq!(
            denied.get("code").and_then(JsonValue::as_str),
            Some("DENIED")
        );
        let reply = tools.dispatch(&raw, &cancel);
        assert_eq!(
            reply.get("value"),
            Some(&json::parse(expected).unwrap()),
            "{reply:?}"
        );
        assert_eq!(
            reply.get("sha256").and_then(JsonValue::as_str),
            Some(crate::sha256::hex(bytes.as_bytes()).as_str())
        );
        let call = crate::stream_turn::ToolCall {
            index: 0,
            name: "code_compute".into(),
            id: "rank".into(),
            arguments: args,
        };
        assert_eq!(
            crate::model_tool_result::project(&call, &reply, &[], 192000).unwrap(),
            reply
        );
        assert_eq!(tools.used(), 2);
        assert!(!tools.has_fresh_read("input.csv"));
        assert!(!tools.is_terminal());
    }
}

#[test]
fn expired_request_blocks_core_mutation_and_packaging() {
    let (_fixture, mut tools) = Fixture::open();
    let cancel = AtomicBool::new(false);
    let read = r#"{"id":"read","tool":"code_read","arguments":{"path":"value.py"}}"#;
    assert_eq!(
        tools.dispatch(read, &cancel).get("ok"),
        Some(&JsonValue::Bool(true))
    );
    tools.set_request_deadline(Deadline::At(Instant::now()));
    let result = tools.dispatch(r#"{"id":"write","tool":"code_write","arguments":{"path":"value.py","content":"value = 7\n"}}"#, &cancel);
    assert_eq!(
        result.get("code").and_then(JsonValue::as_str),
        Some(BUDGET_EXHAUSTED)
    );
    assert_eq!(
        fs::read_to_string(tools.prepared().workspace().join("value.py")).unwrap(),
        "value = 0\n"
    );
    assert!(tools.package().is_err());
}

#[test]
fn packaging_source_drift_preserves_error_and_poisons_session() {
    let (_fixture, mut tools) = Fixture::open();
    fs::write(
        tools.prepared().source_project().join("value.py"),
        b"value = 1\n",
    )
    .unwrap();
    let expected = tools.prepared().verify().unwrap_err();

    assert_eq!(tools.package().err().as_deref(), Some(expected.as_str()));
    assert!(tools.poisoned);
    assert!(tools.session.gate.is_terminal());
}

#[test]
fn a_later_request_can_replace_its_bound_without_extending_the_session() {
    let (_fixture, mut tools) = Fixture::open();
    let session = tools.deadline();
    tools.set_request_deadline(Deadline::At(Instant::now()));
    tools.set_request_deadline(Deadline::Unlimited);
    assert_eq!(tools.execution_deadline(), session);
    tools.set_request_deadline(Deadline::At(Instant::now() + Duration::from_secs(300)));
    assert_eq!(tools.execution_deadline(), session);
    tools.set_request_deadline(Deadline::At(Instant::now() + Duration::from_secs(10)));
    assert!(tools.execution_deadline() < session);
}

#[cfg(target_os = "macos")]
#[test]
fn quick_python_check_runs_with_less_than_the_policy_timeout_remaining() {
    let runtime = crate::beta_runtime::testing::Fixture::new();
    let (_fixture, mut tools) = Fixture::open_in(&runtime.runs());
    let cancel = AtomicBool::new(false);
    tools.set_request_deadline(Deadline::At(Instant::now() + Duration::from_secs(26)));
    let result = tools.dispatch(
        r#"{"id":"verify","tool":"code_verify","arguments":{}}"#,
        &cancel,
    );
    assert_eq!(
        result.get("ok"),
        Some(&JsonValue::Bool(true)),
        "{}",
        json::stringify(&result)
    );
}

#[test]
fn exact_read_and_search_report_non_utf8_while_directory_search_counts_it() {
    let (_fixture, mut tools) = Fixture::with_source(
        &std::env::temp_dir().canonicalize().unwrap(),
        b"marker\ncaf\xe9\n",
    );
    let cancel = AtomicBool::new(false);
    for request in [
        r#"{"id":"read","tool":"code_read","arguments":{"path":"value.py"}}"#,
        r#"{"id":"search","tool":"code_search","arguments":{"query":"marker","path":"./value.py"}}"#,
    ] {
        let result = tools.dispatch(request, &cancel);
        assert_eq!(
            result.get("code").and_then(JsonValue::as_str),
            Some("INVALID_UTF8")
        );
        assert!(result.get("text").is_none());
    }
    let result = tools.dispatch(
        r#"{"id":"dir","tool":"code_search","arguments":{"query":"marker","path":"."}}"#,
        &cancel,
    );
    assert_eq!(result.get("ok").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(
        result.get("skipped_non_utf8").and_then(JsonValue::as_u64),
        Some(1)
    );
}

#[test]
fn read_past_eof_reports_line_count_and_invalidates_read_receipt() {
    let (_fixture, mut tools) = Fixture::open();
    let cancel = AtomicBool::new(false);
    let read = tools.dispatch(
        r#"{"id":"before","tool":"code_read","arguments":{"path":"value.py"}}"#,
        &cancel,
    );
    assert_eq!(read.get("ok").and_then(JsonValue::as_bool), Some(true));

    let bad_read = tools.dispatch(
        r#"{"id":"range","tool":"code_read","arguments":{"path":"value.py","start":200}}"#,
        &cancel,
    );
    assert_eq!(
        bad_read.get("code").and_then(JsonValue::as_str),
        Some("INVALID_ARGUMENTS")
    );
    assert_eq!(
        bad_read.get("message").and_then(JsonValue::as_str),
        Some(crate::tool_text::eof_message(1).as_str()),
    );
    assert!(bad_read.get("text").is_none());

    let edit = tools.dispatch(
            r#"{"id":"edit","tool":"code_change","arguments":{"path":"value.py","action":"replace","old":"value = 0","new":"value = 7"}}"#,
            &cancel,
        );
    assert_eq!(
        edit.get("code").and_then(JsonValue::as_str),
        Some("STALE_READ")
    );
}

#[test]
fn code_run_rejects_workspace_drift_even_when_the_command_fails() {
    let args = json::parse(r#"{"id":"run_qa"}"#).unwrap();
    for command_succeeded in [true, false] {
        let (_fixture, mut tools) = Fixture::open();
        let cancel = AtomicBool::new(false);
        let response = tools.dispatch_code_run_with("run", &args, &cancel, |_, paths, _, _| {
            fs::write(paths.workspace.join("value.py"), b"value = 1\n").unwrap();
            if command_succeeded {
                Ok(crate::command::CommandReceipt {
                    exit_code: Some(0),
                    timed_out: false,
                    wall_seconds: 0.0,
                    stdout: String::new(),
                    stderr: String::new(),
                    output_truncated: false,
                })
            } else {
                Err(crate::command::COMMAND_FAILED.into())
            }
        });
        assert_eq!(
            response.get("code").and_then(JsonValue::as_str),
            Some(INTEGRITY_ERROR)
        );
        assert!(tools.poisoned);
        assert!(tools.session.gate.is_terminal());
    }
}
