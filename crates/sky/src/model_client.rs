// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub const ERR_MODEL_AUTH_ERROR: &str = "MODEL_AUTH_ERROR";
pub const ERR_MODEL_RATE_LIMITED: &str = "MODEL_RATE_LIMITED";
pub const ERR_MODEL_PROVIDER_UNAVAILABLE: &str = "MODEL_PROVIDER_UNAVAILABLE";
pub const ERR_MODEL_HTTP_ERROR: &str = "MODEL_HTTP_ERROR";
pub const ERR_MODEL_PROVIDER_ERROR: &str = "MODEL_PROVIDER_ERROR";

/// Only symbolic decoder errors belong in local receipts. Allow the
/// known UTF-8 code without admitting arbitrary numbers or response text.
pub fn valid_protocol_reason(reason: &str) -> bool {
    reason == "INVALID_UTF8"
        || ((1..=64).contains(&reason.len())
            && reason.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
}

fn protocol_failure(stage: &str, reason: &str) -> String {
    let reason = if valid_protocol_reason(reason) {
        reason
    } else {
        "UNKNOWN"
    };
    eprintln!(
        "{{\"event\":\"model_protocol_failure\",\"stage\":\"{stage}\",\"reason\":\"{reason}\"}}"
    );
    ERR_PROTOCOL_ERROR.to_string()
}

fn map_stream_turn_error(error: &str) -> String {
    match error {
        ERR_MODEL_AUTH_ERROR | ERR_MODEL_RATE_LIMITED => error.to_string(),
        "MODEL_ERROR" => ERR_MODEL_PROVIDER_ERROR.to_string(),
        _ => protocol_failure("stream_event", error),
    }
}

fn map_http_decode_error(decoder: &crate::http_body::Decoder, error: &str) -> String {
    // Classify only fully validated error responses. Keep upstream text private.
    if error != crate::http_body::HTTP_STATUS_ERROR {
        return protocol_failure("http_framing", error);
    }
    if let Some(status) = decoder.status() {
        eprintln!("{{\"event\":\"model_http_status\",\"status\":{status}}}");
    }
    match decoder.status() {
        Some(401 | 403) => ERR_MODEL_AUTH_ERROR,
        Some(429) => ERR_MODEL_RATE_LIMITED,
        Some(500..=599) => ERR_MODEL_PROVIDER_UNAVAILABLE,
        Some(100..=199 | 201..=499) => ERR_MODEL_HTTP_ERROR,
        _ => ERR_PROTOCOL_ERROR,
    }
    .to_string()
}
use crate::http_body;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::json::JsonValue;
use crate::sse;
use crate::stream_turn::{Assembler, Turn};
#[cfg(test)]
mod alloc_measurement;
mod config;
mod deadline;
mod request;
#[cfg(test)]
mod tests;
pub use config::{Config, valid_model_name};
pub use deadline::Deadline;
#[cfg(test)]
use request::calculate_request_body_size;
use request::{serialize_chat_body_into, serialize_request, validate_request_input};
pub const MAX_REQUEST_BODY_BYTES: usize = 768_000;
pub const ERR_INVALID_CONFIG: &str = "INVALID_CONFIG";
/// Per response, including any reasoning tokens. Saved settings take precedence.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 24_000;
pub const MAX_OUTPUT_TOKENS_CEILING: u64 = 64_000;
pub const ERR_INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";
pub const ERR_MISSING_CREDENTIAL: &str = "MISSING_CREDENTIAL";
pub const ERR_INVALID_CREDENTIAL: &str = "INVALID_CREDENTIAL";
pub const ERR_REQUEST_OVERSIZE: &str = "REQUEST_OVERSIZE";
pub const ERR_SECRET_LEAK: &str = "SECRET_LEAK";
pub const ERR_CANCELLED: &str = "CANCELLED";
pub const ERR_DEADLINE_EXCEEDED: &str = "DEADLINE_EXCEEDED";
pub const ERR_NETWORK_ERROR: &str = "NETWORK_ERROR";
pub const ERR_PROTOCOL_ERROR: &str = "PROTOCOL_ERROR";
pub struct Client {
    config: Config,
    api_key: String,
}
impl Client {
    pub(crate) fn economy(&self) -> &crate::model_economy::Policy {
        &self.config.economy
    }
    pub fn open(config: Config) -> Result<Client, String> {
        let key =
            std::env::var(&config.api_key_env).map_err(|_| ERR_MISSING_CREDENTIAL.to_string())?;
        Self::with_credential(config, key)
    }

    pub fn with_credential(config: Config, key: String) -> Result<Client, String> {
        let valid = |b: u8| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b);
        if key.is_empty() || key.len() > 4096 || !key.bytes().all(valid) {
            return Err(ERR_INVALID_CREDENTIAL.to_string());
        }
        Ok(Client {
            config,
            api_key: key,
        })
    }
    pub fn complete(
        &self,
        messages: &JsonValue,
        tools: &JsonValue,
        deadline: impl Into<Deadline>,
        cancel: &AtomicBool,
    ) -> Result<Turn, String> {
        self.complete_with_reasoning_history(messages, tools, messages, deadline, cancel)
    }
    pub fn complete_with_reasoning_history(
        &self,
        messages: &JsonValue,
        tools: &JsonValue,
        reasoning_history: &JsonValue,
        deadline: impl Into<Deadline>,
        cancel: &AtomicBool,
    ) -> Result<Turn, String> {
        let mut rejected = None;
        self.complete_with_rejected_json(
            messages,
            tools,
            reasoning_history,
            deadline,
            cancel,
            &mut rejected,
        )
        .map_err(|error| {
            if matches!(
                error.as_str(),
                crate::tool_json_recovery::INVALID_TOOL_JSON
                    | crate::tool_json_recovery::INVALID_COMPLETE_POSITION
            ) {
                ERR_PROTOCOL_ERROR.to_string()
            } else {
                error
            }
        })
    }
    pub(crate) fn complete_with_rejected_json(
        &self,
        messages: &JsonValue,
        tools: &JsonValue,
        reasoning_history: &JsonValue,
        deadline: impl Into<Deadline>,
        cancel: &AtomicBool,
        rejected: &mut Option<crate::tool_json_recovery::RejectedTurn>,
    ) -> Result<Turn, String> {
        *rejected = None;
        let deadline = deadline.into();
        check_cancel_and_deadline(cancel, deadline)?;
        let msgs_arr = messages
            .as_array()
            .ok_or_else(|| ERR_INVALID_ARGUMENT.to_string())?;
        if msgs_arr.is_empty() {
            return Err(ERR_INVALID_ARGUMENT.to_string());
        }
        let _tools_arr = tools
            .as_array()
            .ok_or_else(|| ERR_INVALID_ARGUMENT.to_string())?;
        let (requested_effort, routing_rule) = crate::reasoning_routing::choose(
            self.config.reasoning_routing,
            self.config.reasoning_effort.as_deref(),
            reasoning_history,
        );
        let resolved = self.config.resolve_effort(requested_effort);
        let effective_effort = resolved.effort;
        let body_size = validate_request_input(
            &self.config.model,
            messages,
            tools,
            self.config.max_output_tokens,
            effective_effort,
            &self.api_key,
        )?;
        let mut serialized_body = String::with_capacity(body_size);
        serialize_chat_body_into(
            &mut serialized_body,
            &self.config.model,
            messages,
            tools,
            self.config.max_output_tokens,
            effective_effort,
        );
        if serialized_body.len() > MAX_REQUEST_BODY_BYTES {
            return Err(ERR_REQUEST_OVERSIZE.to_string());
        }
        if serialized_body.contains(&self.api_key) {
            return Err(ERR_SECRET_LEAK.to_string());
        }
        let routing_receipt = JsonValue::Object(vec![
            ("event".into(), JsonValue::String("reasoning_route".into())),
            (
                "request_bytes".into(),
                JsonValue::Number(serialized_body.len().to_string()),
            ),
            ("model".into(), JsonValue::String(self.config.model.clone())),
            (
                "requested_effort".into(),
                requested_effort
                    .map(|v| JsonValue::String(v.into()))
                    .unwrap_or(JsonValue::Null),
            ),
            (
                "effective_effort".into(),
                effective_effort
                    .map(|v| JsonValue::String(v.into()))
                    .unwrap_or(JsonValue::Null),
            ),
            ("status".into(), JsonValue::String(resolved.status.into())),
            ("source".into(), JsonValue::String(resolved.source.into())),
            ("rule".into(), JsonValue::String(routing_rule.into())),
        ]);
        eprintln!("{}", serialize_request(&routing_receipt));
        crate::telemetry::emit(
            "model_request",
            &[
                ("model", JsonValue::String(self.config.model.clone())),
                (
                    "request_bytes",
                    crate::telemetry::number(serialized_body.len()),
                ),
                (
                    "effort",
                    effective_effort
                        .map(|v| JsonValue::String(v.into()))
                        .unwrap_or(JsonValue::Null),
                ),
            ],
        );
        let request_headers = format!(
            "POST /v1/chat/completions HTTP/1.1\r\n\
             Host: 127.0.0.1:{}\r\n\
             Authorization: Bearer {}\r\n\
             Content-Type: application/json\r\n\
             Accept: text/event-stream\r\n\
             Accept-Encoding: identity\r\n\
             Connection: close\r\n\
             Content-Length: {}\r\n\r\n",
            self.config.port,
            self.api_key,
            serialized_body.len()
        );
        let mut request_bytes = Vec::with_capacity(request_headers.len() + serialized_body.len());
        request_bytes.extend_from_slice(request_headers.as_bytes());
        request_bytes.extend_from_slice(serialized_body.as_bytes());
        check_cancel_and_deadline(cancel, deadline)?;
        let addr = SocketAddr::from(([127, 0, 0, 1], self.config.port));
        let connect_timeout = compute_poll_timeout(deadline)?;
        let mut stream = TcpStream::connect_timeout(&addr, connect_timeout)
            .map_err(|e| map_io_error(e, cancel, deadline))?;
        stream
            .set_nodelay(true)
            .map_err(|_| ERR_NETWORK_ERROR.to_string())?;
        check_cancel_and_deadline(cancel, deadline)?;
        let mut write_offset = 0;
        while write_offset < request_bytes.len() {
            check_cancel_and_deadline(cancel, deadline)?;
            let timeout = compute_poll_timeout(deadline)?;
            stream
                .set_write_timeout(Some(timeout))
                .map_err(|_| ERR_NETWORK_ERROR.to_string())?;
            let chunk_end = std::cmp::min(write_offset + 4096, request_bytes.len());
            let chunk = &request_bytes[write_offset..chunk_end];
            match stream.write(chunk) {
                Ok(0) => return Err(ERR_NETWORK_ERROR.to_string()),
                Ok(n) => {
                    write_offset += n;
                    check_cancel_and_deadline(cancel, deadline)?;
                }

                Err(e) => match e.kind() {
                    std::io::ErrorKind::Interrupted
                    | std::io::ErrorKind::WouldBlock
                    | std::io::ErrorKind::TimedOut => {
                        check_cancel_and_deadline(cancel, deadline)?;
                    }
                    _ => return Err(ERR_NETWORK_ERROR.to_string()),
                },
            }
        }
        check_cancel_and_deadline(cancel, deadline)?;
        loop {
            check_cancel_and_deadline(cancel, deadline)?;
            let timeout = compute_poll_timeout(deadline)?;
            stream
                .set_write_timeout(Some(timeout))
                .map_err(|_| ERR_NETWORK_ERROR.to_string())?;
            match stream.flush() {
                Ok(()) => break,
                Err(e) => match e.kind() {
                    std::io::ErrorKind::Interrupted
                    | std::io::ErrorKind::WouldBlock
                    | std::io::ErrorKind::TimedOut => {
                        check_cancel_and_deadline(cancel, deadline)?;
                    }
                    _ => return Err(ERR_NETWORK_ERROR.to_string()),
                },
            }
        }
        check_cancel_and_deadline(cancel, deadline)?;
        let mut http_decoder = http_body::Decoder::new();
        let mut sse_decoder = sse::Decoder::model_stream();
        let mut assembler = Assembler::new();
        let mut read_buf = [0u8; 8192];
        let mut key_matcher = StreamingKeyMatcher::new(self.api_key.as_bytes());
        loop {
            check_cancel_and_deadline(cancel, deadline)?;
            let timeout = compute_poll_timeout(deadline)?;
            stream
                .set_read_timeout(Some(timeout))
                .map_err(|_| ERR_NETWORK_ERROR.to_string())?;
            match stream.read(&mut read_buf) {
                Ok(0) => {
                    http_decoder
                        .finish()
                        .map_err(|error| map_http_decode_error(&http_decoder, &error))?;
                    check_cancel_and_deadline(cancel, deadline)?;
                    break;
                }
                Ok(n) => {
                    check_cancel_and_deadline(cancel, deadline)?;
                    let body_bytes = http_decoder
                        .push(&read_buf[..n])
                        .map_err(|error| map_http_decode_error(&http_decoder, &error))?;
                    key_matcher.feed(&body_bytes)?;
                    if !body_bytes.is_empty() {
                        let events = sse_decoder
                            .push(&body_bytes)
                            .map_err(|e| protocol_failure("sse_decode", &e))?;
                        for ev in events {
                            assembler
                                .accept(ev)
                                .map_err(|error| map_stream_turn_error(&error))?;
                        }
                    }
                    check_cancel_and_deadline(cancel, deadline)?;
                    if http_decoder.is_complete() {
                        break;
                    }
                }
                Err(e) => match e.kind() {
                    std::io::ErrorKind::Interrupted
                    | std::io::ErrorKind::WouldBlock
                    | std::io::ErrorKind::TimedOut => {
                        check_cancel_and_deadline(cancel, deadline)?;
                    }
                    _ => return Err(ERR_NETWORK_ERROR.to_string()),
                },
            }
        }
        match http_decoder.status() {
            Some(200) => {}
            _ => return Err(ERR_PROTOCOL_ERROR.to_string()),
        }
        if !http_decoder.is_complete() {
            return Err(ERR_PROTOCOL_ERROR.to_string());
        }
        sse_decoder
            .finish()
            .map_err(|e| protocol_failure("sse_finish", &e))?;
        #[cfg(feature = "study-json-recovery")]
        if let Some(record) = assembler.rejected_json(tools) {
            check_for_credential(record.raw_assistant(), &self.api_key)?;
            check_for_credential(&record.usage, &self.api_key)?;
            check_cancel_and_deadline(cancel, deadline)?;
            *rejected = Some(record);
            return Err(crate::tool_json_recovery::INVALID_TOOL_JSON.to_string());
        }
        #[cfg(all(
            feature = "study-json-recovery",
            feature = "study-fused-verify",
            feature = "study-batch-complete"
        ))]
        if let Some(record) = assembler
            .rejected_completion(tools)
            .map_err(|e| protocol_failure("stream_finish", e))?
        {
            check_for_credential(record.raw_assistant(), &self.api_key)?;
            check_for_credential(&record.usage, &self.api_key)?;
            check_cancel_and_deadline(cancel, deadline)?;
            *rejected = Some(record);
            return Err(crate::tool_json_recovery::INVALID_COMPLETE_POSITION.to_string());
        }
        let turn = assembler
            .finish()
            .map_err(|e| protocol_failure("stream_finish", &e))?;
        check_turn_for_secret(&turn, &self.api_key)?;
        check_cancel_and_deadline(cancel, deadline)?;
        Ok(turn)
    }
}
fn check_cancel_and_deadline(
    cancel: &AtomicBool,
    deadline: impl Into<Deadline>,
) -> Result<(), String> {
    let deadline = deadline.into();
    if cancel.load(Ordering::Relaxed) {
        return Err(ERR_CANCELLED.to_string());
    }
    if Instant::now() >= deadline {
        return Err(ERR_DEADLINE_EXCEEDED.to_string());
    }
    Ok(())
}
fn compute_poll_timeout(deadline: impl Into<Deadline>) -> Result<Duration, String> {
    let deadline = deadline.into();
    let max_poll = Duration::from_millis(200);
    match deadline {
        Deadline::Unlimited => Ok(max_poll),
        Deadline::At(at) => {
            let now = Instant::now();
            if now >= at {
                return Err(ERR_DEADLINE_EXCEEDED.to_string());
            }
            let rem = at.duration_since(now);
            Ok(std::cmp::min(rem, max_poll))
        }
    }
}
fn map_io_error(_e: std::io::Error, cancel: &AtomicBool, deadline: impl Into<Deadline>) -> String {
    let deadline = deadline.into();
    if cancel.load(Ordering::Relaxed) {
        return ERR_CANCELLED.to_string();
    }
    if Instant::now() >= deadline {
        return ERR_DEADLINE_EXCEEDED.to_string();
    }
    ERR_NETWORK_ERROR.to_string()
}

struct StreamingKeyMatcher<'a> {
    key: &'a [u8],
    matched: usize,
    lps: Vec<usize>,
}

impl<'a> StreamingKeyMatcher<'a> {
    fn new(key: &'a [u8]) -> Self {
        let mut lps = vec![0; key.len()];
        let mut len = 0;
        let mut i = 1;
        while i < key.len() {
            if key[i] == key[len] {
                len += 1;
                lps[i] = len;
                i += 1;
            } else if len != 0 {
                len = lps[len - 1];
            } else {
                lps[i] = 0;
                i += 1;
            }
        }
        StreamingKeyMatcher {
            key,
            matched: 0,
            lps,
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<(), String> {
        if self.key.is_empty() {
            return Err(ERR_SECRET_LEAK.to_string());
        }
        for &b in chunk {
            while self.matched > 0 && b != self.key[self.matched] {
                self.matched = self.lps[self.matched - 1];
            }
            if b == self.key[self.matched] {
                self.matched += 1;
                if self.matched == self.key.len() {
                    return Err(ERR_SECRET_LEAK.to_string());
                }
            }
        }
        Ok(())
    }
}
fn check_turn_for_secret(turn: &Turn, key: &str) -> Result<(), String> {
    if turn
        .reasoning_content
        .as_deref()
        .is_some_and(|text| text.contains(key))
    {
        return Err(ERR_SECRET_LEAK.to_string());
    }
    if turn.content.contains(key) {
        return Err(ERR_SECRET_LEAK.to_string());
    }
    if turn.finish_reason.contains(key) {
        return Err(ERR_SECRET_LEAK.to_string());
    }
    for tc in &turn.tool_calls {
        if tc.id.contains(key) || tc.name.contains(key) {
            return Err(ERR_SECRET_LEAK.to_string());
        }
        let args_str = crate::json::stringify(&tc.arguments);
        if args_str.contains(key) {
            return Err(ERR_SECRET_LEAK.to_string());
        }
    }
    if let Some(ref usage) = turn.usage {
        let usage_str = crate::json::stringify(usage);
        if usage_str.contains(key) {
            return Err(ERR_SECRET_LEAK.to_string());
        }
    }
    Ok(())
}
pub fn check_route(mut config: Config) -> Result<(), String> {
    config.max_output_tokens = config.max_output_tokens.min(128);
    let client = Client::open(config)?;
    let messages = crate::json::parse(r#"[{"role":"user","content":"Reply OK."}]"#)
        .expect("valid diagnostic message");
    client.complete(
        &messages,
        &JsonValue::Array(Vec::new()),
        Instant::now() + Duration::from_secs(45),
        &AtomicBool::new(false),
    )?;
    Ok(())
}

fn check_for_credential(v: &JsonValue, api_key: &str) -> Result<(), String> {
    match v {
        JsonValue::Null | JsonValue::Bool(_) => Ok(()),
        JsonValue::Number(n) => {
            if n.contains(api_key) {
                return Err(ERR_SECRET_LEAK.to_string());
            }
            Ok(())
        }
        JsonValue::String(s) => {
            if s.contains(api_key) {
                return Err(ERR_SECRET_LEAK.to_string());
            }
            Ok(())
        }
        JsonValue::Array(arr) => {
            for elem in arr {
                check_for_credential(elem, api_key)?;
            }
            Ok(())
        }
        JsonValue::Object(map) => {
            for (k, val) in map {
                if k.contains(api_key) {
                    return Err(ERR_SECRET_LEAK.to_string());
                }
                check_for_credential(val, api_key)?;
            }
            Ok(())
        }
    }
}
