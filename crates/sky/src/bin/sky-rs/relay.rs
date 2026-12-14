//! The remote side of Sky stdio v1. No API credentials travel in these frames.
use super::util;
use sky::json::{self, JsonValue};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

type Reply = Result<(u16, Vec<u8>), String>;
type Turn = (Vec<u8>, mpsc::Sender<Reply>);
pub struct Relay(mpsc::SyncSender<Turn>);

fn object(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn next(input: &mut impl BufRead, n: u64) -> Result<JsonValue, String> {
    let mut data = Vec::new();
    input
        .take(32769)
        .read_until(b'\n', &mut data)
        .map_err(|_| "RPC read failed")?;
    if data.len() > 32768 || data.last() != Some(&b'\n') {
        return Err("Invalid relay framing".into());
    }
    let text = std::str::from_utf8(&data).map_err(|_| "Invalid relay JSON")?;
    let value: JsonValue = json::parse_control(text).map_err(|_| "Invalid relay JSON")?;
    let version = value.get("v").and_then(JsonValue::as_u64);
    let number = value.get("n").and_then(JsonValue::as_u64);
    if version != Some(1) || number != Some(n) {
        return Err("Mismatched relay frame".into());
    }
    Ok(value)
}

fn exactly_keys(value: &JsonValue, count: usize) -> bool {
    value.as_object().is_some_and(|rows| rows.len() == count)
}

fn frame_number(value: &JsonValue, key: &str) -> Option<u64> {
    value.get(key).and_then(JsonValue::as_u64)
}

fn turn(root: &Path, n: u64, raw: &[u8], input: &mut impl BufRead) -> Reply {
    let stem = root.join(format!("{n:04}"));
    let write = |suffix: &str, b: &[u8]| util::write_new(&stem.with_extension(suffix), b, 0o600);
    let hash = sky::sha256::hex(raw);
    write("request.json", raw)?;
    let intent = object(vec![
        ("n", JsonValue::Number(n.to_string())),
        ("request_sha256", JsonValue::String(hash.clone())),
        ("request_bytes", JsonValue::Number(raw.len().to_string())),
        ("retry", JsonValue::Bool(false)),
        ("credential_scope", JsonValue::String("none_in_rpc".into())),
    ]);
    write("intent.json", json::stringify(&intent).as_bytes())?;
    let request = object(vec![
        ("v", JsonValue::Number("1".into())),
        ("type", JsonValue::String("request".into())),
        ("n", JsonValue::Number(n.to_string())),
        (
            "body_b64",
            JsonValue::String(sky::b64::encode_standard(raw)),
        ),
        ("sha256", JsonValue::String(hash)),
    ]);
    {
        let mut out = io::stdout().lock();
        writeln!(out, "{}", json::stringify(&request))
            .and_then(|_| out.flush())
            .map_err(|_| "RPC write failed")?;
    }
    let headers = next(input, n)?;
    let status = frame_number(&headers, "status")
        .filter(|n| (200..=599).contains(n))
        .ok_or("Invalid relay status")? as u16;
    let header_keys_valid = headers
        .get("headers")
        .and_then(JsonValue::as_object)
        .is_some_and(|rows| {
            rows.iter().all(|(key, value)| {
                matches!(
                    key.as_str(),
                    "content-type" | "x-request-id" | "x-omniroute-request-id"
                ) && value
                    .as_str()
                    .is_some_and(|s| s.len() <= 1024 && !s.chars().any(char::is_control))
            })
        });
    if headers.get("type").and_then(JsonValue::as_str) != Some("headers")
        || !exactly_keys(&headers, 5)
        || !header_keys_valid
    {
        return Err("Invalid relay headers".into());
    }
    let mut body = Vec::new();
    let mut seq = 0u64;
    loop {
        let frame = next(input, n)?;
        let kind = frame.get("type").and_then(JsonValue::as_str);
        if kind == Some("end") {
            let digest = sky::sha256::hex(&body);
            if !exactly_keys(&frame, 5)
                || frame_number(&frame, "bytes") != Some(body.len() as u64)
                || frame.get("sha256").and_then(JsonValue::as_str) != Some(digest.as_str())
            {
                return Err("Relay response digest mismatch".into());
            }
            write("sse", &body)?;
            let receipt = object(vec![
                ("n", JsonValue::Number(n.to_string())),
                ("http_status", JsonValue::Number(status.to_string())),
                ("response_bytes", JsonValue::Number(body.len().to_string())),
                ("response_sha256", JsonValue::String(digest)),
                ("chunks", JsonValue::Number(seq.to_string())),
                ("rpc_complete", JsonValue::Bool(true)),
                ("authoritative_usage", JsonValue::Bool(false)),
            ]);
            write("receipt.json", json::stringify(&receipt).as_bytes())?;
            return Ok((status, body));
        }
        if kind != Some("chunk")
            || frame_number(&frame, "seq") != Some(seq)
            || !exactly_keys(&frame, 5)
        {
            return Err("Invalid chunk sequence".into());
        }
        let chunk = sky::b64::decode_standard(
            frame
                .get("data_b64")
                .and_then(JsonValue::as_str)
                .ok_or("Missing chunk")?,
        )
        .map_err(|_| "Invalid relay base64")?;
        if chunk.is_empty() || chunk.len() > 8192 || body.len() + chunk.len() > 16 * 1024 * 1024 {
            return Err("Relay size limit".into());
        }
        body.extend(chunk);
        seq += 1;
    }
}

impl Relay {
    pub fn new(root: PathBuf) -> Result<Self, String> {
        Self::with_reader(root, io::stdin())
    }
    pub fn with_reader(root: PathBuf, reader: impl Read + Send + 'static) -> Result<Self, String> {
        util::ensure_dir(&root, 0o700)?;
        let (tx, rx) = mpsc::sync_channel::<Turn>(1);
        std::thread::spawn(move || {
            let mut input = io::BufReader::new(reader);
            for (index, (data, reply)) in rx.into_iter().enumerate().take(32) {
                let n = index as u64 + 1;
                let outcome = turn(&root, n, &data, &mut input);
                let failed = outcome.is_err();
                let _ = reply.send(outcome);
                if failed {
                    break;
                }
            }
        });
        Ok(Self(tx))
    }

    pub fn request(&self, body: Vec<u8>) -> Result<(u16, Vec<u8>), u16> {
        if body.len() > sky::model_client::MAX_REQUEST_BODY_BYTES {
            return Err(413);
        }
        let (tx, rx) = mpsc::channel();
        self.0.try_send((body, tx)).map_err(|_| 502u16)?;
        rx.recv().map_err(|_| 502u16)?.map_err(|_| 502)
    }
}
