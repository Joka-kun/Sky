// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Newline-delimited JSON-RPC shared by fixed-policy and session MCP.
//! A bad frame produces one error response, not a server shutdown.
use super::object;
use crate::json::{JsonValue, parse_control as parse_json};
use std::io::{self, BufRead, Read};
const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub fn negotiate_protocol(requested: Option<&str>) -> &str {
    requested
        .filter(|version| PROTOCOLS.contains(version))
        .unwrap_or(PROTOCOLS[0])
}

pub const MAX_MESSAGE_BYTES: usize = 131_072;
pub struct RpcRequest {
    pub id: Option<JsonValue>,
    pub method: String,
    pub params: JsonValue,
}

pub(super) fn validate_envelope(value: JsonValue) -> Result<RpcRequest, String> {
    if value.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0")
        || value.get("method").and_then(JsonValue::as_str).is_none()
    {
        return Err("Invalid JSON-RPC request".into());
    }
    // The parser rejects duplicate keys. Move large params into the request instead
    // of cloning the entire object tree on every incoming tool call.
    let JsonValue::Object(fields) = value else {
        return Err("Invalid JSON-RPC request".into());
    };
    let mut method = String::new();
    let mut params = JsonValue::Object(Vec::new());
    let mut id = JsonValue::Null;
    for (name, value) in fields {
        match (name.as_str(), value) {
            ("method", JsonValue::String(text)) => method = text,
            ("params", value) => params = value,
            ("id", value) => id = value,
            _ => {}
        }
    }
    if params.as_object().is_none() {
        return Err("Expected object params".into());
    }
    let id = match id {
        JsonValue::Null => None,
        id @ JsonValue::String(_) => Some(id),
        id @ JsonValue::Number(_) if id.as_integer_lexeme().is_some() => Some(id),
        _ => return Err("Invalid JSON-RPC id".into()),
    };
    Ok(RpcRequest { id, method, params })
}

pub struct Frame {
    pub bytes: Vec<u8>,
    pub oversized: bool,
}

pub fn read_frame(reader: &mut impl BufRead) -> io::Result<Option<Frame>> {
    let mut bytes = Vec::new();
    let n = reader
        .take(MAX_MESSAGE_BYTES as u64 + 1)
        .read_until(b'\n', &mut bytes)?;
    if n == 0 {
        return Ok(None);
    }
    if n > MAX_MESSAGE_BYTES && !bytes.ends_with(b"\n") {
        // Drop the rest of this line without buffering it or parsing a second frame.
        reader.skip_until(b'\n')?;
    }
    Ok(Some(Frame {
        oversized: bytes.len() > MAX_MESSAGE_BYTES,
        bytes,
    }))
}

pub fn error_response(id: JsonValue, code: i32, message: &str) -> JsonValue {
    object(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", id),
        (
            "error",
            object(vec![
                ("code", JsonValue::Number(code.to_string())),
                ("message", JsonValue::String(message.into())),
            ]),
        ),
    ])
}

pub fn result_response(id: JsonValue, result: JsonValue) -> JsonValue {
    object(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", id),
        ("result", result),
    ])
}

/// One raw client frame becomes either a validated request or the exact
/// JSON-RPC error response the client is owed; malformed input is never fatal.
pub fn parse_frame(frame: &Frame) -> Result<RpcRequest, JsonValue> {
    if frame.oversized || frame.bytes.last() != Some(&b'\n') {
        return Err(error_response(
            JsonValue::Null,
            -32700,
            "MCP message exceeds the framing limit",
        ));
    }
    let text = std::str::from_utf8(&frame.bytes)
        .map_err(|_| error_response(JsonValue::Null, -32700, "Parse error"))?;
    let value =
        parse_json(text).map_err(|_| error_response(JsonValue::Null, -32700, "Parse error"))?;
    validate_envelope(value).map_err(|message| error_response(JsonValue::Null, -32600, &message))
}
