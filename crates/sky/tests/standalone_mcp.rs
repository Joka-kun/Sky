// SPDX-License-Identifier: MPL-2.0
//! Exercise a fixed policy and a real worker without an installed sky.py.
#![cfg(all(unix, feature = "study-fused-verify"))]

use sky::json::{self, JsonValue};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_sky-rs");
const CHECK: &str =
    r#"python3 -I -B -c "from pathlib import Path; assert Path('answer.md').read_text() == 'OK'""#;

struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn install(base: &Path) {
    let output = Command::new(BIN)
        .env("SKY_TELEMETRY", "off")
        .args(["install", "--prefix"])
        .arg(base)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn cli(base: &Path, command: &str, args: &[&str]) -> JsonValue {
    let output = Command::new(base.join("bin/sky-rs"))
        .arg(command)
        .arg("--base")
        .arg(base)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{command}: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    json::parse(std::str::from_utf8(&output.stdout).unwrap()).unwrap()
}

fn answer_turn(mut stream: TcpStream, turn: usize) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut input = BufReader::new(&stream);
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(input.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let length = length.unwrap();
    assert!(length < 256_000);
    let mut body = vec![0; length];
    input.read_exact(&mut body).unwrap();
    let request = json::parse(std::str::from_utf8(&body).unwrap()).unwrap();
    let tools = request.get("tools").unwrap().as_array().unwrap();
    let names: Vec<_> = tools
        .iter()
        .filter_map(|tool| tool.get("function")?.get("name")?.as_str())
        .collect();
    let (name, arguments) = if turn == 0 {
        let write = if names.contains(&"write") {
            "write"
        } else {
            "code_write"
        };
        (write, r#"{"path":"answer.md","content":"OK"}"#)
    } else {
        ("code_verify", r#"{"complete":true}"#)
    };
    assert!(names.contains(&name));
    let quoted_args = json::stringify(&JsonValue::String(arguments.into()));
    let call = format!(
        r#"{{"index":0,"id":"t{turn}","type":"function","function":{{"name":"{name}","arguments":{quoted_args}}}}}"#
    );
    let frame = format!(
        r#"{{"choices":[{{"index":0,"delta":{{"role":"assistant","tool_calls":[{call}]}},"finish_reason":"tool_calls"}}]}}"#
    );
    let frame = if turn == 2 {
        r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":"Done."},"finish_reason":"stop"}]}"#.to_owned()
    } else {
        frame
    };
    let usage = r#"{"choices":[],"usage":{"prompt_tokens":40,"completion_tokens":12}}"#;
    let sse = format!("data: {frame}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}", sse.len()).unwrap();
}

fn two_create_turn(mut stream: TcpStream, turn: usize) {
    // macOS can inherit the listener's nonblocking mode. Wait for the HTTP
    // headers with the timeout below even when accept wins the race.
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut input = BufReader::new(&stream);
    let mut length = None;
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(input.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let length = length.unwrap();
    assert!(length < 256_000);
    let mut body = vec![0; length];
    input.read_exact(&mut body).unwrap();
    let request = json::parse(std::str::from_utf8(&body).unwrap()).unwrap();
    let tools = request.get("tools").unwrap().as_array().unwrap();
    let names: Vec<_> = tools
        .iter()
        .filter_map(|tool| tool.get("function")?.get("name")?.as_str())
        .collect();
    let frame = if turn == 0 {
        let write = if names.contains(&"write") {
            "write"
        } else {
            "code_write"
        };
        assert!(names.contains(&write));
        let calls: Vec<String> = [("a.txt", "A"), ("b.txt", "B")]
            .into_iter()
            .enumerate()
            .map(|(index, (path, content))| {
                let arguments = format!(r#"{{"path":"{path}","content":"{content}"}}"#);
                let quoted = json::stringify(&JsonValue::String(arguments));
                format!(
                    r#"{{"index":{index},"id":"w{index}","type":"function","function":{{"name":"{write}","arguments":{quoted}}}}}"#
                )
            })
            .collect();
        format!(
            r#"{{"choices":[{{"index":0,"delta":{{"role":"assistant","tool_calls":[{}]}},"finish_reason":"tool_calls"}}]}}"#,
            calls.join(",")
        )
    } else {
        assert!(names.contains(&"code_verify"));
        let quoted = json::stringify(&JsonValue::String(r#"{"complete":true}"#.into()));
        format!(
            r#"{{"choices":[{{"index":0,"delta":{{"role":"assistant","tool_calls":[{{"index":0,"id":"v0","type":"function","function":{{"name":"code_verify","arguments":{quoted}}}}}]}},"finish_reason":"tool_calls"}}]}}"#
        )
    };
    let usage = r#"{"choices":[],"usage":{"prompt_tokens":40,"completion_tokens":12}}"#;
    let sse = format!("data: {frame}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
        sse.len()
    )
    .unwrap();
}

fn fixed_call(entry: &JsonValue, name: &str, arguments: &str) -> (JsonValue, String) {
    let args = entry.get("args").unwrap().as_array().unwrap();
    let mut child = Command::new(entry.get("command").unwrap().as_str().unwrap())
        .args(args.iter().map(|arg| arg.as_str().unwrap()))
        .env("SKY_API_KEY", "synthetic-fixture-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(
        input,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
    )
    .unwrap();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#).unwrap();
    drop(input);
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let line = std::str::from_utf8(&result.stdout)
        .unwrap()
        .lines()
        .last()
        .unwrap();
    let reply = json::parse(line).unwrap();
    let result = reply.get("result").unwrap().clone();
    (result, line.to_string())
}

fn delegate_raw(entry: &JsonValue, id: &str) -> (JsonValue, String) {
    fixed_call(
        entry,
        "sky_run",
        &format!(r#"{{"request_id":"{id}","task":"Create answer.md containing OK"}}"#),
    )
}

fn delegate(entry: &JsonValue, id: &str) -> JsonValue {
    parsed_receipt(delegate_raw(entry, id))
}

fn parsed_receipt((result, line): (JsonValue, String)) -> JsonValue {
    assert_eq!(
        result.get("isError").unwrap().as_bool(),
        Some(false),
        "{}",
        line
    );
    let text = &result.get("content").unwrap().as_array().unwrap()[0];
    json::parse(text.get("text").unwrap().as_str().unwrap()).unwrap()
}

#[test]
#[cfg(target_os = "macos")]
fn submitted_job_with_nested_input_survives_eof_after_ack() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Project(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("sky-submit-{nonce}-{}", std::process::id())),
    );
    let project = root.0.join("project");
    let base = root.0.join("install");
    fs::create_dir_all(project.join("docs/nested")).unwrap();
    fs::write(project.join("docs/nested/spec.md"), "Write OK").unwrap();
    install(&base);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    cli(
        &base,
        "setup",
        &[
            "--model",
            "fixture",
            "--base-url",
            &url,
            "--engine",
            "native",
        ],
    );
    let reg = cli(
        &base,
        "agent-init",
        &[
            "--project",
            project.to_str().unwrap(),
            "--engine",
            "native",
            "--scoped",
            "--check-input",
            "docs/nested/spec.md",
            "--create",
            "answer.md",
            "--check",
            CHECK,
        ],
    );
    let connection = cli(
        &base,
        "connect",
        &[
            "--policy",
            reg.get("policy").unwrap().as_str().unwrap(),
            "--policy-sha256",
            reg.get("policy_sha256").unwrap().as_str().unwrap(),
        ],
    );
    let entry = connection.get("mcp").unwrap();
    let mut child = Command::new(entry.get("command").unwrap().as_str().unwrap())
        .args(
            entry
                .get("args")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap()),
        )
        .env("SKY_API_KEY", "synthetic-fixture-token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    writeln!(
        input,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
    )
    .unwrap();
    output.next().unwrap().unwrap();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"sky_submit","arguments":{{"request_id":"detach","task":"Write OK to answer.md"}}}}}}"#).unwrap();
    let ack = output.next().unwrap().unwrap();
    drop(input);
    let reply = json::parse(&ack).unwrap();
    let submitted = parsed_receipt((reply.get("result").unwrap().clone(), ack));
    assert_eq!(
        submitted.get("state").and_then(JsonValue::as_str),
        Some("RUNNING")
    );
    // Closing stdin only queues EOF. Wait for the first server to release
    // its exclusive policy lock before starting another one. Keep the
    // provider blocked meanwhile to prove the worker really detaches.
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "submit server exited with {status}");
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "submit server did not exit while the worker awaited the provider"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let model = thread::spawn(move || {
        for turn in 0..2 {
            answer_turn(listener.accept().unwrap().0, turn);
        }
    });
    let started = Instant::now();
    loop {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "job failed to finish after EOF"
        );
        let status = parsed_receipt(fixed_call(
            entry,
            "sky_status",
            r#"{"request_id":"detach"}"#,
        ));
        match status.get("state").and_then(JsonValue::as_str) {
            Some("SUCCEEDED") => break,
            Some("RUNNING") => thread::sleep(Duration::from_millis(75)),
            _ => panic!("unexpected terminal status: {status:?}"),
        }
    }
    model.join().unwrap();
}

#[test]
fn registered_worker_verifies_a_candidate_and_rejects_changed_pins() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("sky-mcp-{nonce}-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = Project(root);
    let project = root.0.join("project");
    let base = root.0.join("install");
    install(&base);
    fs::create_dir(&project).unwrap();
    fs::write(project.join("requirements.md"), "Make answer.md").unwrap();
    fs::create_dir(project.join("build")).unwrap();
    fs::write(project.join("build/rules.md"), "Use OK").unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let engine = if cfg!(target_os = "macos") {
        "native"
    } else {
        "host"
    };
    cli(
        &base,
        "setup",
        &["--model", "fixture", "--base-url", &url, "--engine", engine],
    );
    let mut args: Vec<String> = [
        "--project",
        project.to_str().unwrap(),
        "--engine",
        engine,
        "--scoped",
        "--check-input",
        "requirements.md",
        "--include-build-file",
        "build/rules.md",
        "--check-input",
        "build/rules.md",
        "--create",
        "answer.md",
        "--check",
        CHECK,
        "--return-file",
        "answer.md",
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect();
    for index in 0..1648 {
        let name = format!("fixture-pinned-{index:04}.txt");
        fs::write(project.join(&name), b"x").unwrap();
        args.extend(["--check-input".into(), name]);
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let registration = cli(&base, "agent-init", &args);
    let path = registration.get("policy").unwrap().as_str().unwrap();
    let fixed_policy = json::parse_control(&fs::read_to_string(path).unwrap()).unwrap();
    let pins = fixed_policy.get("check_inputs").unwrap();
    assert_eq!(pins.as_object().unwrap().len(), 1650);
    assert!(json::stringify(pins).len() > 131_072);
    let hash = registration.get("policy_sha256").unwrap().as_str().unwrap();
    let connection = cli(
        &base,
        "connect",
        &["--policy", path, "--policy-sha256", hash],
    );
    assert_eq!(
        connection.get("mcp_stdio").unwrap().as_str(),
        Some("verified")
    );
    assert_eq!(connection.get("model_calls").unwrap().as_u64(), Some(0));
    let entry = connection.get("mcp").unwrap();
    let model = thread::spawn(move || {
        for turn in [0, 1, 0, 1] {
            let (stream, _) = listener.accept().unwrap();
            answer_turn(stream, turn);
        }
        // Refuse further requests; the changed acceptance input must fail before inference.
    });
    let start = Instant::now();
    let reply = delegate(entry, "first");
    let final_record = reply.get("final").unwrap();
    assert_eq!(
        final_record.get("state").unwrap().as_str(),
        Some("SUCCEEDED"),
        "{final_record:?}"
    );
    let receipt = final_record.get("result").unwrap();
    let (status, _) = fixed_call(entry, "sky_status", r#"{"request_id":"first"}"#);
    let status_text = status.get("content").unwrap().as_array().unwrap()[0]
        .get("text")
        .unwrap()
        .as_str()
        .unwrap();
    let status = json::parse(status_text).unwrap();
    let run_id = receipt.get("run_id").unwrap().as_str().unwrap();
    let events = base.join("runs").join(run_id).join("events.jsonl");
    assert_eq!(
        Path::new(status.get("live_log").unwrap().as_str().unwrap()),
        events
    );
    assert!(fs::read_to_string(events).unwrap().contains("run_start"));
    assert_eq!(receipt.get("applied").unwrap().as_bool(), Some(false));
    let candidate = Path::new(receipt.get("candidate").unwrap().as_str().unwrap());
    assert_eq!(fs::read(candidate.join("answer.md")).unwrap(), b"OK");
    let artifact = reply
        .get("verified_artifact")
        .expect("inline requested by operator");
    assert_eq!(
        artifact.get("path").and_then(JsonValue::as_str),
        Some("answer.md")
    );
    assert_eq!(
        artifact
            .get("untrusted_content")
            .and_then(JsonValue::as_str),
        Some("OK")
    );
    assert_eq!(artifact.get("bytes").and_then(JsonValue::as_u64), Some(2));
    let full_result = parsed_receipt(fixed_call(entry, "sky_result", r#"{"request_id":"first"}"#));
    assert_eq!(full_result.get("verified_artifact"), Some(artifact));
    assert!(full_result.get("final").is_some());
    // The operator binds a completed job. Neither replay nor retrieval may
    // create another model request, and the caller cannot select a new job.
    let prepared_file = base.join("prepared-request.json");
    let text = format!(
        r#"{{"request_id":"first","task":"Create answer.md containing OK","policy_sha256":"{hash}"}}"#
    );
    fs::write(&prepared_file, &text).unwrap();
    let mut args = entry.get("args").unwrap().as_array().unwrap().clone();
    args.extend([
        JsonValue::String("--prepared-request".into()),
        JsonValue::String(prepared_file.to_str().unwrap().into()),
        JsonValue::String("--prepared-sha256".into()),
        JsonValue::String(sky::sha256::hex(text.as_bytes())),
    ]);
    let prepared = JsonValue::Object(vec![
        ("command".into(), entry.get("command").unwrap().clone()),
        ("args".into(), JsonValue::Array(args)),
    ]);
    let replay = parsed_receipt(fixed_call(&prepared, "sky_run", "{}"));
    assert_eq!(
        replay.get("state").and_then(JsonValue::as_str),
        Some("SUCCEEDED")
    );
    assert_eq!(
        replay.get("candidate_receipt_sha256"),
        receipt.get("candidate_receipt_sha256")
    );
    assert!(replay.get("usage").is_none());
    let retrieved = parsed_receipt(fixed_call(&prepared, "sky_result", "{}"));
    assert_eq!(retrieved.get("final"), full_result.get("final"));
    for (name, args) in [
        ("sky_run", r#"{"task":"override"}"#),
        ("sky_submit", "{}"),
        ("sky_cancel", r#"{"request_id":"other"}"#),
    ] {
        let (rejected, _) = fixed_call(&prepared, name, args);
        assert_eq!(
            rejected.get("isError").and_then(JsonValue::as_bool),
            Some(true)
        );
    }
    assert_eq!(
        artifact.get("sha256").unwrap().as_str().unwrap(),
        sky::sha256::hex(b"OK")
    );
    assert!(
        final_record
            .get("result")
            .unwrap()
            .get("verified_artifact")
            .is_none()
    );
    assert!(!project.join("answer.md").exists());
    eprintln!("standalone MCP accepted task: {:?}", start.elapsed());

    // The blocking plan's first response is compact. Changing only the delivery
    // format on replay reads the same verified candidate without another worker.
    let plan = r#"{"request_id":"compact","steps":["Create answer.md containing OK"],"summary_only":true}"#;
    let compact = parsed_receipt(fixed_call(entry, "sky_run_plan", plan));
    model.join().unwrap();
    assert_eq!(
        compact.get("state").and_then(JsonValue::as_str),
        Some("SUCCEEDED")
    );
    assert!(compact.get("final").is_none());
    let full = parsed_receipt(fixed_call(
        entry,
        "sky_run_plan",
        &plan.replace(":true", ":false"),
    ));
    assert!(full.get("final").unwrap().get("result").is_some());
    for key in [
        "request_id",
        "candidate",
        "candidate_revision",
        "candidate_receipt_sha256",
        "run_id",
        "usage",
        "checks",
        "verified_artifact",
        "evidence_directory",
    ] {
        assert_eq!(compact.get(key).unwrap(), full.get(key).unwrap(), "{key}");
    }
    let same_task =
        r#"{"request_id":"first","task":"Create answer.md containing OK","summary_only":true}"#;
    let compact_run = parsed_receipt(fixed_call(entry, "sky_run", same_task));
    assert!(compact_run.get("final").is_none());
    assert_eq!(compact_run.get("verified_artifact").unwrap(), artifact);
    for name in ["sky_run", "sky_run_plan", "sky_submit"] {
        let args = if name == "sky_run_plan" {
            plan
        } else {
            same_task
        };
        let invalid = if name == "sky_submit" {
            args.to_owned()
        } else {
            args.replace(":true", ":1")
        };
        assert_eq!(
            fixed_call(entry, name, &invalid)
                .0
                .get("isError")
                .and_then(JsonValue::as_bool),
            Some(true)
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = candidate.join("answer.md");
        let before = fs::metadata(&file).unwrap().permissions();
        fs::set_permissions(&file, fs::Permissions::from_mode(before.mode() ^ 0o100)).unwrap();
        let changed = parsed_receipt(fixed_call(entry, "sky_result", r#"{"request_id":"first"}"#));
        assert_eq!(
            changed.get("state").and_then(JsonValue::as_str),
            Some("FAILED")
        );
        fs::set_permissions(&file, before).unwrap();
    }
    fs::write(candidate.join("answer.md"), "changed after verification").unwrap();
    let failed = parsed_receipt(fixed_call(entry, "sky_run", same_task));
    assert_eq!(
        failed.get("state").and_then(JsonValue::as_str),
        Some("FAILED")
    );
    assert!(
        failed
            .get("error")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("CANDIDATE_INVALIDATED")
    );
    assert_eq!(
        failed.get("evidence_directory"),
        reply.get("evidence_directory")
    );
    assert!(failed.get("verified_artifact").is_none() && failed.get("final").is_none());
    let status = parsed_receipt(fixed_call(entry, "sky_status", r#"{"request_id":"first"}"#));
    let result = parsed_receipt(fixed_call(entry, "sky_result", r#"{"request_id":"first"}"#));
    for invalid in [
        &failed,
        &status,
        &result,
        result.get("final").unwrap().get("result").unwrap(),
    ] {
        assert_eq!(
            invalid.get("status").and_then(JsonValue::as_str),
            Some("FAILED")
        );
        assert_eq!(
            invalid.get("error_code").and_then(JsonValue::as_str),
            Some("CANDIDATE_INVALIDATED")
        );
        for key in ["model", "model_source"] {
            assert_eq!(invalid.get(key), Some(reply.get(key).unwrap()));
        }
        for key in [
            "candidate",
            "checks",
            "verified_artifact",
            "candidate_revision",
        ] {
            assert!(invalid.get(key).is_none());
        }
    }
    assert_eq!(failed.get("usage"), reply.get("usage"));

    assert_eq!(
        fs::read(candidate.join("build/rules.md")).unwrap(),
        b"Use OK"
    );
    fs::write(project.join("build/rules.md"), "changed").unwrap();
    // Python preflight contract: a changed pinned acceptance input fails the
    // submission itself before any job is registered or inference is spent.
    let (result, line) = delegate_raw(entry, "second");
    assert_eq!(
        result.get("isError").unwrap().as_bool(),
        Some(true),
        "{}",
        line
    );
    let text = &result.get("content").unwrap().as_array().unwrap()[0];
    let error = text.get("text").unwrap().as_str().unwrap();
    assert!(error.contains("Pinned acceptance inputs"), "{error:?}");
    cli(&base, "agent-remove", &["--yes", "--policy-sha256", hash]);
    assert!(!Path::new(path).exists());
    assert!(
        candidate.is_dir(),
        "revocation must retain candidate evidence"
    );
}

struct SessionClient {
    child: std::process::Child,
    input: Option<std::process::ChildStdin>,
    output: BufReader<std::process::ChildStdout>,
}

impl SessionClient {
    fn open(base: &Path) -> Self {
        Self::open_with_grants(base, &[])
    }

    fn open_with_grants(base: &Path, grants: &[&str]) -> Self {
        Self::initialize(base, grants, "{}")
    }

    fn initialize(base: &Path, grants: &[&str], params: &str) -> Self {
        let mut child = Command::new(base.join("bin/sky-rs"))
            .args(["serve", "--session-projects", "--base"])
            .arg(base)
            .args(grants)
            .env("SKY_API_KEY", "synthetic-fixture-token")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            input,
            output,
        };
        client.rpc(1, "initialize", params);
        client
    }

    fn send(&mut self, id: u64, method: &str, params: &str) {
        writeln!(
            self.input.as_mut().unwrap(),
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#
        )
        .unwrap();
    }

    fn receive(&mut self) -> (u64, JsonValue) {
        let mut line = String::new();
        assert_ne!(self.output.read_line(&mut line).unwrap(), 0);
        let reply = json::parse(&line).unwrap();
        (
            reply.get("id").unwrap().as_u64().unwrap(),
            reply.get("result").unwrap().clone(),
        )
    }

    fn rpc(&mut self, id: u64, method: &str, params: &str) -> JsonValue {
        self.send(id, method, params);
        let (actual, reply) = self.receive();
        assert_eq!(actual, id);
        reply
    }

    fn close(mut self) {
        drop(self.input.take());
        assert!(self.child.wait().unwrap().success());
    }
}

#[test]
fn max_changed_files_rejects_a_second_created_file() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Project(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("sky-max-changed-{nonce}-{}", std::process::id())),
    );
    let project = root.0.join("project");
    let base = root.0.join("install");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("brief.txt"),
        "Create a.txt with A and b.txt with B.",
    )
    .unwrap();
    install(&base);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let engine = if cfg!(target_os = "macos") {
        "native"
    } else {
        "host"
    };
    cli(
        &base,
        "setup",
        &["--model", "fixture", "--base-url", &url, "--engine", engine],
    );
    let model = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut served = 0;
        while served < 2 && Instant::now() < deadline {
            match listener.accept() {
                Ok((stream, _)) => {
                    two_create_turn(stream, served);
                    served += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("model listener failed: {error}"),
            }
        }
        served
    });
    let check = r#"python3 -I -B -c "from pathlib import Path; assert Path('a.txt').read_text() == 'A' and Path('b.txt').read_text() == 'B'""#;
    let output = Command::new(base.join("bin/sky-rs"))
        .args(["run", "--base"])
        .arg(&base)
        .args(["--project"])
        .arg(&project)
        .args(["--engine", engine, "--scoped", "--read", "brief.txt"])
        .args(["--create", "a.txt", "--create", "b.txt", "--check", check])
        .args(["--max-changed-files", "1", "--task"])
        .arg("Create a.txt with A and b.txt with B.")
        .env("SKY_API_KEY", "synthetic-fixture-token")
        .output()
        .unwrap();
    let served = model.join().unwrap();
    if served != 2 {
        panic!(
            "served {served} requests; status {:?}, stdout {}, stderr {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let result = json::parse(std::str::from_utf8(&output.stdout).unwrap().trim()).unwrap();
    assert_eq!(
        result.get("ok"),
        Some(&JsonValue::Bool(false)),
        "{result:?}"
    );
    let error = result.get("error").unwrap().as_str().unwrap();
    assert!(
        error.contains("Candidate changes 2 files") && error.contains("at most 1"),
        "{error}"
    );
    assert!(
        !project.join("a.txt").exists() && !project.join("b.txt").exists(),
        "rejected candidate must not be applied"
    );
}

#[test]
#[cfg(target_os = "macos")]
fn go_lexer_survives_session_copy_and_real_check() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Project(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("sky-go-{nonce}-{}", std::process::id())),
    );
    let project = root.0.join("project");
    let base = root.0.join("install");
    fs::create_dir_all(project.join("token")).unwrap();
    fs::write(project.join("token/token.go"), "package token\n").unwrap();
    fs::write(project.join("token/data.json"), "unselected").unwrap();
    install(&base);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    cli(
        &base,
        "setup",
        &[
            "--model",
            "fixture",
            "--base-url",
            &url,
            "--engine",
            "native",
        ],
    );
    let model = thread::spawn(move || {
        for turn in 0..2 {
            answer_turn(listener.accept().unwrap().0, turn);
        }
    });
    let mut client = SessionClient::open(&base);
    let project_json = json::stringify(&JsonValue::String(project.to_str().unwrap().into()));
    let request = format!(
        r#"{{"name":"sky_delegate","arguments":{{"request_id":"lexer","task":"Create answer.md containing OK","project":{project_json},"read":["token/token.go"],"create":["answer.md"],"checks":["python3 -I -c \"from pathlib import Path; assert Path('token/token.go').read_text().strip() == 'package token' and not Path('token/data.json').exists() and Path('answer.md').read_text() == 'OK'\""]}}}}"#,
    );
    let rejected = client.rpc(
        2,
        "tools/call",
        &request
            .replace("token/token.go", "token/data.json")
            .replace("\"lexer\"", "\"unrelated\""),
    );
    assert!(json::stringify(&rejected).contains("forbidden secret/config/credential"));
    let result = client.rpc(3, "tools/call", &request);
    let receipt = parsed_receipt((result.clone(), json::stringify(&result)));
    assert_eq!(
        receipt.get("state").and_then(JsonValue::as_str),
        Some("SUCCEEDED"),
        "{receipt:?}"
    );
    client.close();
    model.join().unwrap();
}

#[test]
fn session_source_set_reserves_exact_paths_and_never_rescans_on_replay() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Project(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("sky-source-set-{nonce}-{}", std::process::id())),
    );
    let project = root.0.join("project");
    let base = root.0.join("install");
    fs::create_dir_all(project.join("pkg")).unwrap();
    fs::write(project.join("pkg/lib.py"), "def parse(): pass").unwrap();
    fs::write(project.join("pkg/util.py"), "# helpers").unwrap();
    fs::write(project.join("check.py"), "# def parse(").unwrap();
    fs::write(project.join("pkg/test.py"), "# def parse(").unwrap();
    install(&base);
    cli(&base, "setup", &["--model", "fixture", "--engine", "host"]);
    // As in the grant test, reserve a policy but stop before inference.
    fs::write(base.join("runtime/engine.json"), r#"{"engine":"docker"}"#).unwrap();
    let project_json = json::stringify(&JsonValue::String(project.to_str().unwrap().into()));
    let call = format!(
        r#"{{"name":"sky_delegate","arguments":{{"project":{project_json},"request_id":"r","task":"Fix parse","source_set":{{"files":"pkg/*.py","edit_contains":"def parse("}},"check_inputs":["check.py","pkg/test.py"],"checks":["python3 check.py"],"max_context_bytes":1}}}}"#
    );
    let mut client = SessionClient::open(&base);
    let error = |reply: JsonValue| {
        assert_eq!(reply.get("isError").unwrap().as_bool(), Some(true));
        json::stringify(&reply)
    };
    let missing = call.replace("def parse(", "def missing(");
    assert!(error(client.rpc(2, "tools/call", &missing)).contains("No file matches"));
    let first = error(client.rpc(3, "tools/call", &call));
    assert!(
        first.contains("Contract rejected during preflight"),
        "{first}"
    );
    client.close();
    let policies: Vec<_> = fs::read_dir(base.join("policies"))
        .unwrap()
        .map(|p| p.unwrap().path())
        .collect();
    assert_eq!(policies.len(), 1);
    let policy = json::parse_control(&fs::read_to_string(&policies[0]).unwrap()).unwrap();
    assert_eq!(
        policy.get("write"),
        Some(&json::parse(r#"["pkg/lib.py"]"#).unwrap())
    );
    assert_eq!(
        policy.get("scoped_inputs"),
        Some(&json::parse(r#"["check.py","pkg/lib.py","pkg/test.py","pkg/util.py"]"#).unwrap())
    );
    assert!(
        policy
            .get("check_inputs")
            .unwrap()
            .get("check.py")
            .is_some()
    );
    assert!(
        policy
            .get("check_inputs")
            .unwrap()
            .get("pkg/test.py")
            .is_some()
    );
    assert!(policy.get("source_set").is_none());

    fs::write(project.join("pkg/another.py"), "def parse(): pass").unwrap();
    let mut peer = SessionClient::open(&base);
    assert!(error(peer.rpc(4, "tools/call", &call)).contains("Contract rejected during preflight"));
    assert!(error(peer.rpc(5, "tools/call", &missing)).contains("different scope or task"));
    let fresh = call.replace(r#""request_id":"r""#, r#""request_id":"new""#);
    assert!(error(peer.rpc(6, "tools/call", &fresh)).contains("Multiple files match"));
    peer.close();

    fs::create_dir(project.join("pkg2")).unwrap();
    fs::write(project.join("pkg2/a.py"), "a = 1").unwrap();
    fs::write(project.join("pkg2/b.py"), "b = 2").unwrap();
    fs::write(project.join("pkg2/test.py"), "# pinned").unwrap();
    let wide = format!(
        r#"{{"name":"sky_delegate","arguments":{{"project":{project_json},"request_id":"wide","task":"Fix a module","source_set":{{"files":"pkg2/*.py"}},"check_inputs":["check.py","pkg2/test.py"],"checks":["python3 check.py"],"max_context_bytes":1}}}}"#
    );
    let mut client = SessionClient::open(&base);
    let listed = client.rpc(0, "tools/list", "{}");
    let source = &listed.get("tools").unwrap().as_array().unwrap()[0]
        .get("inputSchema")
        .unwrap()
        .get("properties")
        .unwrap()
        .get("source_set")
        .unwrap();
    assert_eq!(
        source.get("required"),
        Some(&json::parse(r#"["files"]"#).unwrap())
    );
    assert!(
        error(client.rpc(2, "tools/call", &wide)).contains("Contract rejected during preflight")
    );
    let explicit = wide
        .replace(r#""request_id":"wide""#, r#""request_id":"conflict""#)
        .replace(
            r#""source_set":{"files":"pkg2/*.py"}"#,
            r#""write":["pkg2/test.py"]"#,
        );
    assert!(
        error(client.rpc(3, "tools/call", &explicit)).contains("Check input must be read-only")
    );
    let pinned_only = wide
        .replace(r#""request_id":"wide""#, r#""request_id":"pinned""#)
        .replace(
            r#""pkg2/test.py""#,
            r#""pkg2/test.py","pkg2/a.py","pkg2/b.py""#,
        );
    assert!(
        error(client.rpc(4, "tools/call", &pinned_only))
            .contains("No files match source_set.files")
    );
    fs::write(project.join("pkg2/invalid.py"), [0xff]).unwrap();
    let invalid = wide.replace(r#""request_id":"wide""#, r#""request_id":"invalid""#);
    assert!(error(client.rpc(5, "tools/call", &invalid)).contains("Expected UTF-8 source"));
    client.close();
    let policies: Vec<_> = fs::read_dir(base.join("policies"))
        .unwrap()
        .map(|p| p.unwrap().path())
        .collect();
    assert_eq!(policies.len(), 2);
    let wide_policy = policies
        .iter()
        .map(|path| json::parse_control(&fs::read_to_string(path).unwrap()).unwrap())
        .find(|policy| policy.get("max_changed_files").is_some())
        .unwrap();
    assert!(
        wide_policy
            .get("check_inputs")
            .unwrap()
            .get("pkg2/test.py")
            .is_some()
    );
    assert_eq!(
        wide_policy.get("write"),
        Some(&json::parse(r#"["pkg2/a.py","pkg2/b.py"]"#).unwrap())
    );
    assert_eq!(
        wide_policy.get("scoped_inputs"),
        Some(&json::parse(r#"["check.py","pkg2/a.py","pkg2/b.py","pkg2/test.py"]"#).unwrap())
    );
    assert_eq!(
        wide_policy.get("max_changed_files"),
        Some(&json::parse("1").unwrap())
    );
}

#[test]
fn session_reports_invalid_inputs_before_starting_a_worker() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Project(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("sky-diagnostics-{nonce}-{}", std::process::id())),
    );
    let project = root.0.join("project");
    let base = root.0.join("install");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("input.md"), "original").unwrap();
    install(&base);
    cli(&base, "setup", &["--model", "fixture", "--engine", "host"]);
    // Session registration requires an isolated engine. Invalid inputs must
    // be rejected before either the engine or a provider would be needed.
    fs::write(base.join("runtime/engine.json"), r#"{"engine":"docker"}"#).unwrap();
    let project_json = json::stringify(&JsonValue::String(project.to_str().unwrap().into()));
    let mut client = SessionClient::open(&base);
    let too_many = format!("[{}]", [r#""cargo test""#; 17].join(","));
    for (index, (scope, checks, expected)) in [
        (
            r#""write":["input.md"]"#,
            r#"["cargo test","python3 'oops"]"#,
            "Invalid acceptance check 2:",
        ),
        (
            r#""write":["../outside.md"]"#,
            r#"["cargo test"]"#,
            r#"Invalid --write path "../outside.md""#,
        ),
        (
            r#""create":["../outside.md"]"#,
            r#"["cargo test"]"#,
            r#"Invalid --create path "../outside.md""#,
        ),
        (
            r#""write":["absent.md"]"#,
            r#"["cargo test"]"#,
            r#"--write path "absent.md""#,
        ),
        (r#""write":["input.md"]"#, "[]", "received 0"),
        (r#""write":["input.md"]"#, too_many.as_str(), "received 17"),
    ]
    .into_iter()
    .enumerate()
    {
        let call = format!(
            r#"{{"name":"sky_delegate","arguments":{{"project":{project_json},"request_id":"invalid-{index}","task":"Edit document","read":["input.md"],{scope},"checks":{checks}}}}}"#
        );
        let reply = client.rpc(index as u64 + 2, "tools/call", &call);
        assert_eq!(
            reply.get("isError").and_then(JsonValue::as_bool),
            Some(true)
        );
        let message = reply.get("content").unwrap().as_array().unwrap()[0]
            .get("text")
            .unwrap()
            .as_str()
            .unwrap();
        assert!(message.contains(expected), "{message}");
    }
    client.close();
    assert_eq!(
        fs::read_to_string(project.join("input.md")).unwrap(),
        "original"
    );
    // The request catalog may keep locks. No worker run should exist.
    for entry in fs::read_dir(base.join("runs")).unwrap() {
        assert_eq!(entry.unwrap().file_name(), "session-requests");
    }
}

#[test]
fn session_grants_control_new_and_reserved_requests_over_stdio() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Project(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("sky-grants-{nonce}-{}", std::process::id())),
    );
    let project = root.0.join("project");
    let base = root.0.join("install");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("input.md"), "Write output").unwrap();
    install(&base);
    cli(&base, "setup", &["--model", "fixture", "--engine", "host"]);
    // Only the marker is needed for policy construction. A one-byte context
    // fails contract preflight before an engine or provider can be started.
    fs::write(base.join("runtime/engine.json"), r#"{"engine":"docker"}"#).unwrap();
    let project_json = json::stringify(&JsonValue::String(project.to_str().unwrap().into()));
    let call = |extra: &str| {
        format!(
            r#"{{"name":"sky_delegate","arguments":{{"project":{project_json},"request_id":"r","task":"Write output","read":["input.md"],"create":["out.txt"],"checks":["cat out.txt"]{extra}}}}}"#
        )
    };
    let with_model = call(r#","model":"permitted""#);
    let mut client = SessionClient::open(&base);
    for (field, message) in [
        (r#","model":"permitted""#, "operator grant"),
        (r#","max_context_bytes":192001"#, "operator limit"),
    ] {
        let reply = client.rpc(2, "tools/call", &call(field));
        assert_eq!(reply.get("isError").unwrap().as_bool(), Some(true));
        assert!(json::stringify(&reply).contains(message), "{reply:?}");
    }
    client.close();

    let mut granted = SessionClient::open_with_grants(
        &base,
        &["--allow-model", "permitted", "--max-context-bytes", "1"],
    );
    let reply = granted.rpc(3, "tools/call", &with_model);
    assert_eq!(reply.get("isError").unwrap().as_bool(), Some(true));
    assert!(
        json::stringify(&reply).contains("Contract rejected during preflight"),
        "{reply:?}"
    );
    granted.close();
    let policies: Vec<_> = fs::read_dir(base.join("policies"))
        .unwrap()
        .map(|p| p.unwrap().path())
        .collect();
    assert_eq!(policies.len(), 1);
    let policy = json::parse_control(&fs::read_to_string(&policies[0]).unwrap()).unwrap();
    assert_eq!(policy.get("model").unwrap().as_str(), Some("permitted"));
    assert_eq!(policy.get("max_context_bytes").unwrap().as_u64(), Some(1));

    // The failed preflight left a binding without an accepted job. A new
    // server must recheck the original policy against its operator grants.
    let mut restricted = SessionClient::open(&base);
    let reply = restricted.rpc(4, "tools/call", &with_model);
    assert_eq!(reply.get("isError").unwrap().as_bool(), Some(true));
    assert!(
        json::stringify(&reply).contains("operator grant"),
        "{reply:?}"
    );
    restricted.close();
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg_attr(target_os = "linux", ignore = "requires the pinned Sky Docker image")]
fn session_delegation_returns_summary_and_keeps_full_result_available() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = Project(
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("sky-session-mcp-{nonce}-{}", std::process::id())),
    );
    let project = root.0.join("project");
    let base = root.0.join("install");
    fs::create_dir_all(&project).unwrap();
    install(&base);
    fs::write(project.join("requirements.md"), "Make answer.md").unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut setup = vec!["--model", "fixture", "--base-url", &url];
    if cfg!(target_os = "macos") {
        setup.extend(["--engine", "native"]);
    } else {
        setup.extend([
            "--engine",
            "docker",
            "--image",
            "sha256:7ff4111a89e61a65f2246d5687bbba5c735c6d9e0ba7d488cf9b404154fec262",
        ]);
    }
    cli(&base, "setup", &setup);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (detached_tx, detached_rx) = std::sync::mpsc::channel();
    let (finish_tx, finish_rx) = std::sync::mpsc::channel();
    let model = thread::spawn(move || {
        let stream = listener.accept().unwrap().0;
        started_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        answer_turn(stream, 0);
        // A text-only stop after writing must resume this same candidate.
        answer_turn(listener.accept().unwrap().0, 2);
        answer_turn(listener.accept().unwrap().0, 1);
        for turn in 0..2 {
            answer_turn(listener.accept().unwrap().0, turn);
        }
        let stream = listener.accept().unwrap().0;
        detached_tx.send(()).unwrap();
        finish_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        answer_turn(stream, 0);
        answer_turn(listener.accept().unwrap().0, 1);
    });
    let mut client = SessionClient::open(&base);
    let mut peer = SessionClient::open(&base);
    let payload = |reply: JsonValue| {
        assert_eq!(
            reply.get("isError").and_then(JsonValue::as_bool),
            Some(false),
            "{reply:?}"
        );
        let content = &reply.get("content").unwrap().as_array().unwrap()[0];
        json::parse(content.get("text").unwrap().as_str().unwrap()).unwrap()
    };
    let project_json = json::stringify(&JsonValue::String(project.to_str().unwrap().into()));
    let check_json = json::stringify(&JsonValue::String(CHECK.into()));
    let delegation = format!(
        r#"{{"name":"sky_delegate","arguments":{{"request_id":"first","task":"Create answer.md containing OK","project":{project_json},"create":["answer.md"],"check_inputs":["requirements.md"],"checks":[{check_json}]}}}}"#,
    );
    client.send(2, "tools/call", &delegation);
    started_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("worker reached the local fixture");
    client.send(3, "tools/call", &delegation);
    peer.send(4, "tools/call", &delegation);
    // Receiving this reply proves the peer admitted its replay while the first job was running.
    assert_eq!(peer.rpc(5, "ping", "{}").as_object().unwrap().len(), 0);
    let mut cancelled_peer = SessionClient::open(&base);
    cancelled_peer.send(11, "tools/call", &delegation);
    assert_eq!(
        cancelled_peer
            .rpc(12, "ping", "{}")
            .as_object()
            .unwrap()
            .len(),
        0
    );
    writeln!(
        cancelled_peer.input.as_mut().unwrap(),
        r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":11}}}}"#
    )
    .unwrap();
    let (cancelled_id, error) = cancelled_peer.receive();
    assert_eq!(cancelled_id, 11);
    assert_eq!(
        error.get("isError").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert!(json::stringify(&error).contains("waiter cancelled"));
    cancelled_peer.close();
    release_tx.send(()).unwrap();
    let (first_id, first) = client.receive();
    let (other_id, other) = client.receive();
    assert!(matches!((first_id, other_id), (2, 3) | (3, 2)));
    let summary = payload(first);
    assert_eq!(payload(other), summary);
    let (peer_id, peer_result) = peer.receive();
    assert_eq!(peer_id, 4);
    assert_eq!(payload(peer_result), summary);
    peer.close();
    assert_eq!(
        summary.get("state").and_then(JsonValue::as_str),
        Some("SUCCEEDED"),
        "{summary:?}"
    );
    assert!(summary.get("final").is_none());
    assert!(summary.get("live_status").is_none());
    let candidate = Path::new(summary.get("candidate").unwrap().as_str().unwrap());
    assert_eq!(fs::read(candidate.join("answer.md")).unwrap(), b"OK");
    assert!(!project.join("answer.md").exists());
    let policy_dir = fs::read_dir(base.join("runs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("agent-"))
        })
        .expect("session policy run directory");
    {
        let guard = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(policy_dir.join("SERVER.guard"))
            .unwrap();
        guard
            .try_lock()
            .expect("fixed-policy server must release its lock before returning the result");
    }
    client.close();
    let mut client = SessionClient::open(&base);
    assert_eq!(payload(client.rpc(6, "tools/call", &delegation)), summary);
    let conflict = delegation.replace("Create answer.md containing OK", "Different task");
    assert_eq!(
        client
            .rpc(7, "tools/call", &conflict)
            .get("isError")
            .unwrap()
            .as_bool(),
        Some(true)
    );
    assert_eq!(
        fs::read_dir(base.join("policies"))
            .unwrap()
            .filter(|entry| entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "json"))
            .count(),
        1
    );
    let result_query = r#"{"name":"sky_result","arguments":{"request_id":"first"}}"#;
    let full = payload(client.rpc(8, "tools/call", result_query));
    let run_id = summary.get("run_id").unwrap().as_str().unwrap();
    let expected_log = base.join("runs").join(run_id).join("events.jsonl");
    let status = payload(client.rpc(
        9,
        "tools/call",
        r#"{"name":"sky_status","arguments":{"request_id":"first"}}"#,
    ));
    assert_eq!(
        Path::new(status.get("live_log").unwrap().as_str().unwrap()),
        expected_log
    );
    assert!(
        fs::read_to_string(expected_log)
            .unwrap()
            .contains("run_start")
    );
    let verified = full.get("final").unwrap().get("result").unwrap();
    for key in [
        "candidate",
        "candidate_revision",
        "candidate_receipt_sha256",
        "checks",
        "usage",
    ] {
        assert!(verified.get(key).is_some(), "missing {key}");
        assert_eq!(summary.get(key), verified.get(key), "different {key}");
    }

    client.close();
    let mut codex =
        SessionClient::initialize(&base, &[], r#"{"clientInfo":{"name":"codex-mcp-client"}}"#);
    let compact = payload(codex.rpc(1, "tools/call", &delegation));
    for field in ["candidate", "candidate_receipt_sha256", "checks"] {
        assert_eq!(compact.get(field), verified.get(field));
    }
    for field in ["usage", "run_id", "final", "worker_telemetry"] {
        assert!(compact.get(field).is_none());
    }
    let detailed = payload(codex.rpc(2, "tools/call", result_query));
    assert_eq!(
        detailed
            .get("final")
            .unwrap()
            .get("result")
            .unwrap()
            .get("usage"),
        verified.get("usage")
    );
    codex.close();

    // Older servers saved fixed requests and policies without the routing index.
    let index = base
        .join("runs/session-requests")
        .join(sky::sha256::hex(b"first"))
        .join(format!(
            "{}.json",
            sky::sha256::hex(project.to_str().unwrap().as_bytes())
        ));
    fs::remove_file(index).unwrap();
    let mut client = SessionClient::open(&base);
    assert_eq!(payload(client.rpc(10, "tools/call", &delegation)), summary);
    // A second project may use the same ID. Seed the precise state left by an
    // interruption between recording its fixed policy and submitting its first job.
    let second_project = root.0.join("second");
    fs::create_dir(&second_project).unwrap();
    let input_file = second_project.join("requirements.md");
    fs::write(&input_file, "stable").unwrap();
    let reg = cli(
        &base,
        "agent-init",
        &[
            "--project",
            second_project.to_str().unwrap(),
            "--scoped",
            "--check-input",
            "requirements.md",
            "--create",
            "answer.md",
            "--check",
            CHECK,
        ],
    );
    let second_json = json::stringify(&JsonValue::String(second_project.to_str().unwrap().into()));
    let second_delegate = delegation.replace(&project_json, &second_json);
    let params = json::parse(&second_delegate).unwrap();
    let args = params.get("arguments").unwrap();
    let second_index = base
        .join("runs/session-requests")
        .join(sky::sha256::hex(b"first"))
        .join(format!(
            "{}.json",
            sky::sha256::hex(second_project.to_str().unwrap().as_bytes())
        ));
    let fingerprint = sky::sha256::hex(json::stringify(args).as_bytes());
    let seed = Path::new(reg.get("policy").unwrap().as_str().unwrap());
    let mut policy = json::parse_control(&fs::read_to_string(seed).unwrap()).unwrap();
    if let JsonValue::Object(fields) = &mut policy {
        fields.push((
            "session".into(),
            JsonValue::String(format!("request-{fingerprint}")),
        ));
    }
    let bytes = json::stringify(&policy);
    let digest = sky::sha256::hex(bytes.as_bytes());
    fs::write(base.join("policies").join(format!("{digest}.json")), bytes).unwrap();
    fs::remove_file(seed).unwrap();
    let reservation = JsonValue::Object(vec![
        ("project".into(), args.get("project").unwrap().clone()),
        ("request_id".into(), args.get("request_id").unwrap().clone()),
        ("policy_sha256".into(), JsonValue::String(digest)),
        ("args_sha256".into(), JsonValue::String(fingerprint)),
    ]);
    fs::write(&second_index, json::stringify(&reservation)).unwrap();
    fs::write(&input_file, "temporarily changed").unwrap();
    let rejected = client.rpc(12, "tools/call", &second_delegate);
    assert_eq!(rejected.get("isError").unwrap().as_bool(), Some(true));
    assert!(json::stringify(&rejected).contains("Pinned acceptance inputs"));
    fs::write(&input_file, "stable").unwrap();
    let second = payload(client.rpc(13, "tools/call", &second_delegate));
    assert_eq!(second.get("state").unwrap().as_str(), Some("SUCCEEDED"));
    assert_ne!(second.get("run_id"), summary.get("run_id"));
    assert!(second_index.with_extension("accepted").is_file());
    assert_eq!(fs::read_dir(base.join("policies")).unwrap().count(), 2);
    let ambiguous = client.rpc(14, "tools/call", result_query);
    assert_eq!(ambiguous.get("isError").unwrap().as_bool(), Some(true));
    assert!(json::stringify(&ambiguous).contains("Ambiguous request ID"));
    let project_query = |project_json: &str| {
        format!(
            r#"{{"name":"sky_result","arguments":{{"request_id":"first","project":{project_json}}}}}"#
        )
    };
    for (id, project, summary) in [(15, &project_json, &summary), (16, &second_json, &second)] {
        let reply = payload(client.rpc(id, "tools/call", &project_query(project)));
        assert_eq!(
            reply
                .get("final")
                .unwrap()
                .get("result")
                .unwrap()
                .get("run_id"),
            summary.get("run_id")
        );
    }
    let alias = root.0.join("active-project");
    std::os::unix::fs::symlink(&project, &alias).unwrap();
    let alias_delegate = delegation.replace(
        &project_json,
        &json::stringify(&JsonValue::String(alias.to_str().unwrap().into())),
    );
    assert_eq!(
        payload(client.rpc(18, "tools/call", &alias_delegate)),
        summary
    );
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&second_project, &alias).unwrap();
    assert_eq!(
        payload(client.rpc(19, "tools/call", &alias_delegate)),
        second
    );
    let evidence = PathBuf::from(second.get("evidence_directory").unwrap().as_str().unwrap());
    let retained = evidence.with_file_name("retained-test-evidence");
    fs::rename(&evidence, &retained).unwrap();
    let missing = client.rpc(17, "tools/call", &second_delegate);
    assert_eq!(missing.get("isError").unwrap().as_bool(), Some(true));
    fs::rename(retained, evidence).unwrap();
    fs::write(candidate.join("answer.md"), "Tampered").unwrap();
    let failure = payload(client.rpc(11, "tools/call", &delegation));
    assert_eq!(
        failure.get("state").and_then(JsonValue::as_str),
        Some("FAILED")
    );
    assert!(
        failure
            .get("error")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("CANDIDATE_INVALIDATED")
    );
    assert!(failure.get("candidate").is_none());

    let detached = delegation.replace(
        r#""request_id":"first""#,
        r#""request_id":"reconnect","return_file":"answer.md""#,
    );
    client.send(20, "tools/call", &detached);
    detached_rx
        .recv_timeout(Duration::from_secs(30))
        .expect("detached worker reached local fixture");
    client.close();
    let mut client = SessionClient::open(&base);
    let status_query = r#"{"name":"sky_status","arguments":{"request_id":"reconnect"}}"#;
    let running = payload(client.rpc(21, "tools/call", status_query));
    assert_eq!(
        running.get("state").and_then(JsonValue::as_str),
        Some("RUNNING")
    );
    client.send(22, "tools/call", &detached);
    assert_eq!(client.rpc(23, "ping", "{}").as_object().unwrap().len(), 0);
    writeln!(
        client.input.as_mut().unwrap(),
        r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":22}}}}"#
    )
    .unwrap();
    let (id, cancelled) = client.receive();
    assert_eq!(id, 22);
    assert!(json::stringify(&cancelled).contains("waiter cancelled"));

    client.send(24, "tools/call", &detached);
    let still_running = payload(client.rpc(25, "tools/call", status_query));
    assert_eq!(
        still_running.get("state").and_then(JsonValue::as_str),
        Some("RUNNING")
    );
    finish_tx.send(()).unwrap();
    let (id, finished) = client.receive();
    assert_eq!(id, 24);
    let finished = payload(finished);
    assert_eq!(
        finished.get("state").and_then(JsonValue::as_str),
        Some("SUCCEEDED")
    );
    let full = payload(client.rpc(
        26,
        "tools/call",
        &status_query.replace("sky_status", "sky_result"),
    ));
    assert_eq!(
        full.get("final")
            .unwrap()
            .get("result")
            .unwrap()
            .get("run_id"),
        finished.get("run_id")
    );
    assert_eq!(
        finished
            .get("verified_artifact")
            .unwrap()
            .get("untrusted_content")
            .and_then(JsonValue::as_str),
        Some("OK")
    );
    assert_eq!(
        full.get("verified_artifact"),
        finished.get("verified_artifact")
    );
    client.close();
    model.join().unwrap();
}
