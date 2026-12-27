//! One authenticated loopback route per worker. Only this process holds the upstream key.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use sky::json::{self, JsonValue};

use super::net;

const MAX_HEADER: usize = 16 * 1024;
const MAX_REQUEST: usize = 1_024_000;
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
const MAX_TURNS: usize = 32;
// Matches the worker's standard turn budget: the bridge must not cut off a
// turn the worker would still accept. Python left direct gateways unwrapped,
// so the effective ceiling there was the same worker deadline.
const TURN_TIMEOUT: Duration = Duration::from_secs(600);
const LOCAL_TIMEOUT: Duration = Duration::from_secs(10);

pub const LOOPBACK_RESPONSES: &str = "loopback-responses";

pub fn endpoint(base: &str, provider: &str) -> Result<net::Url, String> {
    let invalid = if provider == LOOPBACK_RESPONSES {
        "Expected a loopback gateway base URL without userinfo, query or fragment"
    } else {
        "Expected an HTTPS provider base URL without userinfo, query or fragment"
    };
    // Python parity (beta/custom_provider.py:40-42): plain HTTP upstreams are
    // allowed only for loopback hosts; everything remote requires HTTPS.
    if base.contains('?') {
        return Err(invalid.into());
    }
    let suffix = if provider == LOOPBACK_RESPONSES {
        "responses"
    } else {
        "chat/completions"
    };
    let url =
        net::parse_url(&format!("{}/{suffix}", base.trim_end_matches('/'))).map_err(|_| invalid)?;
    if provider == LOOPBACK_RESPONSES && !url.is_loopback() {
        return Err("loopback-responses requires a loopback gateway base URL".into());
    }
    if !url.https && !url.is_loopback() {
        return Err(invalid.into());
    }
    Ok(url)
}

enum Upstream {
    Remote(net::Url, String, Option<String>, Option<String>),
    Responses(ResponsesEndpoint),
    Relay(super::relay::Relay),
}

enum ResponsesEndpoint {
    ChatGpt(PathBuf),
    Gateway(net::Url, String),
}

impl Upstream {
    fn omit_none_effort(&self) -> bool {
        matches!(self, Self::Remote(..))
    }

    fn prompt_cache_key(&self) -> Option<&str> {
        match self {
            Self::Remote(_, _, _, cache_key) => cache_key.as_deref(),
            _ => None,
        }
    }
}

/// Generate a per-bridge random hex identifier stable for one worker conversation
/// that reveals nothing about the run or the credential.
fn random_conversation_id() -> Option<String> {
    let mut bytes = [0u8; 16];
    sky::secutil::fill_random(&mut bytes).ok()?;
    Some(sky::sha256::hex(&bytes))
}

/// Standard OpenAI `prompt_cache_key` keeps KV-cache affinity across turns on
/// `api.openai.com` and local OpenAI-compatible gateways without sending an
/// unrecognized field to unrelated third-party providers.
fn supports_openai_prompt_cache_key(url: &net::Url, provider: &str) -> bool {
    provider != "opencode-go"
        && (url.host.eq_ignore_ascii_case("api.openai.com") || url.is_loopback())
}

/// OpenCode Go routes and prompt-caches per conversation and rejects a request
/// without a stable conversation identifier ("MissingSessionID"). One bridge
/// serves one conversation, so a per-bridge random id is stable for routing and
/// reveals nothing about the run or the credential.
fn open_code_session() -> Option<String> {
    random_conversation_id()
}

pub struct Bridge {
    pub trace: Arc<std::sync::OnceLock<PathBuf>>,
    pub url: String,
    pub token: String,
    pub omit_none_effort: bool,
    pub(super) port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake the accept loop instead of waiting out its poll interval.
        if let Ok(mut hint) = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)) {
            let _ = hint.write_all(b"X");
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Bridge {
    pub fn relay(root: PathBuf, model: &str) -> Result<Self, String> {
        Self::listen(
            Upstream::Relay(super::relay::Relay::new(root)?),
            model,
            Duration::from_secs(600),
        )
    }

    pub fn ssh_relay(
        root: PathBuf,
        model: &str,
        reader: impl Read + Send + 'static,
    ) -> Result<Self, String> {
        Self::listen(
            Upstream::Relay(super::relay::Relay::with_reader(root, reader)?),
            model,
            TURN_TIMEOUT,
        )
    }

    pub fn chatgpt(base: PathBuf, model: &str, seconds: u64) -> Result<Self, String> {
        let route = ResponsesEndpoint::ChatGpt(base);
        Self::listen(
            Upstream::Responses(route),
            model,
            Duration::from_secs(seconds),
        )
    }

    pub fn start(base: &str, model: &str, key_env: &str, provider: &str) -> Result<Self, String> {
        let secret = std::env::var(key_env).map_err(|_| "Missing provider credential")?;
        Self::with_secret(base, model, secret, provider)
    }
    pub fn with_secret(
        base: &str,
        model: &str,
        secret: String,
        provider: &str,
    ) -> Result<Self, String> {
        let upstream = endpoint(base, provider)?;
        if secret.is_empty() || secret.len() > 4096 || !secret.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err("Invalid provider credential".into());
        }
        if provider == LOOPBACK_RESPONSES {
            let route = ResponsesEndpoint::Gateway(upstream, secret);
            return Self::listen(Upstream::Responses(route), model, TURN_TIMEOUT);
        }
        let session = (provider == "opencode-go")
            .then(open_code_session)
            .flatten();
        let prompt_cache_key = supports_openai_prompt_cache_key(&upstream, provider)
            .then(random_conversation_id)
            .flatten();
        Self::listen(
            Upstream::Remote(upstream, secret, session, prompt_cache_key),
            model,
            TURN_TIMEOUT,
        )
    }

    fn listen(upstream: Upstream, model: &str, budget: Duration) -> Result<Self, String> {
        let mut bytes = [0; 32];
        sky::secutil::fill_random(&mut bytes).map_err(|_| "Cannot generate bridge credential")?;
        let token = sky::sha256::hex(&bytes);
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| "Cannot bind worker route")?;
        listener
            .set_nonblocking(true)
            .map_err(|_| "Cannot configure worker route")?;
        let port = listener
            .local_addr()
            .map_err(|_| "Missing worker route address")?
            .port();
        let bearer = format!("Bearer {token}");
        let omit_none_effort = upstream.omit_none_effort();
        let model = model.to_owned();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let trace = Arc::new(std::sync::OnceLock::new());
        let server_trace = Arc::clone(&trace);
        let thread = std::thread::Builder::new()
            .name("sky-provider-bridge".into())
            .spawn(move || {
                serve(
                    listener,
                    &bearer,
                    &model,
                    upstream,
                    budget,
                    flag,
                    server_trace,
                )
            })
            .map_err(|_| "Cannot start provider bridge")?;
        Ok(Self {
            url: format!("http://127.0.0.1:{port}/v1"),
            token,
            trace,
            omit_none_effort,
            port,
            stop,
            thread: Some(thread),
        })
    }
}

fn serve(
    listener: TcpListener,
    bearer: &str,
    model: &str,
    upstream: Upstream,
    budget: Duration,
    stop: Arc<AtomicBool>,
    trace: Arc<std::sync::OnceLock<PathBuf>>,
) {
    // The conversation and turn counter are shared: Responses continuity is
    // per-bridge, and the turn budget is global. Connections themselves run
    // on their own threads so a stalled or idle peer cannot starve the worker.
    let shared = Arc::new(std::sync::Mutex::new((
        super::responses::Conversation::default(),
        0usize,
    )));
    let upstream = Arc::new(upstream);
    let bearer = Arc::new(bearer.to_string());
    let model = Arc::new(model.to_string());
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let accepted = listener.accept();
        let socket = match accepted {
            Ok((socket, _)) => socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(15));
                continue;
            }
            Err(_) => return,
        };
        let shared = shared.clone();
        let upstream = upstream.clone();
        let bearer = bearer.clone();
        let model = model.clone();
        let trace = Arc::clone(&trace);
        std::thread::spawn(move || {
            serve_connection(
                socket,
                &bearer,
                &model,
                &upstream,
                budget,
                &shared,
                trace.get().map(PathBuf::as_path),
            );
        });
    }
}

fn serve_connection(
    mut socket: TcpStream,
    bearer: &str,
    model: &str,
    upstream: &Upstream,
    budget: Duration,
    shared: &std::sync::Mutex<(super::responses::Conversation, usize)>,
    trace: Option<&std::path::Path>,
) {
    // BSD sockets can inherit O_NONBLOCK from the listening socket. This peer
    // uses blocking HTTP reads, including when a header arrives in fragments.
    if socket.set_nonblocking(false).is_err()
        || socket.set_read_timeout(Some(LOCAL_TIMEOUT)).is_err()
        || socket.set_write_timeout(Some(LOCAL_TIMEOUT)).is_err()
    {
        return;
    }
    // Keep the custom-provider wire convention for bridge clients that send
    // an explicit "none". The native worker applies it before logging the route.
    let strip_reasoning = upstream.omit_none_effort();
    let prompt_cache_key = upstream.prompt_cache_key();
    let body = match read_request(
        &mut socket,
        bearer,
        model,
        strip_reasoning,
        prompt_cache_key,
    ) {
        Ok(body) => body,
        Err(code) => {
            reject(&mut socket, code);
            return;
        }
    };
    if matches!(upstream, Upstream::Remote(..)) {
        let mut guard = match shared.lock() {
            Ok(guard) => guard,
            Err(_) => {
                reject(&mut socket, 502);
                return;
            }
        };
        let (_, turns) = &mut *guard;
        if *turns >= MAX_TURNS {
            reject(&mut socket, 429);
            return;
        }
        *turns += 1;
    }
    // Once streaming starts, a failure must leave the message incomplete.
    // Never turn a truncated response into a successful zero-sized final chunk.
    let deadline = Instant::now() + budget;
    match upstream {
        Upstream::Remote(url, secret, session, _) => {
            let _ = forward(url, secret, session.as_deref(), body, &mut socket, deadline);
        }
        Upstream::Responses(endpoint) => {
            let result = {
                let mut guard = match shared.lock() {
                    Ok(guard) => guard,
                    Err(_) => {
                        reject(&mut socket, 502);
                        return;
                    }
                };
                let (conversation, turns) = &mut *guard;
                if *turns >= MAX_TURNS {
                    reject(&mut socket, 429);
                    return;
                }
                *turns += 1;
                match endpoint {
                    ResponsesEndpoint::ChatGpt(base) => {
                        conversation.turn(base, &body, deadline, trace)
                    }
                    ResponsesEndpoint::Gateway(url, key) => {
                        conversation.gateway_turn(url, key, &body, deadline, trace)
                    }
                }
            };
            match result {
                Ok((status, wire)) => {
                    let header = format!(
                        "HTTP/1.1 {status} Response\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        wire.len()
                    );
                    let _ = socket
                        .write_all(header.as_bytes())
                        .and_then(|_| socket.write_all(&wire));
                }
                Err(code) => reject(&mut socket, code),
            }
        }
        Upstream::Relay(relay) => {
            {
                let mut guard = match shared.lock() {
                    Ok(guard) => guard,
                    Err(_) => {
                        reject(&mut socket, 502);
                        return;
                    }
                };
                let (_, turns) = &mut *guard;
                if *turns >= MAX_TURNS {
                    reject(&mut socket, 429);
                    return;
                }
                *turns += 1;
            }
            match relay.request(body) {
                Ok((status, wire)) => {
                    let header = format!(
                        "HTTP/1.1 {status} Response\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                        wire.len()
                    );
                    let _ = socket
                        .write_all(header.as_bytes())
                        .and_then(|_| socket.write_all(&wire));
                }
                Err(code) => reject(&mut socket, code),
            }
        }
    }
}

fn read_request(
    socket: &mut TcpStream,
    bearer: &str,
    model: &str,
    strip_reasoning: bool,
    prompt_cache_key: Option<&str>,
) -> Result<Vec<u8>, u16> {
    let head = net::read_request_head(socket, MAX_HEADER).map_err(|_| 400u16)?;
    if head.method != "POST" || head.path != "/v1/chat/completions" {
        return Err(400);
    }
    let mut authorized = None;
    let mut length = None;
    for (name, value) in &head.headers {
        if name == "authorization" {
            if authorized.is_some() {
                return Err(400);
            }
            authorized = Some(sky::secutil::ct_eq(bearer.as_bytes(), value));
        } else if name == "content-length" {
            if length.is_some() || !value.iter().all(u8::is_ascii_digit) {
                return Err(400);
            }
            length = Some(
                std::str::from_utf8(value)
                    .ok()
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or(400u16)?,
            );
        } else if name == "transfer-encoding" {
            return Err(400);
        }
    }
    if authorized != Some(true) {
        return Err(403);
    }
    let length = length
        .filter(|n| (1..=MAX_REQUEST).contains(n))
        .ok_or(400u16)?;
    let mut body = head.rest;
    if body.len() > length {
        return Err(400);
    }
    while body.len() < length {
        let mut buf = [0u8; 8192];
        let want = (length - body.len()).min(buf.len());
        let n = socket.read(&mut buf[..want]).map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        body.extend_from_slice(&buf[..n]);
    }
    let text = std::str::from_utf8(&body).map_err(|_| 400u16)?;
    let request = json::parse_control(text).map_err(|_| 400u16)?;
    if request.get("model").and_then(JsonValue::as_str) != Some(model)
        || request.get("stream").and_then(JsonValue::as_bool) != Some(true)
    {
        return Err(400);
    }
    let drop_none_effort = strip_reasoning
        && request.get("reasoning_effort").and_then(JsonValue::as_str) == Some("none");
    let inject_cache_key = prompt_cache_key.filter(|_| request.get("prompt_cache_key").is_none());
    if drop_none_effort || inject_cache_key.is_some() {
        let JsonValue::Object(mut fields) = request else {
            return Err(400);
        };
        if drop_none_effort {
            fields.retain(|(key, _)| key != "reasoning_effort");
        }
        if let Some(cache_key) = inject_cache_key {
            fields.push((
                "prompt_cache_key".to_string(),
                JsonValue::String(cache_key.to_string()),
            ));
        }
        return Ok(json::stringify(&JsonValue::Object(fields)).into_bytes());
    }
    Ok(body)
}

fn reject(socket: &mut TcpStream, code: u16) {
    let headers =
        format!("HTTP/1.1 {code} Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = socket.write_all(headers.as_bytes());
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum StreamId {
    All,
    Content,
    Reasoning,
    ToolId(u64),
    ToolName(u64),
    ToolArguments(u64),
    ToolArgumentsDecoded(u64),
}

#[derive(Clone, Copy)]
enum EscapeState {
    Normal,
    Escape,
    Unicode { value: u32, remaining: usize },
}

// Incrementally applies JSON string escapes in tool-argument text. The worker
// parses that text as a second JSON document, so the outer SSE decode alone is
// not the layer at which an escaped credential becomes contiguous. Non-ASCII
// scalar values collapse to one non-ASCII sentinel: provider keys are ASCII,
// and the exact multi-byte shape of non-key text cannot affect that match.
struct JsonEscapeDecoder {
    state: EscapeState,
}

impl JsonEscapeDecoder {
    fn new() -> Self {
        JsonEscapeDecoder {
            state: EscapeState::Normal,
        }
    }

    fn feed(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        let mut index = 0usize;
        while index < input.len() {
            let byte = input[index];
            index += 1;
            match self.state {
                EscapeState::Normal => {
                    if byte == b'\\' {
                        self.state = EscapeState::Escape;
                    } else {
                        out.push(byte);
                    }
                }
                EscapeState::Escape => {
                    self.state = EscapeState::Normal;
                    match byte {
                        b'"' | b'\\' | b'/' => out.push(byte),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            self.state = EscapeState::Unicode {
                                value: 0,
                                remaining: 4,
                            };
                        }
                        _ => {
                            out.push(b'\\');
                            out.push(byte);
                        }
                    }
                }
                EscapeState::Unicode {
                    mut value,
                    mut remaining,
                } => {
                    let digit = match byte {
                        b'0'..=b'9' => Some((byte - b'0') as u32),
                        b'a'..=b'f' => Some((byte - b'a' + 10) as u32),
                        b'A'..=b'F' => Some((byte - b'A' + 10) as u32),
                        _ => None,
                    };
                    if let Some(digit) = digit {
                        value = (value << 4) | digit;
                        remaining -= 1;
                        if remaining == 0 {
                            if value < 0x80 {
                                out.push(value as u8);
                            } else {
                                out.push(0xff);
                            }
                            self.state = EscapeState::Normal;
                        } else {
                            self.state = EscapeState::Unicode { value, remaining };
                        }
                    } else {
                        // Invalid argument JSON cannot produce a decoded
                        // successful tool call. Keep a non-ASCII barrier here;
                        // the unmodified argument stream is still scanned.
                        out.push(0xff);
                        self.state = EscapeState::Normal;
                        index -= 1;
                    }
                }
            }
        }
        out
    }
}

struct LogicalStream<'a> {
    matcher: sky::secutil::SecretMatcher<'a>,
    bytes: usize,
}

impl<'a> LogicalStream<'a> {
    fn new(key: &'a str) -> Self {
        LogicalStream {
            matcher: sky::secutil::SecretMatcher::new(key.as_bytes()),
            bytes: 0,
        }
    }
}

struct PendingSegment {
    bytes: Vec<u8>,
    raw_end: usize,
    stream_ends: BTreeMap<StreamId, usize>,
}

// The semantic scan covers every string value in every data-event JSON object,
// recursively in document order: delta content and role, reasoning fields,
// tool-call ids/names/arguments, finish reasons, usage metadata and unknown
// string fields alike. Object keys are keys, not values, and [DONE] is a
// control sentinel rather than model content. In addition to that all-values
// stream, fields the worker concatenates are scanned as independent channels:
// delta content, reasoning/reasoning_content, per-tool-call id/name, raw tool
// arguments, and tool arguments after their second JSON-string decode. The
// independent channels keep ignorable noise strings inserted between two
// content or argument fragments from breaking the semantic match.
// Pending segments and the current partial segment partition unreleased input,
// so retained SSE bytes stay within the same MAX_RESPONSE cap as before; only
// one bounded event is materialized as JSON at a time.
struct SseSecretScanner<'a> {
    key: &'a str,
    raw_matcher: sky::secutil::SecretMatcher<'a>,
    logical: BTreeMap<StreamId, LogicalStream<'a>>,
    argument_decoders: BTreeMap<u64, JsonEscapeDecoder>,
    decoder: sky::sse::Decoder,
    pending: VecDeque<PendingSegment>,
    current: Vec<u8>,
    blank_line: bool,
    previous_cr: bool,
    line_bytes: usize,
    bom_done: bool,
    bom_matched: usize,
    received: usize,
    holdback: usize,
}

impl<'a> SseSecretScanner<'a> {
    fn new(key: &'a str) -> Self {
        let mut logical = BTreeMap::new();
        logical.insert(StreamId::All, LogicalStream::new(key));
        SseSecretScanner {
            key,
            raw_matcher: sky::secutil::SecretMatcher::new(key.as_bytes()),
            logical,
            argument_decoders: BTreeMap::new(),
            decoder: sky::sse::Decoder::model_stream(),
            pending: VecDeque::new(),
            current: Vec::new(),
            blank_line: true,
            previous_cr: false,
            line_bytes: 0,
            bom_done: false,
            bom_matched: 0,
            received: 0,
            holdback: key.len().saturating_sub(1),
        }
    }

    fn push(&mut self, chunk: &[u8]) -> Result<Vec<Vec<u8>>, ()> {
        if self
            .received
            .checked_add(chunk.len())
            .is_none_or(|total| total > MAX_RESPONSE)
        {
            return Err(());
        }
        // Keep the wire-format scan as a second layer: it catches the key in
        // comments, field names, framing or other non-value positions. Bytes
        // are not released until both this scan and every affected decoded
        // stream have enough lookahead to rule out a boundary-crossing match.
        if !self.raw_matcher.feed(chunk) {
            return Err(());
        }
        for &byte in chunk {
            self.received += 1;
            self.current.push(byte);
            if !self.bom_done {
                const BOM: [u8; 3] = [0xef, 0xbb, 0xbf];
                if byte == BOM[self.bom_matched] {
                    self.bom_matched += 1;
                    if self.bom_matched == BOM.len() {
                        self.bom_done = true;
                    }
                    continue;
                }
                for _ in 0..self.bom_matched {
                    if self.line_bytes >= sky::sse::MAX_MODEL_LINE_BYTES {
                        return Err(());
                    }
                    self.line_bytes += 1;
                }
                if self.bom_matched != 0 {
                    self.blank_line = false;
                }
                self.bom_done = true;
            }
            if self.previous_cr {
                self.previous_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if matches!(byte, b'\r' | b'\n') {
                self.previous_cr = byte == b'\r';
                if self.blank_line {
                    let segment = std::mem::take(&mut self.current);
                    self.complete_segment(segment, false)?;
                }
                self.blank_line = true;
                self.line_bytes = 0;
            } else {
                if self.line_bytes >= sky::sse::MAX_MODEL_LINE_BYTES {
                    return Err(());
                }
                self.line_bytes += 1;
                self.blank_line = false;
            }
        }
        Ok(self.drain_cleared())
    }

    fn finish(&mut self) -> Result<Vec<Vec<u8>>, ()> {
        if !self.current.is_empty() {
            let segment = std::mem::take(&mut self.current);
            self.complete_segment(segment, true)?;
        } else {
            self.decoder.finish().map_err(|_| ())?;
        }
        // No later byte can complete any matcher now. If no scan fired, the
        // retained suffix is safe to release.
        let pending = std::mem::take(&mut self.pending);
        Ok(pending.into_iter().map(|segment| segment.bytes).collect())
    }

    fn complete_segment(&mut self, bytes: Vec<u8>, finalize: bool) -> Result<(), ()> {
        let raw_end = self.received;
        let stream_ends = self.scan_segment(&bytes, finalize)?;
        self.pending.push_back(PendingSegment {
            bytes,
            raw_end,
            stream_ends,
        });
        Ok(())
    }

    fn scan_segment(
        &mut self,
        bytes: &[u8],
        finalize: bool,
    ) -> Result<BTreeMap<StreamId, usize>, ()> {
        // A complete segment ends at the first blank SSE line, so it can
        // contain at most one dispatch. Feeding complete segments to one
        // persistent decoder preserves the worker's BOM, line-ending, data
        // cap and truncation semantics without copying its event parser.
        let events = self.decoder.push(bytes).map_err(|_| ())?;
        if finalize {
            self.decoder.finish().map_err(|_| ())?;
        }
        if events.len() > 1 {
            return Err(());
        }
        let mut touched = BTreeMap::new();
        if let Some(event) = events.first()
            && event.data != "[DONE]"
        {
            let error_frame = event.event.as_deref() == Some("error");
            let document = json::parse_model_event(&event.data);
            // The worker treats a named SSE error frame as terminal control
            // plane and never JSON-assembles its payload. Preserve that
            // behavior for opaque payloads, but still scan a payload that
            // does happen to be a JSON object.
            if !error_frame && document.is_err() {
                return Err(());
            }
            if let Ok(document) = document {
                if document.as_object().is_none() {
                    if !error_frame {
                        return Err(());
                    }
                } else if !scan_strings(&document, self, &mut touched)
                    || !scan_delta_channels(&document, self, &mut touched)
                {
                    return Err(());
                }
            }
        }
        let mut ends = BTreeMap::new();
        for (stream, bytes) in touched {
            if bytes != 0 {
                let end = self.logical.get(&stream).ok_or(())?.bytes;
                ends.insert(stream, end);
            }
        }
        Ok(ends)
    }

    fn feed_stream(
        &mut self,
        stream: StreamId,
        bytes: &[u8],
        touched: &mut BTreeMap<StreamId, usize>,
    ) -> bool {
        if bytes.is_empty() {
            return true;
        }
        if !self.logical.contains_key(&stream) {
            self.logical.insert(stream, LogicalStream::new(self.key));
        }
        let state = self.logical.get_mut(&stream).expect("logical stream");
        state.bytes += bytes.len();
        *touched.entry(stream).or_insert(0) += bytes.len();
        state.matcher.feed(bytes)
    }

    fn drain_cleared(&mut self) -> Vec<Vec<u8>> {
        let mut cleared = Vec::new();
        while let Some(segment) = self.pending.front() {
            let raw_clear = self.received - segment.raw_end >= self.holdback;
            let logical_clear = segment.stream_ends.iter().all(|(stream, end)| {
                self.logical
                    .get(stream)
                    .is_some_and(|state| state.bytes - end >= self.holdback)
            });
            if !raw_clear || !logical_clear {
                break;
            }
            let segment = self.pending.pop_front().expect("front segment");
            cleared.push(segment.bytes);
        }
        cleared
    }
}

fn scan_strings(
    value: &JsonValue,
    scanner: &mut SseSecretScanner<'_>,
    touched: &mut BTreeMap<StreamId, usize>,
) -> bool {
    match value {
        JsonValue::String(text) => scanner.feed_stream(StreamId::All, text.as_bytes(), touched),
        JsonValue::Array(items) => {
            for item in items {
                if !scan_strings(item, scanner, touched) {
                    return false;
                }
            }
            true
        }
        JsonValue::Object(fields) => {
            for (_, value) in fields {
                if !scan_strings(value, scanner, touched) {
                    return false;
                }
            }
            true
        }
        _ => true,
    }
}

fn scan_delta_channels(
    document: &JsonValue,
    scanner: &mut SseSecretScanner<'_>,
    touched: &mut BTreeMap<StreamId, usize>,
) -> bool {
    let Some(choices) = document.get("choices").and_then(JsonValue::as_array) else {
        return true;
    };
    for choice in choices {
        let Some(delta) = choice.get("delta").and_then(JsonValue::as_object) else {
            continue;
        };
        for (field, value) in delta {
            match field.as_str() {
                "content" => {
                    if let Some(text) = value.as_str()
                        && !scanner.feed_stream(StreamId::Content, text.as_bytes(), touched)
                    {
                        return false;
                    }
                }
                "reasoning" | "reasoning_content" => {
                    if let Some(text) = value.as_str()
                        && !scanner.feed_stream(StreamId::Reasoning, text.as_bytes(), touched)
                    {
                        return false;
                    }
                }
                "tool_calls" => {
                    if let Some(calls) = value.as_array() {
                        for call in calls {
                            if !scan_tool_call_channels(call, scanner, touched) {
                                return false;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    true
}

fn scan_tool_call_channels(
    call: &JsonValue,
    scanner: &mut SseSecretScanner<'_>,
    touched: &mut BTreeMap<StreamId, usize>,
) -> bool {
    let Some(index) = call
        .get("index")
        .and_then(JsonValue::as_u64)
        .filter(|index| *index < sky::stream_turn::MAX_TOOL_CALLS as u64)
    else {
        return true;
    };
    if let Some(text) = call.get("id").and_then(JsonValue::as_str)
        && !scanner.feed_stream(StreamId::ToolId(index), text.as_bytes(), touched)
    {
        return false;
    }
    if let Some(function) = call.get("function").and_then(JsonValue::as_object) {
        for (field, value) in function {
            let stream = match field.as_str() {
                "name" => StreamId::ToolName(index),
                "arguments" => StreamId::ToolArguments(index),
                _ => continue,
            };
            if let Some(text) = value.as_str() {
                if !scanner.feed_stream(stream, text.as_bytes(), touched) {
                    return false;
                }
                if stream == StreamId::ToolArguments(index) {
                    let decoded = {
                        let decoder = scanner
                            .argument_decoders
                            .entry(index)
                            .or_insert_with(JsonEscapeDecoder::new);
                        decoder.feed(text.as_bytes())
                    };
                    if !scanner.feed_stream(
                        StreamId::ToolArgumentsDecoded(index),
                        &decoded,
                        touched,
                    ) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Upstream request headers. `x-opencode-session` goes out only for the
/// provider that requires it (OpenCode Go); other gateways get the plain
/// OpenAI-compatible set. Clients are also asked to identify themselves.
fn request_headers(key: &str, session: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![
        ("authorization".to_string(), format!("Bearer {key}")),
        ("content-type".to_string(), "application/json".to_string()),
        ("accept".to_string(), "text/event-stream".to_string()),
        (
            "user-agent".to_string(),
            format!("sky-rs/{}", env!("CARGO_PKG_VERSION")),
        ),
    ];
    if let Some(session) = session {
        headers.push(("x-opencode-session".to_string(), session.to_string()));
    }
    headers
}

fn forward(
    endpoint: &net::Url,
    key: &str,
    session: Option<&str>,
    body: Vec<u8>,
    socket: &mut TcpStream,
    deadline: Instant,
) -> Result<(), ()> {
    let headers = request_headers(key, session);
    let mut response = match net::exchange("POST", endpoint, &headers, &body, deadline) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("bridge forward exchange error: {} {:?}", e.detail, e.fault);
            let code = match e.fault {
                net::Fault::Timeout => 504,
                net::Fault::Connect => 503,
                net::Fault::Protocol => 502,
            };
            reject(socket, code);
            return Err(());
        }
    };
    if response.status != 200 {
        eprintln!("bridge forward upstream status {}", response.status);
        // Forward the numeric status alone; the upstream body may be private.
        reject(socket, response.status);
        return Err(());
    }
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").map_err(|_| ())?;
    let mut scanner = SseSecretScanner::new(key);
    loop {
        let chunk = match response.read_chunk() {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(_) => return Err(()),
        };
        for segment in scanner.push(&chunk)? {
            write_chunk(socket, &segment)?;
        }
    }
    for segment in scanner.finish()? {
        write_chunk(socket, &segment)?;
    }
    socket.write_all(b"0\r\n\r\n").map_err(|_| ())
}

fn write_chunk(socket: &mut TcpStream, bytes: &[u8]) -> Result<(), ()> {
    if !bytes.is_empty() {
        socket
            .write_all(format!("{:x}\r\n", bytes.len()).as_bytes())
            .and_then(|_| socket.write_all(bytes))
            .and_then(|_| socket.write_all(b"\r\n"))
            .map_err(|_| ())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk-live-SECRET123456789";

    #[test]
    fn worker_bridge_accepts_a_loopback_provider_with_a_path_prefix() {
        let base = "http://127.0.0.1:8123/team/v1";
        let url = endpoint(base, "custom").unwrap();
        assert_eq!(url.path, "/team/v1/chat/completions");
        // A missing credential is checked after parsing the actual worker route.
        assert_eq!(
            Bridge::start(
                base,
                "fixture",
                "SKY_TEST_ABSENT_NESTED_ROUTE_KEY",
                "custom"
            )
            .err()
            .unwrap(),
            "Missing provider credential"
        );
    }

    #[test]
    fn session_header_is_sent_only_for_opencode_go() {
        let plain = request_headers(KEY, None);
        assert!(
            !plain.iter().any(|(name, _)| name == "x-opencode-session"),
            "custom providers must not see the OpenCode Go header"
        );
        let go = request_headers(KEY, Some("conv-1"));
        assert!(
            go.iter()
                .any(|(name, value)| name == "x-opencode-session" && value == "conv-1")
        );
        assert!(
            go.iter()
                .any(|(name, value)| name == "user-agent" && value.starts_with("sky-rs/"))
        );
    }

    #[test]
    fn open_code_session_is_stable_within_one_bridge() {
        let first = open_code_session().expect("session id");
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    fn collect_scanner_output(
        scanner: &mut SseSecretScanner<'_>,
        wire: &[u8],
        chunk_size: usize,
    ) -> Result<Vec<u8>, ()> {
        let mut out = Vec::new();
        for chunk in wire.chunks(chunk_size) {
            for segment in scanner.push(chunk)? {
                out.extend_from_slice(&segment);
            }
        }
        for segment in scanner.finish()? {
            out.extend_from_slice(&segment);
        }
        Ok(out)
    }

    #[test]
    fn scanner_handles_all_sse_terminators_across_chunks() {
        for separator in ["\r", "\n", "\r\n"] {
            let wire = format!(
                "data: {{\"choices\":[]}}{separator}{separator}data: [DONE]{separator}{separator}"
            );
            for chunk_size in [1, 2, 7, wire.len()] {
                assert_eq!(
                    collect_scanner_output(
                        &mut SseSecretScanner::new(KEY),
                        wire.as_bytes(),
                        chunk_size
                    )
                    .unwrap(),
                    wire.as_bytes()
                );
            }
        }
    }

    #[test]
    fn decoded_scan_catches_key_split_across_deltas_before_forwarding() {
        let first = br#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"sk-live-SECRET"},"finish_reason":null}]}

"#;
        let second = br#"data: {"choices":[{"index":0,"delta":{"content":"123456789"},"finish_reason":"stop"}]}

"#;
        let mut scanner = SseSecretScanner::new(KEY);
        for chunk in first.chunks(5) {
            assert!(scanner.push(chunk).unwrap().is_empty());
        }
        let mut detected = false;
        for chunk in second.chunks(5) {
            if scanner.push(chunk).is_err() {
                detected = true;
                break;
            }
        }
        assert!(detected);
    }

    #[test]
    fn decoded_scan_catches_unicode_escaped_key() {
        let event = br#"data: {"choices":[{"index":0,"delta":{"content":"sk-live-SECRE\u0054123456789"},"finish_reason":"stop"}]}

"#;
        assert!(
            !event
                .windows(KEY.len())
                .any(|window| window == KEY.as_bytes())
        );
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(event).is_err());
    }

    #[test]
    fn benign_events_pass_byte_for_byte() {
        let first = br#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"benign "},"finish_reason":null}]}

"#;
        let second =
            br#"data: {"choices":[{"index":0,"delta":{"content":"answer"},"finish_reason":"stop"}]}

"#;
        let done = b"data: [DONE]\n\n";
        let comment = b": keepalive\n\n";
        let mut wire = Vec::new();
        wire.extend_from_slice(comment);
        wire.extend_from_slice(first);
        wire.extend_from_slice(second);
        wire.extend_from_slice(done);
        let mut scanner = SseSecretScanner::new(KEY);
        assert_eq!(collect_scanner_output(&mut scanner, &wire, 7), Ok(wire));
    }

    #[test]
    fn decoded_scan_catches_key_spanning_tool_argument_boundary() {
        let first = br#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","id":"call_1","function":{"name":"code_write","arguments":"{\"token\":\"sk-live-SECRET","pad":"aa"}}]},"finish_reason":null}]}

"#;
        let second = br#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"pad":"bb","arguments":"123456789\"}"}}]},"finish_reason":"tool_calls"}]}

"#;
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(first).unwrap().is_empty());
        assert!(scanner.push(second).is_err());
    }

    #[test]
    fn tool_argument_scan_decodes_nested_unicode_escape_across_fragments() {
        let first = br#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","id":"call_1","function":{"name":"code_write","arguments":"{\"token\":\"sk-live-SECRE\\u00"}}]},"finish_reason":null}]}

"#;
        let second = br#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"54123456789\"}"}}]},"finish_reason":"tool_calls"}]}

"#;
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(first).unwrap().is_empty());
        assert!(scanner.push(second).is_err());
    }

    #[test]
    fn content_channel_is_not_broken_by_ignorable_noise_strings() {
        let first = br#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"sk-live-SECRET","pad":"aa"},"finish_reason":null}]}

"#;
        let second = br#"data: {"choices":[{"index":0,"delta":{"pad":"bb","content":"123456789"},"finish_reason":"stop"}]}

"#;
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(first).unwrap().is_empty());
        assert!(scanner.push(second).is_err());
    }

    #[test]
    fn accepted_peer_waits_for_fragmented_http_headers() {
        use std::{
            io::{Read, Write},
            net::{TcpListener, TcpStream},
            sync::Mutex,
            thread,
            time::Duration,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(address).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client
            .write_all(b"POST /v1/chat/completions HTTP/1.1\r\n")
            .unwrap();
        let (peer, _) = listener.accept().unwrap();
        // Reproduce BSD inheritance on all test platforms.
        peer.set_nonblocking(true).unwrap();
        let serving = thread::spawn(move || {
            let state = Mutex::new((Default::default(), 0));
            let route = super::ResponsesEndpoint::ChatGpt(std::path::PathBuf::new());
            super::serve_connection(
                peer,
                "Bearer fixture",
                "fixture",
                &super::Upstream::Responses(route),
                Duration::from_secs(5),
                &state,
                None,
            );
        });
        thread::sleep(Duration::from_millis(50));
        client.write_all(b"Content-Length: 2\r\n\r\n{}").unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        serving.join().unwrap();
        assert!(response.starts_with(b"HTTP/1.1 403"));
    }

    #[test]
    fn crlf_events_pass_byte_for_byte() {
        let mut wire = b"\xef\xbb\xbf".to_vec();
        wire.extend_from_slice(b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\r\n\r\ndata: [DONE]\r\n\r\n");
        let mut scanner = SseSecretScanner::new(KEY);
        assert_eq!(collect_scanner_output(&mut scanner, &wire, 4), Ok(wire));
    }

    #[test]
    fn large_encrypted_reasoning_preserves_the_following_tool_call() {
        let metadata = format!(
            r#"{{"choices":[{{"index":0,"delta":{{"reasoning_details":[{{"type":"reasoning.encrypted","data":"{}"}}]}}}}]}}"#,
            "a".repeat(466_290),
        );
        let call = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#;
        let wire = format!("data: {metadata}\n\ndata: {call}\n\ndata: [DONE]\n\n");
        let forwarded =
            collect_scanner_output(&mut SseSecretScanner::new(KEY), wire.as_bytes(), 8192).unwrap();
        assert_eq!(forwarded.len(), wire.len());
        assert!(forwarded == wire.as_bytes());
        let mut decoder = sky::sse::Decoder::model_stream();
        let mut assembler = sky::stream_turn::Assembler::new();
        for event in decoder.push(&forwarded).unwrap() {
            assembler.accept(event).unwrap();
        }
        decoder.finish().unwrap();
        let turn = assembler.finish().unwrap();
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].name, "read");
        assert!(turn.reasoning_content.is_none());
    }

    #[test]
    fn truncated_and_oversized_events_fail_closed() {
        let truncated = br#"data: {"x":"ok"}"#;
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(truncated).is_ok());
        assert!(scanner.finish().is_err());

        let oversized = format!(
            "data: {{\"x\":\"{}\"}}\n\n",
            "x".repeat(sky::sse::MAX_DATA_BYTES + 1)
        )
        .into_bytes();
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(&oversized).is_err());

        let unterminated_line = vec![b'x'; sky::sse::MAX_MODEL_LINE_BYTES + 1];
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(&unterminated_line).is_err());
    }

    #[test]
    fn error_control_payloads_keep_their_worker_semantics() {
        let opaque = b"event: error\ndata: provider exploded\n\n";
        let mut scanner = SseSecretScanner::new(KEY);
        assert_eq!(
            collect_scanner_output(&mut scanner, opaque, 5),
            Ok(opaque.to_vec())
        );

        let escaped_json = br#"event: error
data: {"message":"sk-live-SECRE\u0054123456789"}

"#;
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(escaped_json).is_err());
    }

    #[test]
    fn raw_scan_still_catches_contiguous_key_outside_json_values() {
        let wire = format!(": {KEY}\n\n").into_bytes();
        let mut scanner = SseSecretScanner::new(KEY);
        assert!(scanner.push(&wire).is_err());
    }

    #[test]
    fn malformed_events_fail_closed() {
        let mut invalid_utf8 = b"data: {\"x\":\"ok".to_vec();
        invalid_utf8.push(0xff);
        invalid_utf8.extend_from_slice(b"\"}\n\n");
        let invalid_json = br#"data: {"x":"oops"

"#
        .to_vec();
        for wire in [invalid_utf8, invalid_json] {
            let mut scanner = SseSecretScanner::new(KEY);
            assert!(scanner.push(&wire).is_err());
        }
    }

    #[test]
    fn openai_prompt_cache_key_is_scoped_to_openai_and_loopback_gateways() {
        let openai = net::parse_url("https://api.openai.com/v1/chat/completions").unwrap();
        let loopback = net::parse_url("http://127.0.0.1:8080/v1/chat/completions").unwrap();
        let third_party = net::parse_url("https://api.deepseek.com/v1/chat/completions").unwrap();
        let opencode = net::parse_url("https://opencode.ai/zen/go/v1/chat/completions").unwrap();

        assert!(supports_openai_prompt_cache_key(&openai, "openai"));
        assert!(supports_openai_prompt_cache_key(&loopback, "custom"));
        assert!(!supports_openai_prompt_cache_key(&third_party, "custom"));
        assert!(!supports_openai_prompt_cache_key(&opencode, "opencode-go"));
        assert!(!supports_openai_prompt_cache_key(&loopback, "opencode-go"));
    }

    #[test]
    fn read_request_injects_prompt_cache_key_when_missing_and_preserves_existing() {
        use std::io::Write;
        use std::net::{TcpListener, TcpStream};

        let send_and_read = |payload: &str, cache_key: Option<&str>| -> Vec<u8> {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let mut client = TcpStream::connect(addr).unwrap();
            let raw = format!(
                "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer tok\r\nContent-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            );
            client.write_all(raw.as_bytes()).unwrap();
            let (mut peer, _) = listener.accept().unwrap();
            read_request(&mut peer, "Bearer tok", "gpt-test", true, cache_key).unwrap()
        };

        let injected = send_and_read(
            r#"{"model":"gpt-test","stream":true,"reasoning_effort":"none","messages":[]}"#,
            Some("cache-key-123"),
        );
        let parsed = json::parse_control(std::str::from_utf8(&injected).unwrap()).unwrap();
        assert_eq!(
            parsed.get("prompt_cache_key").and_then(JsonValue::as_str),
            Some("cache-key-123")
        );
        assert!(parsed.get("reasoning_effort").is_none());

        let preserved = send_and_read(
            r#"{"model":"gpt-test","stream":true,"prompt_cache_key":"caller-key","messages":[]}"#,
            Some("cache-key-123"),
        );
        let parsed_preserved =
            json::parse_control(std::str::from_utf8(&preserved).unwrap()).unwrap();
        assert_eq!(
            parsed_preserved
                .get("prompt_cache_key")
                .and_then(JsonValue::as_str),
            Some("caller-key")
        );

        let untouched_in = r#"{"model":"gpt-test","stream":true,"messages":[]}"#;
        let untouched = send_and_read(untouched_in, None);
        assert_eq!(untouched, untouched_in.as_bytes());
    }
}
