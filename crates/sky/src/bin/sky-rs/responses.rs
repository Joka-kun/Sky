//! Translate a completed OpenAI Responses turn, never a provisional tool call.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use ring::digest::{Context, SHA256};
use sky::json::{self, JsonValue};

const MAX_WIRE: usize = 4 * 1024 * 1024;
const MAX_REPLY: usize = 256_000;
const NAMESPACE: &str = "sky";
const MAX_CONNECT_RETRIES: usize = 2;
const MIN_RETRY_HEADROOM: Duration = Duration::from_secs(5);

struct Endpoint<'a> {
    transport: super::net::Transport,
    url: &'a super::net::Url,
    key: &'a str,
    trace: Option<&'a Path>,
}

struct RequestPrefix {
    model: Option<[u8; 32]>,
    cache_key: Option<[u8; 32]>,
    session: Option<[u8; 32]>,
    items: Vec<([u8; 32], usize)>,
    tools: Option<[u8; 32]>,
    reasoning: Option<[u8; 32]>,
}

#[derive(Default)]
struct ResponseStats {
    usage: sky::usage::Counts,
    hint_received: bool,
    hint_matches_sent: Option<bool>,
}

pub struct Conversation {
    // Keyed by model and worker-visible history through the matching assistant turn.
    // This also distinguishes identical responses reached on different branches.
    outputs: BTreeMap<Vec<u8>, (usize, Vec<JsonValue>)>,
    previous: Option<RequestPrefix>,
    dispatches: u64,
    retained: usize,
    cache_key: Option<String>,
    session_id: Option<String>,
    affinity: Affinity,
    loopback_responses: bool,
    misses: u8,
    previous_input_tokens: Option<u64>,
    credential: Option<[u8; 32]>,
    turn_state: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Affinity {
    Automatic,
    Trying,
    Suppressed,
}

impl Default for Conversation {
    fn default() -> Self {
        Self {
            outputs: BTreeMap::new(),
            previous: None,
            dispatches: 0,
            retained: 0,
            cache_key: std::env::var("SKY_PROMPT_CACHE_KEY")
                .ok()
                .filter(|s| !s.is_empty()),
            session_id: None,
            affinity: Affinity::Automatic,
            loopback_responses: false,
            misses: 0,
            previous_input_tokens: None,
            credential: None,
            turn_state: None,
        }
    }
}

fn object(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn set(object: &mut JsonValue, key: &str, value: JsonValue) {
    if let JsonValue::Object(fields) = object {
        if let Some((_, slot)) = fields.iter_mut().find(|(name, _)| name == key) {
            *slot = value;
        } else {
            fields.push((key.to_string(), value));
        }
    }
}

fn field<'a>(value: &'a JsonValue, key: &str) -> Result<&'a JsonValue, u16> {
    value.get(key).ok_or(400)
}

fn text_field<'a>(value: &'a JsonValue, key: &str) -> Result<&'a str, u16> {
    value.get(key).and_then(JsonValue::as_str).ok_or(400)
}

fn is_null_missing(value: &JsonValue, key: &str) -> bool {
    value.get(key).is_none_or(|v| matches!(v, JsonValue::Null))
}

// The worker parses tool arguments and serializes them canonically when it
// commits a turn. Match that view without changing the original provider items.
fn hash_message(history: &mut Context, message: &JsonValue) -> Result<(), u16> {
    let serialized = if text_field(message, "role")? == "assistant" {
        let mut projection = vec![JsonValue::String(
            message
                .get("content")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .into(),
        )];
        for call in message
            .get("tool_calls")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
        {
            let function = field(call, "function")?;
            let arguments = text_field(function, "arguments")?;
            let name = text_field(function, "name")?;
            let normalized = match json::parse(arguments) {
                Ok(JsonValue::Object(mut fields))
                    if cfg!(feature = "study-fused-verify") && matches!(name, "write" | "edit") =>
                {
                    // The worker removes an explicit false before committing an intermediate mutation.
                    fields.retain(|(key, value)| {
                        !(key == "complete" && *value == JsonValue::Bool(false))
                    });
                    json::stringify(&JsonValue::Object(fields))
                }
                Ok(value) => json::stringify(&value),
                Err(_) => arguments.to_owned(),
            };
            projection.push(JsonValue::Array(vec![
                JsonValue::String(text_field(call, "id")?.into()),
                JsonValue::String(name.into()),
                JsonValue::String(normalized),
            ]));
        }
        json::stringify(&JsonValue::Array(projection))
    } else {
        json::stringify(message)
    };
    history.update(serialized.as_bytes());
    history.update(b"\n");
    Ok(())
}

impl Conversation {
    fn request(&self, worker: &JsonValue) -> Result<(JsonValue, Context), u16> {
        let model = text_field(worker, "model")?;
        let mut history = Context::new(&SHA256);
        // Provider response IDs and encrypted reasoning belong to the originating model.
        // This digest is local only. It never changes the provider's input prefix.
        history.update(&(model.len() as u64).to_be_bytes());
        history.update(model.as_bytes());
        let mut input = Vec::new();
        for message in field(worker, "messages")?.as_array().ok_or(400u16)? {
            let role = text_field(message, "role")?;
            hash_message(&mut history, message)?;
            if role == "assistant"
                && let Some((_, items)) = self.outputs.get(history.clone().finish().as_ref())
            {
                input.extend(items.iter().cloned());
                continue;
            }
            if role == "tool" {
                input.push(object(vec![
                    ("type", JsonValue::String("function_call_output".into())),
                    (
                        "call_id",
                        JsonValue::String(text_field(message, "tool_call_id")?.into()),
                    ),
                    (
                        "output",
                        JsonValue::String(text_field(message, "content")?.into()),
                    ),
                ]));
                continue;
            }
            if !matches!(role, "user" | "assistant" | "developer" | "system") {
                return Err(400);
            }
            let empty = Vec::new();
            let calls = message
                .get("tool_calls")
                .and_then(JsonValue::as_array)
                .unwrap_or(&empty);
            if let Some(content) = message
                .get("content")
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty())
            {
                input.push(object(vec![
                    (
                        "role",
                        JsonValue::String(if role == "system" { "developer" } else { role }.into()),
                    ),
                    ("content", JsonValue::String(content.into())),
                ]));
            }
            for call in calls {
                let function = field(call, "function")?;
                input.push(object(vec![
                    ("type", JsonValue::String("function_call".into())),
                    ("call_id", JsonValue::String(text_field(call, "id")?.into())),
                    ("namespace", JsonValue::String(NAMESPACE.into())),
                    (
                        "name",
                        JsonValue::String(text_field(function, "name")?.into()),
                    ),
                    (
                        "arguments",
                        JsonValue::String(text_field(function, "arguments")?.into()),
                    ),
                ]));
            }
        }
        let mut request = object(vec![
            ("model", JsonValue::String(model.into())),
            ("input", JsonValue::Array(input)),
            ("stream", JsonValue::Bool(true)),
            ("store", JsonValue::Bool(false)),
            (
                "include",
                JsonValue::Array(vec![JsonValue::String(
                    "reasoning.encrypted_content".into(),
                )]),
            ),
        ]);
        if let Some(cache_key) = &self.cache_key {
            set(
                &mut request,
                "prompt_cache_key",
                JsonValue::String(cache_key.clone()),
            );
        }
        if let Some(limit) = worker.get("max_tokens") {
            if limit.as_u64().filter(|n| *n > 0).is_none() {
                return Err(400);
            }
            set(&mut request, "max_output_tokens", limit.clone());
        }
        let mut tools = Vec::new();
        for tool in field(worker, "tools")?.as_array().ok_or(400u16)? {
            if tool.get("type").and_then(JsonValue::as_str) != Some("function") {
                return Err(400);
            }
            let function = field(tool, "function")?;
            let JsonValue::Object(rows) = function.clone() else {
                return Err(400);
            };
            let mut rows: Vec<(String, JsonValue)> = rows;
            rows.retain(|(key, _)| key != "type" && key != "strict");
            rows.push(("type".into(), JsonValue::String("function".into())));
            rows.push(("strict".into(), JsonValue::Bool(false)));
            tools.push(JsonValue::Object(rows));
        }
        if !tools.is_empty() {
            set(
                &mut request,
                "tools",
                JsonValue::Array(vec![object(vec![
                    ("type", JsonValue::String("namespace".into())),
                    ("name", JsonValue::String(NAMESPACE.into())),
                    (
                        "description",
                        JsonValue::String("Tools governed by the Sky task contract.".into()),
                    ),
                    ("tools", JsonValue::Array(tools)),
                ])]),
            );
        }
        if let Some(effort) = worker.get("reasoning_effort").and_then(JsonValue::as_str) {
            set(
                &mut request,
                "reasoning",
                object(vec![("effort", JsonValue::String(effort.into()))]),
            );
        }
        Ok((request, history))
    }

    fn completion(
        &mut self,
        result: &JsonValue,
        length: bool,
        mut history: Context,
        key: &str,
    ) -> Result<Vec<u8>, u16> {
        let mut content = String::new();
        let mut calls = Vec::new();
        let output = match result.get("output") {
            Some(items) => items.as_array().ok_or(502u16)?.as_slice(),
            None if length => &[],
            None => return Err(502),
        };
        for item in output {
            match item.get("type").and_then(JsonValue::as_str) {
                Some("reasoning") => {}
                Some("message") => {
                    for part in item
                        .get("content")
                        .and_then(JsonValue::as_array)
                        .ok_or(502u16)?
                    {
                        match part.get("type").and_then(JsonValue::as_str) {
                            Some("refusal") => return Err(422),
                            Some("output_text") => {
                                content.push_str(
                                    part.get("text").and_then(JsonValue::as_str).ok_or(502u16)?,
                                );
                            }
                            _ => return Err(502),
                        }
                    }
                }
                // An incomplete function call cannot be executed or replayed.
                _ if length => {}
                Some("function_call") => {
                    // Older gateways omit the item status. A terminal envelope
                    // cannot make an explicitly unfinished call safe to dispatch.
                    if let Some(status) = item.get("status")
                        && status.as_str() != Some("completed")
                    {
                        return Err(502);
                    }
                    if !is_null_missing(item, "namespace")
                        && item.get("namespace").and_then(JsonValue::as_str) != Some(NAMESPACE)
                    {
                        return Err(502);
                    }
                    let index = calls.len();
                    calls.push(object(vec![
                        ("index", JsonValue::Number(index.to_string())),
                        (
                            "id",
                            JsonValue::String(
                                text_field(item, "call_id").map_err(|_| 502u16)?.into(),
                            ),
                        ),
                        ("type", JsonValue::String("function".into())),
                        (
                            "function",
                            object(vec![
                                (
                                    "name",
                                    JsonValue::String(
                                        text_field(item, "name").map_err(|_| 502u16)?.into(),
                                    ),
                                ),
                                (
                                    "arguments",
                                    JsonValue::String(
                                        text_field(item, "arguments").map_err(|_| 502u16)?.into(),
                                    ),
                                ),
                            ]),
                        ),
                    ]));
                }
                _ => return Err(502),
            }
        }
        let finish = if length {
            "length"
        } else if calls.is_empty() {
            "stop"
        } else {
            "tool_calls"
        };
        let mut delta = object(vec![
            ("role", JsonValue::String("assistant".into())),
            ("content", JsonValue::String(content)),
        ]);
        if !calls.is_empty() {
            set(&mut delta, "tool_calls", JsonValue::Array(calls));
        }
        hash_message(&mut history, &delta).map_err(|_| 502u16)?;
        let event = object(vec![(
            "choices",
            JsonValue::Array(vec![object(vec![
                ("index", JsonValue::Number("0".into())),
                ("delta", delta),
                ("finish_reason", JsonValue::String(finish.into())),
            ])]),
        )]);
        let mut wire = format!("data: {}\n\n", json::stringify(&event));
        if let Some(usage) = result.get("usage").filter(|v| v.as_object().is_some()) {
            let row = object(vec![
                ("choices", JsonValue::Array(vec![])),
                ("usage", usage.clone()),
            ]);
            wire.push_str(&format!("data: {}\n\n", json::stringify(&row)));
        }
        wire.push_str("data: [DONE]\n\n");
        if wire.len() > MAX_REPLY
            || !sky::secutil::SecretMatcher::new(key.as_bytes()).feed(wire.as_bytes())
        {
            return Err(502);
        }
        if !length {
            let output = result
                .get("output")
                .and_then(JsonValue::as_array)
                .ok_or(502u16)?;
            let bytes = output
                .iter()
                .map(|item| json::stringify(item).len())
                .sum::<usize>();
            let digest = history.finish();
            // The replay cache is optional and bounded. A paid, completed turn
            // must still reach the worker when no more history fits in memory.
            if let Some((old_bytes, _)) = self.outputs.remove(digest.as_ref()) {
                self.retained -= old_bytes;
            }
            if self.retained + bytes <= MAX_WIRE {
                let mut items = output.clone();
                for item in &mut items {
                    if let JsonValue::Object(fields) = item {
                        // This provenance field is only valid on output.
                        fields.retain(|(name, _)| name != "created_by");
                    }
                }
                self.outputs
                    .insert(digest.as_ref().to_vec(), (bytes, items));
                self.retained += bytes;
            }
        }
        Ok(wire.into_bytes())
    }

    pub fn turn(
        &mut self,
        base: &Path,
        body: &[u8],
        deadline: Instant,
        trace: Option<&Path>,
    ) -> Result<(u16, Vec<u8>), u16> {
        let worker = Self::parse_worker(body)?;
        let key = super::oauth::access_token_sync(base).map_err(|error| error.status)?;
        let url =
            super::net::parse_url("https://api.openai.com/v1/responses").map_err(|_| 500u16)?;
        self.bind_session(&key, false);
        self.dispatch(&url, &key, &worker, deadline, trace)
    }

    fn parse_worker(body: &[u8]) -> Result<JsonValue, u16> {
        json::parse_control(std::str::from_utf8(body).map_err(|_| 400u16)?).map_err(|_| 400)
    }

    pub(super) fn gateway_turn(
        &mut self,
        url: &super::net::Url,
        key: &str,
        body: &[u8],
        deadline: Instant,
        trace: Option<&Path>,
    ) -> Result<(u16, Vec<u8>), u16> {
        let worker = Self::parse_worker(body)?;
        self.bind_session(key, true);
        self.dispatch(url, key, &worker, deadline, trace)
    }

    fn dispatch(
        &mut self,
        url: &super::net::Url,
        key: &str,
        worker: &JsonValue,
        deadline: Instant,
        trace: Option<&Path>,
    ) -> Result<(u16, Vec<u8>), u16> {
        // Never put operator-supplied prompt keys into a header. The session
        // is private to one worker, route and credential, even for grouped keys.
        if self.session_id.is_none() {
            let mut bytes = [0; 16];
            sky::secutil::fill_random(&mut bytes).map_err(|_| 500u16)?;
            let id = sky::sha256::hex(&bytes);
            if self.loopback_responses || self.cache_key.is_none() {
                self.cache_key = Some(id.clone());
            }
            self.session_id = Some(id);
        }
        let (request, history) = self.request(worker)?;
        let data = json::stringify(&request).into_bytes();
        if data.len() > MAX_WIRE {
            return Err(400);
        }
        self.send(url, key, (&request, &data), history, deadline, trace)
    }

    fn bind_session(&mut self, key: &str, loopback: bool) {
        let digest = sky::sha256::digest(key.as_bytes());
        if self.credential.is_some_and(|old| old != digest) || self.loopback_responses != loopback {
            // Even a refresh of the same identity starts a fresh routing scope.
            let dispatches = self.dispatches;
            *self = Self {
                dispatches,
                loopback_responses: loopback,
                ..Self::default()
            };
        }
        self.credential = Some(digest);
    }

    fn reset_affinity(&mut self) {
        self.misses = 0;
        self.affinity = Affinity::Automatic;
        self.turn_state = None;
        self.previous_input_tokens = None;
    }

    fn observe_cache(&mut self, comparable: bool, usage: &sky::usage::Counts) {
        // A zero cache read is accounting, not an instruction to rotate the
        // direct ChatGPT route. Keep the existing fallback for local gateways.
        if !self.loopback_responses {
            return;
        }
        let warm = comparable && self.previous_input_tokens.is_some_and(|v| v >= 1024);
        self.previous_input_tokens = usage.input;
        if !warm
            || usage.evidence() != "reported"
            || usage.cached != Some(0)
            || usage.input.is_none()
        {
            self.misses = 0;
            return;
        }
        if self.affinity != Affinity::Trying {
            return;
        }
        self.misses = self.misses.saturating_add(1);
        if self.misses >= 2 {
            self.affinity = Affinity::Suppressed;
            self.turn_state = None;
            self.misses = 0;
        }
    }

    fn record_prefix(&mut self, request: &JsonValue, trace: Option<&Path>) -> (u64, bool) {
        use super::util::n;
        let input = request
            .get("input")
            .and_then(JsonValue::as_array)
            .map_or(&[][..], Vec::as_slice);
        let items: Vec<_> = input
            .iter()
            .map(|item| {
                let wire = json::stringify(item);
                (sky::sha256::digest(wire.as_bytes()), wire.len())
            })
            .collect();
        let fingerprint = |key| {
            request
                .get(key)
                .map(|v| sky::sha256::digest(json::stringify(v).as_bytes()))
        };
        let tools = fingerprint("tools");
        let reasoning = fingerprint("reasoning");
        let model = fingerprint("model");
        let cache_key = fingerprint("prompt_cache_key");
        let session = self
            .session_id
            .as_ref()
            .map(|id| sky::sha256::digest(id.as_bytes()));
        let prior = self.previous.take();
        let previous = prior.as_ref();
        self.dispatches += 1;
        let ordinal = self.dispatches;
        let matching = previous.map_or(0, |p| {
            p.items
                .iter()
                .zip(&items)
                .take_while(|(a, b)| a == b)
                .count()
        });
        // The entire previous input is compared above. Only the newly
        // appended suffix can introduce another user or instruction turn.
        let reset = match previous {
            None if ordinal == 1 => Some("first_request"),
            None => Some("new_session"),
            Some(p) if p.cache_key != cache_key => Some("cache_key_changed"),
            Some(p) if p.session != session => Some("session_changed"),
            Some(p) if p.model != model || p.tools != tools || p.reasoning != reasoning => {
                Some("settings_changed")
            }
            Some(p) if p.items.is_empty() || p.items.len() != matching => Some("prefix_changed"),
            Some(_) if matching == items.len() => Some("repeated_input"),
            Some(_)
                if input[matching..].iter().any(|item| {
                    matches!(
                        item.get("role").and_then(JsonValue::as_str),
                        Some("user" | "developer" | "system")
                    )
                }) =>
            {
                Some("new_turn")
            }
            _ => None,
        };
        if reset.is_some() {
            self.reset_affinity();
        }
        if let Some(trace) = trace {
            super::runner::run_event(
                trace,
                "responses_prefix",
                vec![
                    ("request", n(ordinal)),
                    ("input_items", n(items.len() as u64)),
                    (
                        "previous_input_items",
                        previous.map_or(JsonValue::Null, |p| n(p.items.len() as u64)),
                    ),
                    ("matching_input_items", n(matching as u64)),
                    (
                        "matching_input_item_bytes",
                        n(items[..matching].iter().map(|(_, size)| *size as u64).sum()),
                    ),
                    (
                        "model_unchanged",
                        previous.map_or(JsonValue::Null, |p| JsonValue::Bool(p.model == model)),
                    ),
                    (
                        "tools_unchanged",
                        previous.map_or(JsonValue::Null, |p| JsonValue::Bool(p.tools == tools)),
                    ),
                    (
                        "reasoning_unchanged",
                        previous.map_or(JsonValue::Null, |p| {
                            JsonValue::Bool(p.reasoning == reasoning)
                        }),
                    ),
                    (
                        "cache_key_unchanged",
                        previous.map_or(JsonValue::Null, |p| {
                            JsonValue::Bool(p.cache_key == cache_key)
                        }),
                    ),
                    (
                        "session_id_unchanged",
                        previous.map_or(JsonValue::Null, |p| JsonValue::Bool(p.session == session)),
                    ),
                    (
                        "turn_state_reason",
                        JsonValue::String(
                            reset
                                .unwrap_or(match self.affinity {
                                    Affinity::Suppressed => "gateway_misses",
                                    Affinity::Trying if self.turn_state.is_some() => "continued",
                                    _ => "no_hint",
                                })
                                .into(),
                        ),
                    ),
                    (
                        "turn_state_sent",
                        JsonValue::Bool(
                            self.affinity == Affinity::Trying && self.turn_state.is_some(),
                        ),
                    ),
                    (
                        "previous_input_is_prefix",
                        previous.map_or(JsonValue::Null, |p| {
                            JsonValue::Bool(
                                p.items.len() == matching
                                    && p.model == model
                                    && p.tools == tools
                                    && p.reasoning == reasoning,
                            )
                        }),
                    ),
                    (
                        "cache_key_present",
                        JsonValue::Bool(request.get("prompt_cache_key").is_some()),
                    ),
                ],
            );
        }
        self.previous = Some(RequestPrefix {
            model,
            cache_key,
            session,
            items,
            tools,
            reasoning,
        });
        (ordinal, reset.is_none())
    }

    fn send(
        &mut self,
        url: &super::net::Url,
        key: &str,
        (request, data): (&JsonValue, &[u8]),
        history: Context,
        deadline: Instant,
        trace: Option<&Path>,
    ) -> Result<(u16, Vec<u8>), u16> {
        // Retry only DNS/TCP, proxy setup, or TLS. No POST bytes have been
        // offered to the transport until after this loop exits.
        let mut retries = 0;
        let transport = loop {
            match super::net::connect_for_request(url, deadline) {
                Ok(transport) => break transport,
                Err(error) => {
                    let backoff = Duration::from_secs(1u64 << retries);
                    if retries == MAX_CONNECT_RETRIES
                        || deadline.saturating_duration_since(Instant::now())
                            <= backoff + MIN_RETRY_HEADROOM
                    {
                        return Err(error.status());
                    }
                    retries += 1;
                    std::thread::sleep(backoff);
                }
            }
        };
        let (ordinal, comparable) = self.record_prefix(request, trace);
        let mut stats = ResponseStats::default();
        let reply = self.exchange_once(
            Endpoint {
                transport,
                url,
                key,
                trace,
            },
            data,
            history,
            deadline,
            &mut stats,
        );
        let usage = &stats.usage;
        if matches!(reply, Ok((200, _))) {
            self.observe_cache(comparable, usage);
            // Only completed turns can supply hints for a strict continuation.
            if self.turn_state.is_some() && self.affinity == Affinity::Automatic {
                self.affinity = Affinity::Trying;
            }
        } else {
            self.reset_affinity();
        }
        if let Some(path) = trace {
            use super::util::n;
            let number = |value: Option<u64>| value.map(n).unwrap_or(JsonValue::Null);
            let status = match &reply {
                Ok((code, _)) => *code,
                Err(code) => *code,
            };
            super::runner::run_event(
                path,
                "responses_usage",
                vec![
                    ("request", n(ordinal)),
                    ("status", n(status.into())),
                    ("turn_state_received", JsonValue::Bool(stats.hint_received)),
                    (
                        "turn_state_matches_sent",
                        stats
                            .hint_matches_sent
                            .map_or(JsonValue::Null, JsonValue::Bool),
                    ),
                    (
                        "turn_state_available",
                        JsonValue::Bool(self.turn_state.is_some()),
                    ),
                    ("input_tokens", number(usage.input)),
                    ("cached_input_tokens", number(usage.cached)),
                    (
                        "inconsistent_cache",
                        JsonValue::Bool(usage.inconsistent_cache),
                    ),
                    ("cache_write_tokens", number(usage.writes)),
                    ("cache_write_30m_tokens", number(usage.writes_30m)),
                    ("cache_write_12h_tokens", number(usage.writes_12h)),
                    ("output_tokens", number(usage.output)),
                    ("reasoning_tokens", number(usage.reasoning)),
                    ("usage_evidence", JsonValue::String(usage.evidence().into())),
                ],
            );
        }
        reply
    }

    fn exchange_once(
        &mut self,
        Endpoint {
            transport,
            url,
            key,
            trace,
        }: Endpoint<'_>,
        data: &[u8],
        history: Context,
        deadline: Instant,
        stats: &mut ResponseStats,
    ) -> Result<(u16, Vec<u8>), u16> {
        let mut headers = vec![
            ("authorization".to_string(), format!("Bearer {key}")),
            ("content-type".to_string(), "application/json".to_string()),
            ("accept".to_string(), "text/event-stream".to_string()),
        ];
        if let Some(id) = &self.session_id {
            headers.push(("session_id".into(), id.clone()));
        }
        if self.affinity == Affinity::Trying
            && let Some(state) = &self.turn_state
        {
            headers.push(("x-codex-turn-state".into(), state.clone()));
        }
        let mut response = super::net::exchange_connected(
            transport, "POST", url, &headers, data, deadline, MAX_WIRE,
        )
        .map_err(|e| e.status())?;
        // An explicit short HTTP rejection is the only post-dispatch retry.
        // Never replay an interrupted POST, SSE error or quota event.
        if let Some(seconds @ 0..=5) = response.retry_after_seconds() {
            let delay = Duration::from_secs(seconds.max(1));
            if deadline.saturating_duration_since(Instant::now()) > delay + MIN_RETRY_HEADROOM {
                drop(response);
                if let Some(path) = trace {
                    use super::util::n;
                    super::runner::run_event(
                        path,
                        "responses_retry",
                        vec![
                            ("request", n(self.dispatches)),
                            ("status", n(429)),
                            ("delay_ms", n(delay.as_millis() as u64)),
                        ],
                    );
                }
                std::thread::sleep(delay);
                if deadline.saturating_duration_since(Instant::now()) <= MIN_RETRY_HEADROOM {
                    return Err(429);
                }
                let transport =
                    super::net::connect_for_request(url, deadline).map_err(|e| e.status())?;
                response = super::net::exchange_connected(
                    transport, "POST", url, &headers, data, deadline, MAX_WIRE,
                )
                .map_err(|e| e.status())?;
            }
        }
        if response.status != 200 {
            return Err(response.status);
        }
        // The first valid hint wins. The server may return a different token
        // later. Record only whether it matched what we actually sent.
        if let Some(state) = response.codex_turn_state() {
            stats.hint_received = true;
            if self.affinity == Affinity::Trying {
                stats.hint_matches_sent = self.turn_state.as_deref().map(|sent| sent == state);
            } else if self.affinity == Affinity::Automatic {
                self.turn_state = Some(state.to_owned());
            }
        }
        let mut decoder = sky::sse::Decoder::with_limits(MAX_WIRE, MAX_WIRE);
        while let Some(chunk) = response
            .read_chunk()
            .map_err(|e| super::net::classify(&e).status())?
        {
            for event in decoder.push(&chunk).map_err(|_| 502u16)? {
                let msg = json::parse_control(&event.data).map_err(|_| 502u16)?;
                let result = msg.get("response").cloned().unwrap_or(JsonValue::Null);
                let kind = msg.get("type").and_then(JsonValue::as_str);
                if matches!(
                    kind,
                    Some(
                        "response.completed"
                            | "response.failed"
                            | "response.incomplete"
                            | "response.cancelled"
                            | "error"
                    )
                ) && let Some(raw) = result.get("usage")
                {
                    stats.usage = sky::usage::Counts::from_provider(raw);
                }
                let length = match kind {
                    Some("response.completed")
                        if result.get("status").and_then(JsonValue::as_str)
                            == Some("completed") =>
                    {
                        false
                    }
                    Some("response.incomplete")
                        if result
                            .get("incomplete_details")
                            .and_then(|v| v.get("reason"))
                            .and_then(JsonValue::as_str)
                            == Some("max_output_tokens") =>
                    {
                        true
                    }
                    Some(
                        "error"
                        | "response.failed"
                        | "response.cancelled"
                        | "response.incomplete"
                        | "response.completed",
                    ) => {
                        let code = result
                            .get("error")
                            .and_then(|v| v.get("code"))
                            .and_then(JsonValue::as_str)
                            .or_else(|| {
                                msg.get("error")
                                    .and_then(|v| v.get("code"))
                                    .and_then(JsonValue::as_str)
                            })
                            .or_else(|| msg.get("code").and_then(JsonValue::as_str));
                        return Err(match code {
                            Some("model_cooldown") if self.loopback_responses => 429,
                            _ => code
                                .and_then(sky::stream_turn::provider_error_status)
                                .unwrap_or(502),
                        });
                    }
                    _ => {
                        continue;
                    }
                };
                let out = self.completion(&result, length, history, key)?;
                if length {
                    self.reset_affinity();
                }
                return Ok((200, out));
            }
        }
        Err(502)
    }
}

#[cfg(test)]
mod audit_request_tests {
    use super::*;
    fn read_fixture_request(socket: &mut std::net::TcpStream) -> super::super::net::RequestHead {
        use std::io::Read;
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut head = super::super::net::read_request_head(socket, 8192).unwrap();
        let (_, value) = head
            .headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .unwrap();
        let size: usize = std::str::from_utf8(value).unwrap().parse().unwrap();
        let remaining = size.checked_sub(head.rest.len()).unwrap();
        socket
            .take(remaining as u64)
            .read_to_end(&mut head.rest)
            .unwrap();
        assert_eq!(head.rest.len(), size);
        head
    }

    #[test]
    fn chatgpt_preserves_output_budget_and_rejects_invalid_limits() {
        let mut req = json::parse_control(
            r#"{"model":"test","tools":[],"messages":[{"role":"user","content":"hello"}]}"#,
        )
        .unwrap();
        let adapter = Conversation::default();
        assert!(
            adapter
                .request(&req)
                .unwrap()
                .0
                .get("max_output_tokens")
                .is_none()
        );
        for limit in [
            1,
            12000,
            sky::model_client::DEFAULT_MAX_OUTPUT_TOKENS,
            sky::model_client::MAX_OUTPUT_TOKENS_CEILING,
        ] {
            set(&mut req, "max_tokens", super::super::util::n(limit));
            let (out, _) = adapter.request(&req).unwrap();
            assert_eq!(out.get("max_output_tokens").unwrap().as_u64(), Some(limit));
        }
        set(&mut req, "max_tokens", super::super::util::n(0));
        assert!(matches!(adapter.request(&req), Err(400)));
    }

    fn parse(text: &str) -> JsonValue {
        json::parse_control(text).unwrap()
    }

    fn worker(messages: Vec<JsonValue>) -> JsonValue {
        object(vec![
            ("model", JsonValue::String("fixture".into())),
            (
                "tools",
                parse(
                    r#"[{"type":"function","function":{"name":"read","parameters":{"properties":{"b":{},"a":{}},"type":"object"}}}]"#,
                ),
            ),
            ("messages", JsonValue::Array(messages)),
        ])
    }

    #[test]
    fn completed_envelope_requires_complete_tool_items_when_status_is_present() {
        for (status, accepted) in [
            ("", true),
            (r#","status":"completed""#, true),
            (r#","status":"incomplete""#, false),
            (r#","status":"in_progress""#, false),
            (r#","status":"failed""#, false),
        ] {
            let mut adapter = Conversation::default();
            let (_, history) = adapter.request(&worker(vec![])).unwrap();
            let result = parse(&format!(
                r#"{{"status":"completed","output":[{{"type":"function_call","name":"read","call_id":"c","arguments":"{{}}"{status}}}]}}"#
            ));
            let wire = adapter.completion(&result, false, history, "fixture-secret");
            if accepted {
                assert!(
                    String::from_utf8(wire.unwrap())
                        .unwrap()
                        .contains("tool_calls")
                );
            } else {
                assert_eq!(wire.unwrap_err(), 502);
            }
        }
    }

    #[test]
    fn output_limit_preserves_text_but_never_dispatches_partial_tools() {
        let mut adapter = Conversation::default();
        let (_, history) = adapter.request(&worker(vec![])).unwrap();
        let result = parse(
            r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"visible progress"}]},{"type":"function_call","arguments":"{"}],"usage":{"output_tokens":5}}"#,
        );
        let wire = String::from_utf8(
            adapter
                .completion(&result, true, history, "fixture-secret")
                .unwrap(),
        )
        .unwrap();
        assert!(wire.contains("visible progress") && wire.contains(r#""finish_reason":"length""#));
        assert!(wire.contains(r#""output_tokens":5"#) && !wire.contains("tool_calls"));
    }

    #[cfg(feature = "study-fused-verify")]
    #[test]
    fn intermediate_mutation_replays_original_reasoning() {
        let worker = |m| {
            object(vec![
                ("model", JsonValue::String("fixture".into())),
                ("tools", JsonValue::Array(vec![])),
                ("messages", JsonValue::Array(m)),
            ])
        };
        let mut adapter = Conversation::default();
        let user = json::parse(r#"{"role":"user","content":"task"}"#).unwrap();
        let (_, hash) = adapter.request(&worker(vec![user.clone()])).unwrap();
        let output=json::parse(r#"{"output":[{"type":"reasoning","encrypted_content":"opaque-sample"},{"type":"function_call","name":"write","call_id":"c","arguments":"{\"path\":\"a\",\"content\":\"v\",\"complete\":false}"}]}"#).unwrap();
        adapter
            .completion(&output, false, hash, "unit-credential-123")
            .unwrap();
        let msg=json::parse(r#"{"role":"assistant","content":"","tool_calls":[{"id":"c","function":{"name":"write","arguments":"{\"path\":\"a\",\"content\":\"v\"}"}}]}"#).unwrap();
        let (next, _) = adapter.request(&worker(vec![user, msg])).unwrap();
        assert!(json::stringify(&next).contains("opaque-sample"));
    }

    #[test]
    fn exact_replay_is_bound_to_matching_model_history() {
        let mut adapter = Conversation {
            cache_key: None,
            ..Conversation::default()
        };
        let mut messages = vec![
            parse(r#"{"role":"system","content":"instructions"}"#),
            parse(r#"{"role":"user","content":"task"}"#),
        ];
        let (first, history) = adapter.request(&worker(messages.clone())).unwrap();
        assert_eq!(
            first.get("input").unwrap().as_array().unwrap()[0]
                .get("role")
                .unwrap()
                .as_str(),
            Some("developer")
        );
        assert!(first.get("prompt_cache_key").is_none());
        let provider = parse(
            r#"{
            "output":[
                {"type":"message","role":"assistant","id":"m1","status":"completed","phase":"commentary","content":[{"type":"output_text","text":"Thinking","annotations":[]}]},
                {"type":"reasoning","id":"r1","summary":[],"encrypted_content":"opaque1"},
                {"type":"function_call","id":"f1","call_id":"c1","namespace":"sky","name":"read","arguments":"{ \"b\" : 2, \"a\" : 1 }"},
                {"type":"reasoning","id":"r2","summary":[],"encrypted_content":"opaque2"},
                {"type":"function_call","id":"f2","call_id":"c2","namespace":"sky","name":"read","arguments":"{}"}
            ], "usage":{"input_tokens":1234,"input_tokens_details":{"cached_tokens":1200}}
        }"#,
        );
        let wire = String::from_utf8(
            adapter
                .completion(&provider, false, history, "fixture-secret")
                .unwrap(),
        )
        .unwrap();
        assert!(!wire.contains("opaque"));
        assert!(wire.contains(r#""cached_tokens":1200"#));
        let assistant = parse(
            r#"{"role":"assistant","content":"Thinking","tool_calls":[
            {"id":"c1","type":"function","function":{"name":"read","arguments":"{\"a\":1,\"b\":2}"}},
            {"id":"c2","type":"function","function":{"name":"read","arguments":"{}"}}]}"#,
        );
        messages.push(assistant);
        messages.push(parse(
            r#"{"role":"tool","tool_call_id":"c1","content":"file A"}"#,
        ));
        messages.push(parse(
            r#"{"role":"tool","tool_call_id":"c2","content":"file B"}"#,
        ));
        let (second, history) = adapter.request(&worker(messages.clone())).unwrap();
        let input = second.get("input").unwrap().as_array().unwrap();
        assert_eq!(
            &input[..2],
            &first.get("input").unwrap().as_array().unwrap()[..]
        );
        assert_eq!(
            &input[2..7],
            &provider.get("output").unwrap().as_array().unwrap()[..]
        );
        assert_eq!(input[7].get("output").unwrap().as_str(), Some("file A"));
        assert_eq!(first.get("tools"), second.get("tools"));
        let answer = parse(
            r#"{"output":[{"type":"message","id":"m2","created_by":"output-only","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"Done"}]}]}"#,
        );
        adapter
            .completion(&answer, false, history, "fixture-secret")
            .unwrap();
        messages.push(parse(r#"{"role":"assistant","content":"Done"}"#));
        messages.push(parse(r#"{"role":"user","content":"continue"}"#));
        let (third, _) = adapter.request(&worker(messages.clone())).unwrap();
        let input3 = third.get("input").unwrap().as_array().unwrap();
        assert_eq!(&input3[..input.len()], input);
        assert_eq!(
            input3[9].get("phase").unwrap().as_str(),
            Some("final_answer")
        );
        assert!(input3[9].get("created_by").is_none());

        let mut switched = worker(messages.clone());
        set(
            &mut switched,
            "model",
            JsonValue::String("another-worker".into()),
        );
        let (handoff, _) = adapter.request(&switched).unwrap();
        let projected = handoff.get("input").unwrap().as_array().unwrap();
        assert_eq!(&projected[..2], &input[..2]);
        assert!(
            projected
                .iter()
                .all(|item| item.get("id").is_none() && item.get("encrypted_content").is_none())
        );
        assert!(
            projected
                .iter()
                .any(|item| item.get("output").and_then(JsonValue::as_str) == Some("file A"))
        );
        assert_eq!(adapter.request(&worker(messages.clone())).unwrap().0, third);

        // A projected tool result changes only the subsequent prefix. No stale
        // response IDs or hidden reasoning should be spliced into a new branch.
        set(
            &mut messages[3],
            "content",
            JsonValue::String("different".into()),
        );
        let (fork, _) = adapter.request(&worker(messages.clone())).unwrap();
        let fork_input = fork.get("input").unwrap().as_array().unwrap();
        assert_eq!(&fork_input[..7], &input[..7]);
        assert!(fork_input[9].get("id").is_none());
        set(
            &mut messages[2],
            "content",
            JsonValue::String("edited assistant".into()),
        );
        let (edited, _) = adapter.request(&worker(messages)).unwrap();
        assert!(!json::stringify(edited.get("input").unwrap()).contains("opaque"));
        adapter.cache_key = Some("explicit-group".into());
        let (keyed, _) = adapter.request(&worker(vec![])).unwrap();
        assert_eq!(
            keyed.get("prompt_cache_key").unwrap().as_str(),
            Some("explicit-group")
        );
    }

    #[test]
    fn hits_unknown_estimates_and_small_prefixes_do_not_suppress_affinity() {
        let mut adapter = Conversation {
            affinity: Affinity::Trying,
            loopback_responses: true,
            turn_state: Some("test".into()),
            ..Conversation::default()
        };
        for raw in [
            r#"{"input_tokens":800,"cached_input_tokens":0}"#,
            r#"{"input_tokens":800,"cached_input_tokens":0}"#,
            r#"{"input_tokens":3000,"cached_input_tokens":0}"#,
            r#"{"input_tokens":3000,"cached_input_tokens":0,"estimated":true}"#,
            r#"{"input_tokens":3000,"cached_input_tokens":0}"#,
            r#"{"input_tokens":3000}"#,
            r#"{"input_tokens":3000,"cached_input_tokens":0}"#,
            r#"{"input_tokens":3000,"cached_input_tokens":2048}"#,
        ] {
            adapter.observe_cache(true, &sky::usage::Counts::from_provider(&parse(raw)));
            assert!(adapter.affinity == Affinity::Trying);
        }
    }

    #[test]
    fn only_a_continuation_replays_the_first_server_routing_token() {
        check_routing_headers(false, [false, true, true, true, true, true, false, false]);
    }

    #[test]
    fn loopback_gateway_reuses_only_completed_same_turn_hints() {
        check_routing_headers(true, [false, true, true, false, false, false, false, false]);
    }

    fn check_routing_headers(gateway: bool, expected_headers: [bool; 8]) {
        use std::{io::Write, net::TcpListener, thread};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url =
            super::super::net::parse_url(&format!("http://{}/", listener.local_addr().unwrap()))
                .unwrap();
        let peer = thread::spawn(move || {
            let mut session = None;
            for (index, expected) in expected_headers
                .map(|sent| sent.then_some("route-A"))
                .into_iter()
                .enumerate()
            {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let head = read_fixture_request(&mut socket);
                let sent = head
                    .headers
                    .iter()
                    .find(|(k, _)| k == "x-codex-turn-state")
                    .map(|(_, v)| std::str::from_utf8(v).unwrap());
                assert_eq!(sent, expected);
                let id = head
                    .headers
                    .iter()
                    .find(|(k, _)| k == "session_id")
                    .map(|(_, v)| std::str::from_utf8(v).unwrap());
                {
                    let request = parse(std::str::from_utf8(&head.rest).unwrap());
                    let key = request
                        .get("prompt_cache_key")
                        .and_then(JsonValue::as_str)
                        .unwrap();
                    assert_eq!(id, Some(key));
                    assert_eq!(key.len(), 64);
                    match index {
                        0 => session = Some(key.to_owned()),
                        7 => assert_ne!(session.as_deref(), Some(key)),
                        _ => assert_eq!(session.as_deref(), Some(key)),
                    }
                }
                let next = if index == 1 {
                    "route-A"
                } else if expected.is_some() {
                    "ignored-rotation"
                } else {
                    "route-A"
                };
                let cached = if index == 7 { 2048 } else { 0 };
                let body = format!(
                    r#"data: {{"type":"response.completed","response":{{"status":"completed","output":[],"usage":{{"input_tokens":3200,"output_tokens":5,"input_tokens_details":{{"cached_tokens":{cached}}}}}}}}}

"#
                );
                let hint = if index == 2 {
                    String::new()
                } else {
                    format!("X-Codex-Turn-State: {next}\r\n")
                };
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{hint}\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let temp = super::super::util::TempDir::new().unwrap();
        let trace = temp.path().join("events.jsonl");
        std::fs::File::create(&trace).unwrap();
        let mut adapter = Conversation {
            cache_key: None,
            ..Conversation::default()
        };
        let mut messages = vec![parse(r#"{"role":"user","content":"first task"}"#)];
        for step in 0..8 {
            let key = if step == 7 {
                "second-credential"
            } else {
                "first-credential"
            };
            if step == 6 {
                messages.push(parse(r#"{"role":"user","content":"follow-up task"}"#));
            }
            let input = worker(messages.clone());
            let deadline = Instant::now() + Duration::from_secs(5);
            if gateway {
                adapter
                    .gateway_turn(
                        &url,
                        key,
                        json::stringify(&input).as_bytes(),
                        deadline,
                        Some(&trace),
                    )
                    .unwrap();
            } else {
                adapter.bind_session(key, false);
                if step == 7 {
                    // A fresh credential may restore an operator override.
                    assert_eq!(adapter.cache_key, Conversation::default().cache_key);
                    adapter.cache_key = None;
                }
                adapter
                    .dispatch(&url, key, &input, deadline, Some(&trace))
                    .unwrap();
            }
            messages.push(parse(r#"{"role":"assistant","content":"working"}"#));
        }
        peer.join().unwrap();
        let log = std::fs::read_to_string(trace).unwrap();
        assert!(
            !log.contains("route-A")
                && !log.contains("ignored-rotation")
                && !log.contains("credential")
        );
        let sent: Vec<bool> = log
            .lines()
            .map(parse)
            .filter_map(|row| row.get("turn_state_sent").and_then(JsonValue::as_bool))
            .collect();
        assert_eq!(sent, expected_headers);
        assert!(!log.contains(adapter.session_id.as_ref().unwrap()));
        assert!(!log.contains("first task"));
        let prefixes: Vec<_> = log
            .lines()
            .map(parse)
            .filter(|row| row.get("turn_state_sent").is_some())
            .collect();
        let usage: Vec<_> = log
            .lines()
            .map(parse)
            .filter(|row| row.get("turn_state_available").is_some())
            .collect();
        for field in ["cache_key_unchanged", "session_id_unchanged"] {
            assert_eq!(prefixes[0].get(field), Some(&JsonValue::Null));
            assert!(
                prefixes[1..7]
                    .iter()
                    .all(|row| row.get(field) == Some(&JsonValue::Bool(true)))
            );
            assert_eq!(prefixes[7].get(field), Some(&JsonValue::Null));
        }
        let reason = |i: usize| {
            prefixes[i]
                .get("turn_state_reason")
                .unwrap()
                .as_str()
                .unwrap()
        };
        assert_eq!(reason(0), "first_request");
        assert_eq!(reason(1), "continued");
        assert_eq!(
            reason(3),
            if gateway {
                "gateway_misses"
            } else {
                "continued"
            }
        );
        assert_eq!(reason(6), "new_turn");
        assert_eq!(reason(7), "new_session");
        assert_eq!(
            usage[0].get("turn_state_matches_sent"),
            Some(&JsonValue::Null)
        );
        assert_eq!(
            usage[1].get("turn_state_matches_sent"),
            Some(&JsonValue::Bool(true))
        );
        assert_eq!(
            usage[2].get("turn_state_received"),
            Some(&JsonValue::Bool(false))
        );
        assert_eq!(
            usage[2].get("turn_state_matches_sent"),
            Some(&JsonValue::Null)
        );
        assert_eq!(
            usage[2].get("turn_state_available"),
            Some(&JsonValue::Bool(!gateway))
        );
        if !gateway {
            assert_eq!(
                usage[3].get("turn_state_matches_sent"),
                Some(&JsonValue::Bool(false))
            );
        }
        let ordinals: Vec<_> = log
            .lines()
            .map(parse)
            .filter(|row| row.get("event").and_then(JsonValue::as_str) == Some("responses_usage"))
            .map(|r| r.get("request").unwrap().as_u64().unwrap())
            .collect();
        assert_eq!(ordinals, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn key_or_session_change_invalidates_a_matching_direct_prefix_without_logging_values() {
        let dir = super::super::util::TempDir::new().unwrap();
        let path = dir.path().join("events.jsonl");
        std::fs::write(&path, b"").unwrap();
        let mut adapter = Conversation {
            cache_key: Some("private-group".into()),
            session_id: Some("private-session".into()),
            ..Conversation::default()
        };
        let mut messages = vec![parse(r#"{"role":"user","content":"private-input"}"#)];
        for i in 0..3 {
            if i == 1 {
                adapter.cache_key = Some("private-other".into());
            }
            if i == 2 {
                adapter.session_id = Some("private-session-other".into());
            }
            let request = adapter.request(&worker(messages.clone())).unwrap().0;
            assert!(!adapter.record_prefix(&request, Some(&path)).1);
            assert!(adapter.turn_state.is_none());
            adapter.affinity = Affinity::Trying;
            adapter.turn_state = Some("private-hint".into());
            messages.push(parse(r#"{"role":"assistant","content":"working"}"#));
        }
        let log = std::fs::read_to_string(path).unwrap();
        assert!(!log.contains("private-"));
        let rows: Vec<_> = log.lines().map(parse).collect();
        assert_eq!(
            rows[1].get("cache_key_unchanged"),
            Some(&JsonValue::Bool(false))
        );
        assert_eq!(
            rows[2].get("session_id_unchanged"),
            Some(&JsonValue::Bool(false))
        );
        adapter.bind_session("same-token", false);
        adapter.bind_session("same-token", true);
        assert!(
            adapter.turn_state.is_none()
                && adapter.session_id.is_none()
                && adapter.previous.is_none()
        );
    }

    #[test]
    fn loopback_changes_to_request_settings_discard_the_hint() {
        let user = parse(r#"{"role":"user","content":"fixture"}"#);
        let output = parse(r#"{"role":"assistant","content":"working"}"#);
        for (field, value) in [
            ("model", parse(r#""other""#)),
            ("tools", parse("[]")),
            ("reasoning_effort", parse(r#""medium""#)),
        ] {
            let mut adapter = Conversation {
                loopback_responses: true,
                ..Conversation::default()
            };
            let first = adapter.request(&worker(vec![user.clone()])).unwrap().0;
            adapter.record_prefix(&first, None);
            adapter.turn_state = Some("old-hint".into());
            adapter.affinity = Affinity::Trying;
            let mut next = worker(vec![user.clone(), output.clone()]);
            super::super::util::set_field(&mut next, field, value);
            let changed = adapter.request(&next).unwrap().0;
            assert!(!adapter.record_prefix(&changed, None).1, "{field}");
            assert!(adapter.turn_state.is_none(), "{field}");
        }
    }

    #[test]
    fn loopback_hints_do_not_cross_failed_partial_repeated_or_independent_requests() {
        use std::{io::Write, net::TcpListener, thread};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = super::super::net::parse_url(&format!(
            "http://{}/responses",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let peer = thread::spawn(move || {
            let mut first_session = None;
            for step in 0..6 {
                let (mut socket, _) = listener.accept().unwrap();
                let head = read_fixture_request(&mut socket);
                let session = head
                    .headers
                    .iter()
                    .find(|(k, _)| k == "session_id")
                    .unwrap()
                    .1
                    .clone();
                if step == 0 {
                    first_session = Some(session.clone());
                }
                assert_eq!(first_session.as_ref() == Some(&session), step != 5);
                let sent = head.headers.iter().any(|(k, _)| k == "x-codex-turn-state");
                assert_eq!(sent, step == 1, "step {step}");
                let event = match step {
                    1 => r#"{"type":"error","error":{"code":"model_cooldown"}}"#,
                    2 => {
                        r#"{"type":"response.incomplete","response":{"status":"incomplete","output":[],"incomplete_details":{"reason":"max_output_tokens"}}}"#
                    }
                    _ => {
                        r#"{"type":"response.completed","response":{"status":"completed","output":[]}}"#
                    }
                };
                let body = format!("data: {event}\n\n");
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nX-Codex-Turn-State: hint\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let mut adapter = Conversation::default();
        let mut messages = vec![parse(r#"{"role":"user","content":"fixture"}"#)];
        for step in 0..6 {
            if step == 5 {
                adapter = Conversation::default();
            }
            let input = json::stringify(&worker(messages.clone()));
            let deadline = Instant::now() + Duration::from_secs(5);
            let result = adapter.gateway_turn(&url, "fixture", input.as_bytes(), deadline, None);
            if step == 1 {
                assert_eq!(result.unwrap_err(), 429);
            } else {
                assert_eq!(result.unwrap().0, 200);
            }
            if step != 3 {
                messages.push(parse(r#"{"role":"assistant","content":"working"}"#));
            }
        }
        peer.join().unwrap();
    }

    #[test]
    fn connects_after_an_initial_refusal_then_sends_one_post() {
        use std::{io::Write, net::TcpListener, thread};
        let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = reserved.local_addr().unwrap();
        let url = super::super::net::parse_url(&format!("http://{addr}/")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        drop(reserved);
        let peer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            let listener = TcpListener::bind(addr).unwrap();
            listener.set_nonblocking(true).unwrap();
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        stream
                            .set_read_timeout(Some(Duration::from_secs(5)))
                            .unwrap();
                        let head = read_fixture_request(&mut stream);
                        assert_eq!(head.method, "POST");
                        stream
                            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                            .unwrap();
                        break;
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(e) => panic!("late listener: {e}"),
                }
            }
        });
        let mut adapter = Conversation::default();
        let (request, history) = adapter.request(&worker(vec![])).unwrap();
        let data = json::stringify(&request);
        let result = adapter.send(
            &url,
            "fixture-secret",
            (&request, data.as_bytes()),
            history,
            deadline,
            None,
        );
        peer.join().unwrap();
        assert_eq!(result.unwrap_err(), 403);
    }

    #[test]
    fn responses_sse_formats() {
        use std::{io::Write, net::TcpListener, thread};
        let messages = vec![parse(r#"{"role":"user","content":"hello"}"#)];
        let mut observed = vec![];
        for (sep, bom) in [("\n", ""), ("\r\n", ""), ("\r", ""), ("\n", "\u{feff}")] {
            let body = format!(
                "{bom}data: {{\"type\":\"response.completed\",\"response\":{{\"status\":\"completed\",\"output\":[]}}}}{sep}{sep}"
            );
            let wire = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = super::super::net::parse_url(&format!(
                "http://{}/",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let peer = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                read_fixture_request(&mut stream);
                stream.write_all(wire.as_bytes()).unwrap();
            });
            let mut c = Conversation::default();
            let (request, h) = c.request(&worker(messages.clone())).unwrap();
            let bytes = json::stringify(&request);
            let result = c.send(
                &url,
                "fixture-secret",
                (&request, bytes.as_bytes()),
                h,
                Instant::now() + Duration::from_secs(3),
                None,
            );
            peer.join().unwrap();
            observed.push(result.map(|(code, _)| code).unwrap_or_else(|e| e));
        }
        assert_eq!(observed, [200, 200, 200, 200]);
    }

    #[test]
    fn retries_one_short_http_429_within_the_original_deadline() {
        use std::{io::Write, net::TcpListener, thread};
        let refusal = "HTTP/1.1 429 Rate Limited\r\nRetry-After: 0\r\nContent-Length: 0\r\n\r\n";
        let long = "HTTP/1.1 429 Rate Limited\r\nRetry-After: 6\r\nContent-Length: 0\r\n\r\n";
        let body = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n";
        let ok = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        for (replies, budget, expected) in [
            (vec![refusal, ok.as_str()], 10, 200),
            (vec![refusal, refusal], 10, 429),
            (vec![refusal], 5, 429),
            (vec![long], 20, 429),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = super::super::net::parse_url(&format!(
                "http://{}/",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let attempts = replies.len();
            let replies: Vec<_> = replies.into_iter().map(str::to_owned).collect();
            let peer = thread::spawn(move || {
                let mut previous = None;
                let mut session = None;
                for reply in replies {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let head = read_fixture_request(&mut socket);
                    let id = head
                        .headers
                        .iter()
                        .find(|(k, _)| k == "session_id")
                        .unwrap()
                        .1
                        .clone();
                    assert_eq!(id.len(), 64);
                    assert!(id.iter().all(u8::is_ascii_hexdigit));
                    assert_eq!(session.get_or_insert_with(|| id.clone()), &id);
                    assert!(
                        head.headers
                            .iter()
                            .all(|(_, v)| v != b"explicit-private-key")
                    );
                    if let Some(first) = previous {
                        assert_eq!(head.rest, first);
                    }
                    previous = Some(head.rest);
                    socket.write_all(reply.as_bytes()).unwrap();
                }
            });
            let dir = super::super::util::TempDir::new().unwrap();
            let trace = dir.path().join("events.jsonl");
            std::fs::write(&trace, b"").unwrap();
            let mut adapter = Conversation {
                cache_key: Some("explicit-private-key".into()),
                ..Conversation::default()
            };
            let task = worker(vec![parse(r#"{"role":"user","content":"fixture"}"#)]);
            let reply = adapter.dispatch(
                &url,
                "fixture",
                &task,
                Instant::now() + Duration::from_secs(budget),
                Some(&trace),
            );
            assert_eq!(reply.map(|v| v.0).unwrap_or_else(|status| status), expected);
            peer.join().unwrap();
            let log = std::fs::read_to_string(trace).unwrap();
            assert_eq!(log.matches("responses_retry").count(), attempts - 1);
            assert_eq!(log.matches("responses_usage").count(), 1);
            assert!(!log.contains("explicit-private-key"));
            assert_eq!(adapter.cache_key.as_deref(), Some("explicit-private-key"));
        }
    }

    #[test]
    fn ambiguous_failures_and_quota_events_are_terminal_and_usage_is_private() {
        use std::{io::Write, net::TcpListener, sync::mpsc, thread};
        let incomplete = "data: {\"type\":\"response.created\"}\n\n";
        let failure = r#"data: {"type":"response.failed","response":{"error":{"code":"subscription_sharing_usage_limit_exceeded"},"usage":{"input_tokens":2048,"input_tokens_details":{"cached_tokens":1152},"output_tokens":10,"fixture-private-field":"never-log"}}}

"#;
        let sse = |body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        let refused = |status| format!("HTTP/1.1 {status} Error\r\nContent-Length: 0\r\n\r\n");
        let trace_dir = super::super::util::TempDir::new().unwrap();
        let trace = trace_dir.path().join("events.jsonl");
        std::fs::write(&trace, b"").unwrap();
        let mut adapter = Conversation {
            cache_key: Some("private-cache-key".into()),
            ..Conversation::default()
        };
        let mut messages = vec![parse(r#"{"role":"user","content":"private-prompt-text"}"#)];
        for (wire, code) in [
            (refused(429), 429u16),
            (refused(502), 502u16),
            (refused(503), 503),
            (refused(504), 504),
            (String::new(), 502),
            (sse(incomplete), 502),
            (sse(failure), 429),
            (
                sse("data: {\"type\":\"error\",\"code\":\"invalid_api_key\"}\n\n"),
                401,
            ),
            (
                sse(
                    "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\"}}}\n\n",
                ),
                429,
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = super::super::net::parse_url(&format!(
                "http://{}/",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let (done, stop) = mpsc::channel();
            let peer = thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                let mut count = 0;
                loop {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            stream.set_nonblocking(false).unwrap();
                            stream
                                .set_read_timeout(Some(Duration::from_secs(5)))
                                .unwrap();
                            let head = read_fixture_request(&mut stream);
                            assert_eq!(head.method, "POST");
                            count += 1;
                            stream.write_all(wire.as_bytes()).unwrap();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            if stop.recv_timeout(Duration::from_millis(5)).is_ok() {
                                break;
                            }
                        }
                        Err(e) => panic!("listener: {e}"),
                    }
                }
                count
            });
            let (request, history) = adapter.request(&worker(messages.clone())).unwrap();
            let data = json::stringify(&request);
            let deadline = Instant::now() + Duration::from_secs(12);
            let result = adapter.send(
                &url,
                "fixture-secret",
                (&request, data.as_bytes()),
                history,
                deadline,
                Some(&trace),
            );
            done.send(()).unwrap();
            assert_eq!(peer.join().unwrap(), 1);
            assert_eq!(result.unwrap_err(), code);
            messages.push(parse(r#"{"role":"user","content":"followup"}"#));
        }
        let log = std::fs::read_to_string(trace).unwrap();
        for secret in [
            "private-prompt-text",
            "private-cache-key",
            "fixture-secret",
            "never-log",
            "followup",
        ] {
            assert!(!log.contains(secret));
        }
        let rows: Vec<_> = log.lines().map(parse).collect();
        assert_eq!(rows.len(), 18);
        assert_eq!(rows[0].get("previous_input_items"), Some(&JsonValue::Null));
        assert_eq!(
            rows[2].get("matching_input_items").unwrap().as_u64(),
            Some(1)
        );
        assert!(
            rows[2]
                .get("matching_input_item_bytes")
                .unwrap()
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(
            rows[2].get("tools_unchanged").unwrap().as_bool(),
            Some(true)
        );
        assert_eq!(
            rows[2].get("model_unchanged").unwrap().as_bool(),
            Some(true)
        );
        assert_eq!(
            rows[2].get("reasoning_unchanged").unwrap().as_bool(),
            Some(true)
        );
        assert_eq!(
            rows[2].get("cache_key_present").unwrap().as_bool(),
            Some(true)
        );
        assert_eq!(rows[1].get("input_tokens"), Some(&JsonValue::Null));
        assert_eq!(
            rows[13].get("cached_input_tokens").unwrap().as_u64(),
            Some(1152)
        );
        assert_eq!(rows[13].get("status").unwrap().as_u64(), Some(429));
    }
}
