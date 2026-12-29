// Sky by NEXCORE · Created by Teo
// SPDX-License-Identifier: MPL-2.0
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use sky::json::{self, JsonValue as J};
use sky::model_client::{Client, Config};

const KEY: &str = "synthetic-provider-status-key-72965";

// Isolate credential environment setup in a subprocess, never the parallel
// test runner or the operator's environment.
#[test]
fn provider_status_child() {
    if std::env::var("SKY_PROVIDER_STATUS_CHILD").ok().as_deref() != Some("1") {
        return;
    }
    let port = std::env::var("SKY_PROVIDER_STATUS_PORT").unwrap();
    let expected = std::env::var("SKY_PROVIDER_STATUS_EXPECTED").unwrap();
    let config = Config::parse(&format!(
        r#"{{"base_url":"http://127.0.0.1:{port}/v1","model":"synthetic-peer","api_key_env":"SKY_PROVIDER_STATUS_KEY","max_output_tokens":128}}"#
    )).unwrap();
    let client = Client::open(config).unwrap();
    let messages = json::parse(r#"[{"role":"user","content":"Reply OK."}]"#).unwrap();
    let result = client.complete(
        &messages,
        &J::Array(vec![]),
        Instant::now() + Duration::from_secs(5),
        &AtomicBool::new(false),
    );
    match result {
        Ok(turn) => {
            assert!(matches!(expected.as_str(), "OK" | "GATEWAY_USAGE"));
            assert_eq!(turn.content, "OK");
            assert!(turn.tool_calls.is_empty());
            if expected == "GATEWAY_USAGE" {
                let usage = turn.usage.unwrap();
                assert_eq!(usage.get("prompt_tokens").and_then(J::as_u64), Some(10));
                assert_eq!(usage.get("completion_tokens").and_then(J::as_u64), Some(2));
                let cached = usage
                    .get("prompt_tokens_details")
                    .and_then(|details| details.get("cached_tokens"));
                assert_eq!(cached.and_then(J::as_u64), Some(4));
                assert_eq!(usage.get("estimated").and_then(J::as_bool), Some(false));
                assert_eq!(
                    usage.get("usage_evidence").and_then(J::as_str),
                    Some("provider")
                );
                assert_eq!(
                    usage.get("tokens_per_second").and_then(J::as_f64),
                    Some(4.5)
                );
            }
        }
        Err(error) => {
            assert_eq!(error, expected);
            assert!(!error.contains(KEY));
            assert!(!error.contains("PRIVATE_PROVIDER_CANARY"));
        }
    }
}

fn read_request(stream: &mut TcpStream) {
    // Accepted sockets can inherit the listener's nonblocking mode on macOS.
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    let mut buffer = [0; 1024];
    loop {
        let count = stream.read(&mut buffer).unwrap();
        assert!(count > 0);
        bytes.extend_from_slice(&buffer[..count]);
        assert!(bytes.len() <= 65536);
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = std::str::from_utf8(&bytes[..end]).unwrap();
            let length = headers
                .lines()
                .find_map(|line| {
                    line.split_once(':').and_then(|(name, value)| {
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                })
                .unwrap();
            if bytes.len() >= end + 4 + length {
                assert!(headers.starts_with("POST /v1/chat/completions "));
                assert!(headers.contains(KEY));
                break;
            }
        }
    }
}

fn exchange(response: Vec<u8>, fragment_bytes: usize, expected: &str) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "client did not connect");
                    thread::sleep(Duration::from_millis(2));
                }
                Err(e) => panic!("loopback accept failed: {e}"),
            }
        };
        read_request(&mut stream);
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        for fragment in response.chunks(fragment_bytes) {
            match stream.write_all(fragment) {
                Ok(()) => {}
                // The client can close after classifying the headers, before reading the body.
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::BrokenPipe
                            | ErrorKind::ConnectionReset
                            | ErrorKind::ConnectionAborted
                    ) =>
                {
                    break;
                }
                Err(e) => panic!("loopback write failed: {e}"),
            }
            if fragment_bytes < response.len() {
                thread::sleep(Duration::from_millis(1));
            }
        }
        drop(stream);
        listener
    });
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "provider_status_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .env("SKY_PROVIDER_STATUS_CHILD", "1")
        .env("SKY_PROVIDER_STATUS_PORT", port.to_string())
        .env("SKY_PROVIDER_STATUS_EXPECTED", expected)
        .env("SKY_PROVIDER_STATUS_KEY", KEY)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Winsock needs the system directory to load the socket provider.
    #[cfg(windows)]
    command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("loopback client did not finish");
        }
        thread::sleep(Duration::from_millis(5));
    }
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "child assertion failed: {}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let listener = server.join().unwrap();
    listener.set_nonblocking(true).unwrap();
    assert!(
        matches!(listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock),
        "unexpected retry connection"
    );
}

fn http(status: u16, content_type: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status} Synthetic\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_bytes()
}

fn successful_body() -> String {
    "data: {\"id\":\"synthetic\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into()
}

#[test]
fn non_sse_error_bodies_have_fixed_status_classes_and_no_retries() {
    for (status, expected) in [
        (401, "MODEL_AUTH_ERROR"),
        (403, "MODEL_AUTH_ERROR"),
        (429, "MODEL_RATE_LIMITED"),
        (500, "MODEL_PROVIDER_UNAVAILABLE"),
        (502, "MODEL_PROVIDER_UNAVAILABLE"),
        (503, "MODEL_PROVIDER_UNAVAILABLE"),
        (599, "MODEL_PROVIDER_UNAVAILABLE"),
        (400, "MODEL_HTTP_ERROR"),
        (404, "MODEL_HTTP_ERROR"),
        (301, "MODEL_HTTP_ERROR"),
        (204, "MODEL_HTTP_ERROR"),
        (418, "MODEL_HTTP_ERROR"),
        (100, "PROTOCOL_ERROR"),
    ] {
        let body = format!("<html>PRIVATE_PROVIDER_CANARY {KEY} status says 429</html>");
        exchange(http(status, "text/html", &body), usize::MAX, expected);
    }
}

#[test]
fn fragmented_status_line_and_headers_are_classified() {
    exchange(
        http(
            429,
            "application/json",
            r#"{"error":"PRIVATE_PROVIDER_CANARY"}"#,
        ),
        3,
        "MODEL_RATE_LIMITED",
    );
    exchange(
        http(503, "text/plain", "unavailable"),
        1,
        "MODEL_PROVIDER_UNAVAILABLE",
    );
}

#[test]
fn malformed_headers_with_stored_429_remain_protocol_errors() {
    for headers in [
        "Content-Length: 0\r\nContent-Length: 0\r\n",
        "Content-Length: 0\r\nTransfer-Encoding: chunked\r\n",
        "Content-Length: nope\r\n",
        "Content-Length: 99999999999999999999999999999999999\r\n",
        "Transfer-Encoding: gzip\r\n",
        "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n",
        "Broken-Header\r\n",
        "Bad Header: x\r\n",
        " folded: value\r\n",
        "Control: value\u{0}\r\n",
    ] {
        let response = format!("HTTP/1.1 429 Synthetic\r\n{headers}\r\n").into_bytes();
        exchange(response, 7, "PROTOCOL_ERROR");
    }
    exchange(
        b"HTTP/1.1 429 Synthetic\r\nContent-Length: 0\r\n".to_vec(),
        2,
        "PROTOCOL_ERROR",
    );
}

#[test]
fn invalid_status_lines_and_oversized_headers_are_protocol_errors() {
    for status_line in [
        "HTTP/2 429 Nope",
        "HTTP/1.1 42x Nope",
        "HTTP/1.1 4290 Nope",
        "HTTP/1.1 000 Nope",
        "HTTP/1.1 700 Nope",
    ] {
        exchange(
            format!("{status_line}\r\nContent-Length: 0\r\n\r\n").into_bytes(),
            usize::MAX,
            "PROTOCOL_ERROR",
        );
    }
    exchange(
        format!("HTTP/1.1 429 Synthetic\r\nX: {}\r\n\r\n", "x".repeat(9000)).into_bytes(),
        usize::MAX,
        "PROTOCOL_ERROR",
    );
}

#[test]
fn successful_fragmented_sse_still_succeeds() {
    exchange(http(200, "text/event-stream", &successful_body()), 5, "OK");
}

#[test]
fn gateway_heartbeat_and_decorated_duplicate_usage_preserve_the_turn() {
    let heartbeat = r#"{"object":"chat.completion.chunk","model":"keepalive","choices":[]}"#;
    let terminal = r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12,"prompt_tokens_details":{"cached_tokens":4},"estimated":false,"tokens_per_second":3.5}}"#;
    let usage = r#"{"choices":[],"usage":{"total_tokens":12,"completion_tokens":2,"prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":4},"tokens_per_second":4.5,"usage_evidence":"provider"}}"#;
    let body = format!(
        "data: {heartbeat}\n\ndata: {terminal}\n\ndata: {heartbeat}\n\ndata: {usage}\n\ndata: [DONE]\n\n"
    );
    exchange(http(200, "text/event-stream", &body), 17, "GATEWAY_USAGE");
}

#[test]
fn conflicting_gateway_accounting_and_heartbeat_only_remain_errors() {
    let terminal = r#"{"choices":[{"index":0,"delta":{"content":"OK"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":4}}}"#;
    for usage in [
        r#"{"prompt_tokens":11,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":4},"estimated":true}"#,
        r#"{"prompt_tokens":10,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":5},"usage_evidence":"provider"}"#,
    ] {
        let body = format!(
            "data: {terminal}\n\ndata: {{\"choices\":[],\"usage\":{usage}}}\n\ndata: [DONE]\n\n"
        );
        exchange(
            http(200, "text/event-stream", &body),
            usize::MAX,
            "PROTOCOL_ERROR",
        );
    }
    let body = "data: {\"model\":\"keepalive\",\"choices\":[],\"usage\":null}\n\ndata: [DONE]\n\n";
    exchange(
        http(200, "text/event-stream", body),
        usize::MAX,
        "PROTOCOL_ERROR",
    );
}

#[test]
fn malformed_200_sse_and_body_framing_stay_protocol_errors() {
    for body in [
        "data: {broken\n\ndata: [DONE]\n\n",
        "data: {\"choices\":[]}\n\n",
        "data: {\"choices\":[]}\n\ndata: [DONE]\n\n",
        "<html>PRIVATE_PROVIDER_CANARY</html>",
    ] {
        exchange(
            http(200, "text/event-stream", body),
            usize::MAX,
            "PROTOCOL_ERROR",
        );
    }
    exchange(
        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".to_vec(),
        usize::MAX,
        "PROTOCOL_ERROR",
    );
    exchange(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nNOTHEX\r\n".to_vec(),
        usize::MAX,
        "PROTOCOL_ERROR",
    );
}

#[test]
fn provider_sse_error_has_fixed_class_without_message_interpretation() {
    for body in [
        "event: error\ndata: PRIVATE_PROVIDER_CANARY\n\n",
        "data: {\"error\":{\"message\":\"PRIVATE_PROVIDER_CANARY upstream [403] (reset after 5m)\"}}\n\n",
        "data: {\"error\":{\"message\":\"PRIVATE_PROVIDER_CANARY HTTP 429; api_key=other-sensitive-key\"}}\n\n",
    ] {
        exchange(
            http(200, "text/event-stream", body),
            7,
            "MODEL_PROVIDER_ERROR",
        );
    }
}

#[test]
fn exact_credential_stream_guard_remains_active() {
    let body = format!("data: {{\"error\":{{\"message\":\"{KEY}\"}}}}\n\n");
    exchange(http(200, "text/event-stream", &body), 3, "SECRET_LEAK");
}

#[test]
fn nullable_error_does_not_discard_a_complete_chat_turn() {
    let body = successful_body().replace(r#""choices":"#, r#""error":null,"choices":"#);
    exchange(http(200, "text/event-stream", &body), 9, "OK");
}

#[test]
fn chat_stream_classifies_only_explicit_provider_error_codes() {
    for (body, expected) in [
        (
            "data: {\"error\":{\"code\":\"invalid_api_key\",\"message\":\"PRIVATE_PROVIDER_CANARY\"}}\n\n",
            "MODEL_AUTH_ERROR",
        ),
        (
            "event: error\ndata: {\"code\":\"rate_limit_exceeded\"}\n\n",
            "MODEL_RATE_LIMITED",
        ),
        (
            "data: {\"error\":{\"code\":\"insufficient_quota\"}}\n\n",
            "MODEL_RATE_LIMITED",
        ),
        (
            "data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\"}\n\n",
            "MODEL_RATE_LIMITED",
        ),
        (
            "event: error\ndata: {\"error\":null}\n\n",
            "MODEL_PROVIDER_ERROR",
        ),
        (
            "data: {\"error\":{\"message\":\"invalid_api_key\"}}\n\n",
            "MODEL_PROVIDER_ERROR",
        ),
    ] {
        exchange(http(200, "text/event-stream", body), 7, expected);
    }
}
