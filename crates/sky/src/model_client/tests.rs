// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::request::{escaped_string_size, validate_json_number};
use super::*;

#[test]
fn route_receipt_effort_matches_the_serialized_field() {
    let base = r#""base_url":"http://127.0.0.1:1/v1","model":"fixture","api_key_env":"TEST_KEY","max_output_tokens":128"#;
    let empty = JsonValue::Array(Vec::new());
    for (extra, requested, wire, source) in [
        ("", "none", Some("none"), "legacy_unknown"),
        (
            r#", "omit_none_effort":true"#,
            "none",
            None,
            "provider_default",
        ),
        (
            r#", "omit_none_effort":true"#,
            "high",
            Some("high"),
            "legacy_unknown",
        ),
        (
            r#", "omit_none_effort":true, "reasoning_profile":{"supported_efforts":["low"]}"#,
            "none",
            Some("low"),
            "ladder_ceiling",
        ),
    ] {
        let cfg = Config::parse(&format!("{{{base}{extra}}}")).unwrap();
        let receipt = cfg.resolve_effort(Some(requested));
        assert_eq!(receipt.effort, wire);
        assert_eq!(receipt.source, source);
        let mut body = String::new();
        serialize_chat_body_into(&mut body, "fixture", &empty, &empty, 128, receipt.effort);
        let request = crate::json::parse(&body).unwrap();
        assert_eq!(
            request.get("reasoning_effort").and_then(JsonValue::as_str),
            wire
        );
    }
}

#[test]
fn test_overlap_matcher_positive_negative() {
    let key = b"SECRET_API_KEY";
    let mut matcher = StreamingKeyMatcher::new(key);
    // Positive: key spans across chunks
    assert!(matcher.feed(b"data: Hello SEC").is_ok());
    assert!(matcher.feed(b"RET_API_").is_ok());
    let res = matcher.feed(b"KEY and more");
    assert_eq!(res.unwrap_err(), ERR_SECRET_LEAK);

    // Negative: overlap prefix resets correctly
    let mut matcher2 = StreamingKeyMatcher::new(key);
    assert!(matcher2.feed(b"data: Hello SECR").is_ok());
    assert!(matcher2.feed(b"OTHER_WORDS").is_ok());
    assert!(matcher2.feed(b"KEY_NOT_FULL").is_ok());
}

#[test]
fn test_escaped_size_vs_stringify() {
    let sample = "Test \n \t \r \x0c \x08 \" \\ \u{001b} emoji: 🚀 привет";
    let calc_sz = escaped_string_size(sample).unwrap();
    let str_val = JsonValue::String(sample.to_string());
    let serialized = crate::json::stringify(&str_val);
    assert_eq!(calc_sz, serialized.len());

    let model = "test-model";
    let messages = JsonValue::Array(vec![JsonValue::Object(vec![
        (
            "content".to_string(),
            JsonValue::String("hello \n world".to_string()),
        ),
        ("role".to_string(), JsonValue::String("user".to_string())),
    ])]);
    let tools = JsonValue::Array(vec![]);
    let computed = calculate_request_body_size(model, &messages, &tools, 100, Some("low")).unwrap();

    let root_fields = vec![
        ("model".to_string(), JsonValue::String(model.to_string())),
        ("messages".to_string(), messages.clone()),
        ("tools".to_string(), tools.clone()),
        ("stream".to_string(), JsonValue::Bool(true)),
        (
            "stream_options".to_string(),
            JsonValue::Object(vec![("include_usage".to_string(), JsonValue::Bool(true))]),
        ),
        (
            "max_tokens".to_string(),
            JsonValue::Number("100".to_string()),
        ),
        (
            "reasoning_effort".to_string(),
            JsonValue::String("low".to_string()),
        ),
    ];
    let serialized_body = crate::json::stringify(&JsonValue::Object(root_fields));
    assert_eq!(computed, serialized_body.len());
}

#[test]
fn test_malformed_number_and_combined_root_bound() {
    assert!(validate_json_number("012").is_err());
    assert!(validate_json_number("+12").is_err());
    assert!(validate_json_number("12.").is_err());
    assert!(validate_json_number(".12").is_err());
    assert!(validate_json_number("1e").is_err());
    assert!(validate_json_number("1e+").is_err());
    assert!(validate_json_number("12,3").is_err());
    assert!(validate_json_number("12.3").is_ok());
    assert!(validate_json_number("-0.5e-10").is_ok());

    // Bounded check oversize
    let large_str = "a".repeat(MAX_REQUEST_BODY_BYTES + 1);
    let msgs = JsonValue::Array(vec![JsonValue::String(large_str)]);
    assert!(calculate_request_body_size("m", &msgs, &JsonValue::Array(vec![]), 10, None).is_err());
}

#[test]
fn test_credential_in_string_key_number_preclone() {
    let key = "MY_SECRET_KEY_123";

    // Credential in string
    let msg_str = JsonValue::Array(vec![JsonValue::String(format!("prefix_{}_suffix", key))]);
    assert_eq!(
        validate_request_input("model", &msg_str, &JsonValue::Array(vec![]), 10, None, key)
            .unwrap_err(),
        ERR_SECRET_LEAK
    );

    // Credential in object key
    let msg_key = JsonValue::Array(vec![JsonValue::Object(vec![(
        format!("key_{}", key),
        JsonValue::String("val".to_string()),
    )])]);
    assert_eq!(
        validate_request_input("model", &msg_key, &JsonValue::Array(vec![]), 10, None, key)
            .unwrap_err(),
        ERR_SECRET_LEAK
    );

    // Credential in Number variant
    // Number validation fails first if key isn't a valid number, but if key is numeric:
    let num_key = "1234567";
    let msg_num_leak = JsonValue::Array(vec![JsonValue::Number("1234567".to_string())]);
    assert_eq!(
        validate_request_input(
            "model",
            &msg_num_leak,
            &JsonValue::Array(vec![]),
            10,
            None,
            num_key
        )
        .unwrap_err(),
        ERR_SECRET_LEAK
    );

    // Model contains key
    let clean_msgs = JsonValue::Array(vec![JsonValue::String("hello".to_string())]);
    assert_eq!(
        validate_request_input(
            &format!("model-{}", key),
            &clean_msgs,
            &JsonValue::Array(vec![]),
            10,
            None,
            key
        )
        .unwrap_err(),
        ERR_SECRET_LEAK
    );
}

#[test]
fn test_live_deadline_connect_timeout_classification() {
    let cancel = AtomicBool::new(false);
    let now = Instant::now();
    // Live deadline: 10 seconds in the future
    let deadline = now + Duration::from_secs(10);
    let err = std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out");

    // Single connect timeout with live deadline must be classified as NETWORK_ERROR, not DEADLINE_EXCEEDED
    assert_eq!(map_io_error(err, &cancel, deadline), ERR_NETWORK_ERROR);

    // Expired deadline: 10 seconds in the past
    let expired_deadline = now - Duration::from_secs(10);
    let err2 = std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out");
    assert_eq!(
        map_io_error(err2, &cancel, expired_deadline),
        ERR_DEADLINE_EXCEEDED
    );

    // Cancelled
    cancel.store(true, Ordering::Relaxed);
    let err3 = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
    assert_eq!(map_io_error(err3, &cancel, deadline), ERR_CANCELLED);
}

// Exact copy of the pre-optimization serializer: scalars and object keys
// went through crate::json::stringify, allocating a temporary String each,
// and the request body was assembled by deep-cloning messages and tools
// into a root JsonValue::Object. Kept as the reference oracle proving the
// optimized streaming serializer emits byte-identical request bodies.
fn legacy_serialize_into(value: &JsonValue, out: &mut String) {
    match value {
        JsonValue::Null | JsonValue::Bool(_) | JsonValue::Number(_) | JsonValue::String(_) => {
            out.push_str(&crate::json::stringify(value));
        }
        JsonValue::Array(arr) => {
            out.push('[');
            for (i, v) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                legacy_serialize_into(v, out);
            }
            out.push(']');
        }
        JsonValue::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&crate::json::stringify(&JsonValue::String(k.clone())));
                out.push(':');
                legacy_serialize_into(v, out);
            }
            out.push('}');
        }
    }
}

pub(crate) fn legacy_chat_body(
    model: &str,
    messages: &JsonValue,
    tools: &JsonValue,
    max_output_tokens: u64,
    reasoning_effort: Option<&str>,
) -> String {
    let mut root_fields = vec![
        ("model".to_string(), JsonValue::String(model.to_string())),
        ("messages".to_string(), messages.clone()),
        ("tools".to_string(), tools.clone()),
        ("stream".to_string(), JsonValue::Bool(true)),
        (
            "stream_options".to_string(),
            JsonValue::Object(vec![("include_usage".to_string(), JsonValue::Bool(true))]),
        ),
        (
            "max_tokens".to_string(),
            JsonValue::Number(max_output_tokens.to_string()),
        ),
    ];
    if let Some(effort) = reasoning_effort {
        root_fields.push((
            "reasoning_effort".to_string(),
            JsonValue::String(effort.to_string()),
        ));
    }
    let body_json = JsonValue::Object(root_fields);
    let mut out = String::new();
    legacy_serialize_into(&body_json, &mut out);
    out
}

pub(crate) fn synthetic_history(turns: usize) -> JsonValue {
    let mut items = vec![
            JsonValue::Object(vec![
                ("role".to_string(), JsonValue::String("system".to_string())),
                ("content".to_string(), JsonValue::String("System workflow:\n- Carry out requested coding changes.\n- café unicode 🚀 control\ttab".to_string())),
            ]),
            JsonValue::Object(vec![
                ("role".to_string(), JsonValue::String("user".to_string())),
                ("content".to_string(), JsonValue::String("Task contract data:\n{\"goal\":\"fix\"}".to_string())),
            ]),
        ];
    for turn in 0..turns {
        let mut assistant = vec![
            (
                "role".to_string(),
                JsonValue::String("assistant".to_string()),
            ),
            (
                "content".to_string(),
                if turn % 3 == 0 {
                    JsonValue::Null
                } else {
                    JsonValue::String(format!(
                        "progress note {turn} with \"quotes\" and \\backslash"
                    ))
                },
            ),
            (
                "tool_calls".to_string(),
                JsonValue::Array(vec![JsonValue::Object(vec![
                    ("id".to_string(), JsonValue::String(format!("call_{turn}"))),
                    (
                        "type".to_string(),
                        JsonValue::String("function".to_string()),
                    ),
                    (
                        "function".to_string(),
                        JsonValue::Object(vec![
                            (
                                "name".to_string(),
                                JsonValue::String("code_read".to_string()),
                            ),
                            (
                                "arguments".to_string(),
                                JsonValue::String(format!(
                                    "{{\"path\":\"src/file_{turn}.rs\",\"start\":{turn}}}"
                                )),
                            ),
                        ]),
                    ),
                ])]),
            ),
        ];
        if turn % 2 == 0 {
            assistant.push((
                "reasoning_content".to_string(),
                JsonValue::String(format!("reasoning {turn} \u{0000}\u{001f} control chars")),
            ));
        }
        items.push(JsonValue::Object(assistant));
        items.push(JsonValue::Object(vec![
                ("role".to_string(), JsonValue::String("tool".to_string())),
                ("tool_call_id".to_string(), JsonValue::String(format!("call_{turn}"))),
                ("content".to_string(), JsonValue::String(format!("{{\"id\":\"call_{turn}\",\"ok\":true,\"text\":\"{}\",\"nested\":[1,2.5,true,null]}}", "x".repeat(200 + turn)))),
            ]));
    }
    JsonValue::Array(items)
}

pub(crate) fn synthetic_tools() -> JsonValue {
    JsonValue::Array(vec![JsonValue::Object(vec![
        (
            "type".to_string(),
            JsonValue::String("function".to_string()),
        ),
        (
            "function".to_string(),
            JsonValue::Object(vec![
                (
                    "name".to_string(),
                    JsonValue::String("code_read".to_string()),
                ),
                (
                    "description".to_string(),
                    JsonValue::String("Read a file — unicode ✓ \"quoted\" key".to_string()),
                ),
                (
                    "parameters".to_string(),
                    JsonValue::Object(vec![
                        ("type".to_string(), JsonValue::String("object".to_string())),
                        (
                            "properties".to_string(),
                            JsonValue::Object(vec![
                                (
                                    "path".to_string(),
                                    JsonValue::Object(vec![(
                                        "type".to_string(),
                                        JsonValue::String("string".to_string()),
                                    )]),
                                ),
                                (
                                    "odd\"key\n".to_string(),
                                    JsonValue::Object(vec![(
                                        "type".to_string(),
                                        JsonValue::String("number".to_string()),
                                    )]),
                                ),
                            ]),
                        ),
                        (
                            "required".to_string(),
                            JsonValue::Array(vec![JsonValue::String("path".to_string())]),
                        ),
                    ]),
                ),
            ]),
        ),
    ])])
}

#[test]
fn test_chat_body_byte_identical_to_object_graph_path() {
    let tools = synthetic_tools();
    let empty_tools = JsonValue::Array(vec![]);
    for (label, messages, tools, effort) in [
        ("minimal", synthetic_history(0), empty_tools.clone(), None),
        ("effort", synthetic_history(1), tools.clone(), Some("low")),
        (
            "fifty-turn",
            synthetic_history(50),
            tools.clone(),
            Some("high"),
        ),
        (
            "no-effort-fifty",
            synthetic_history(50),
            tools.clone(),
            None,
        ),
    ] {
        for max_tokens in [
            1u64,
            4096,
            12000,
            DEFAULT_MAX_OUTPUT_TOKENS,
            MAX_OUTPUT_TOKENS_CEILING,
        ] {
            let legacy =
                legacy_chat_body("test-model/x-y:z", &messages, &tools, max_tokens, effort);
            let mut direct = String::new();
            serialize_chat_body_into(
                &mut direct,
                "test-model/x-y:z",
                &messages,
                &tools,
                max_tokens,
                effort,
            );
            assert_eq!(legacy, direct, "{label}/{max_tokens}: wire bytes diverged");
            assert_eq!(legacy.len(), direct.len());
            let computed = calculate_request_body_size(
                "test-model/x-y:z",
                &messages,
                &tools,
                max_tokens,
                effort,
            )
            .unwrap();
            assert_eq!(
                computed,
                direct.len(),
                "{label}/{max_tokens}: precomputed size diverged"
            );
        }
    }
}

#[test]
fn test_chat_body_byte_identity_escape_matrix() {
    // Every escaping branch: quotes, backslash, the five short escapes,
    // other control characters as \u00xx, multi-byte UTF-8, keys escaped.
    let tricky = "q\" bs\\ \x08 \t \n \x0C \r \u{0000}\u{0001}\u{001f} é😀 café";
    let messages = JsonValue::Array(vec![JsonValue::Object(vec![
        (tricky.to_string(), JsonValue::String(tricky.to_string())),
        (
            "arr".to_string(),
            JsonValue::Array(vec![
                JsonValue::Null,
                JsonValue::Bool(true),
                JsonValue::Bool(false),
                JsonValue::Number("-0.5e-10".to_string()),
                JsonValue::String(String::new()),
                JsonValue::Array(vec![]),
                JsonValue::Object(vec![]),
            ]),
        ),
    ])]);
    for effort in [None, Some("max")] {
        let legacy = legacy_chat_body("m", &messages, &tricky_tools(), 7, effort);
        let mut direct = String::new();
        serialize_chat_body_into(&mut direct, "m", &messages, &tricky_tools(), 7, effort);
        assert_eq!(legacy, direct);
        assert_eq!(
            calculate_request_body_size("m", &messages, &tricky_tools(), 7, effort).unwrap(),
            direct.len()
        );
    }

    fn tricky_tools() -> JsonValue {
        JsonValue::Array(vec![JsonValue::Object(vec![(
            "k\u{0000}\"".to_string(),
            JsonValue::String("v\u{0001}\\".to_string()),
        )])])
    }
}

fn decode_all(decoder_input_chunks: &[&[u8]]) -> (Vec<crate::sse::Event>, Result<(), String>) {
    let mut decoder = sse::Decoder::model_stream();
    let mut events = Vec::new();
    for chunk in decoder_input_chunks {
        match decoder.push(chunk) {
            Ok(evs) => events.extend(evs),
            Err(e) => return (events, Err(e)),
        }
    }
    let finish = decoder.finish();
    (events, finish)
}

#[test]
fn test_sse_decoder_events_equal_for_all_three_endings() {
    let lf: &[u8] = b"event: custom\ndata: line1\ndata: line2\n\ndata: second\n\n";
    let mut crlf = Vec::new();
    let mut cr_only = Vec::new();
    for (i, byte) in lf.iter().enumerate() {
        if *byte == b'\n' {
            crlf.push(b'\r');
            crlf.push(b'\n');
            cr_only.push(b'\r');
        } else {
            crlf.push(*byte);
            cr_only.push(*byte);
        }
        let _ = i;
    }
    let mut all_events = Vec::new();
    for stream in [lf, crlf.as_slice(), cr_only.as_slice()] {
        let (events, finish) = decode_all(&[stream]);
        assert!(finish.is_ok(), "finish failed: {:?}", finish);
        all_events.push(events);
    }
    assert_eq!(all_events[0], all_events[1], "LF vs CRLF events diverged");
    assert_eq!(
        all_events[0], all_events[2],
        "LF vs CR-only events diverged"
    );
    assert_eq!(all_events[0].len(), 2);
    assert_eq!(all_events[0][0].data, "line1\nline2");
    assert_eq!(all_events[0][0].event, Some("custom".to_string()));
    assert_eq!(all_events[0][1].data, "second");
}

#[test]
fn test_sse_decoder_cr_only_fragmented_byte_by_byte() {
    let stream: &[u8] = b"event: foo\rdata: bar\r\rdata: baz\r\r";
    let chunks: Vec<&[u8]> = stream.chunks(1).collect();
    let (events, finish) = decode_all(&chunks);
    assert!(finish.is_ok());
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event, Some("foo".to_string()));
    assert_eq!(events[0].data, "bar");
    assert_eq!(events[1].data, "baz");
}

#[test]
fn test_sse_decoder_crlf_split_across_chunk_boundary() {
    // The CR of every CRLF pair ends one chunk; its LF starts the next.
    let (events, finish) = decode_all(&[b"data: x\r", b"\n\r", b"\n"]);
    assert!(finish.is_ok());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, "x");
}

#[test]
fn test_sse_decoder_cr_truncation_strictness_preserved() {
    // A bare CR now terminates the final line per spec, but a missing
    // blank-line dispatch is still truncation, exactly as before.
    let (events, finish) = decode_all(&[b"data: unfinished\r"]);
    assert!(events.is_empty());
    assert_eq!(finish.unwrap_err(), "STREAM_TRUNCATED");
}
