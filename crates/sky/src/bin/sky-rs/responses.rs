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
}

struct RequestPrefix {
    model: Option<[u8; 32]>,
    items: Vec<([u8; 32], usize)>,
    tools: Option<[u8; 32]>,
    reasoning: Option<[u8; 32]>,
}

pub struct Conversation {
    // Keyed by model and worker-visible history through the matching assistant turn.
    // This also distinguishes identical responses reached on different branches.
    outputs: BTreeMap<Vec<u8>, (usize, Vec<JsonValue>)>,
    previous: Option<RequestPrefix>,
    dispatches: u64,
    retained: usize,
    cache_key: Option<String>,
    affinity: Affinity,
    misses: u8,
    previous_input_tokens: Option<u64>,
    credential: Option<[u8; 32]>,
    routing_scope: Option<[u8; 32]>,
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
            affinity: Affinity::Automatic,
            misses: 0,
            previous_input_tokens: None,
            credential: None,
            routing_scope: None,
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
        let worker: JsonValue = json::parse_control(std::str::from_utf8(body).map_err(|_| 400u16)?)
            .map_err(|_| 400u16)?;
        let key = super::oauth::access_token_sync(base).map_err(|error| error.status)?;
        self.bind_credential(&key);
        let (request, history) = self.request(&worker)?;
        let data = json::stringify(&request).into_bytes();
        if data.len() > MAX_WIRE {
            return Err(400);
        }
        let url =
            super::net::parse_url("https://api.openai.com/v1/responses").map_err(|_| 500u16)?;
        self.send(&url, &key, (&request, &data), history, deadline, trace)
    }

    fn bind_credential(&mut self, key: &str) {
        let digest = sky::sha256::digest(key.as_bytes());
        if self.credential.is_some_and(|old| old != digest) {
            // Even a refresh of the same identity starts a fresh routing scope.
            let dispatches = self.dispatches;
            *self = Self {
                dispatches,
                ..Self::default()
            };
        }
        self.credential = Some(digest);
    }

    fn bind_turn(&mut self, request: &JsonValue) {
        // A provider turn spans tool round trips for one user input. Parent
        // feedback, changed history up to that input, or a new model starts another.
        let mut hash = Context::new(&SHA256);
        if let Some(model) = request.get("model").and_then(JsonValue::as_str) {
            hash.update(model.as_bytes());
        }
        if let Some(input) = request.get("input").and_then(JsonValue::as_array)
            && let Some(last) = input
                .iter()
                .rposition(|v| v.get("role").and_then(JsonValue::as_str) == Some("user"))
        {
            for item in &input[..=last] {
                hash.update(b"\0");
                hash.update(json::stringify(item).as_bytes());
            }
        }
        let digest = hash.finish().as_ref().try_into().unwrap();
        if self.routing_scope != Some(digest) {
            self.reset_affinity();
            self.routing_scope = Some(digest);
        }
    }

    fn reset_affinity(&mut self) {
        self.misses = 0;
        self.affinity = Affinity::Automatic;
        self.turn_state = None;
        self.previous_input_tokens = None;
    }

    fn observe_cache(&mut self, comparable: bool, usage: &sky::usage::Counts) {
        // Cold starts, small prefixes, unknown counters and completed cache reads
        // never justify intervening in the provider's automatic routing.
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
        self.misses = self.misses.saturating_add(1);
        if self.misses >= 2 && self.turn_state.is_some() {
            self.affinity = match self.affinity {
                Affinity::Automatic => Affinity::Trying,
                Affinity::Trying | Affinity::Suppressed => Affinity::Suppressed,
            };
            self.misses = 0;
        }
    }

    fn record_prefix(&mut self, request: &JsonValue, trace: Option<&Path>) -> (u64, bool) {
        use super::util::n;
        let items: Vec<_> = request
            .get("input")
            .and_then(JsonValue::as_array)
            .into_iter()
            .flatten()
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
        let previous = self.previous.as_ref();
        self.dispatches += 1;
        let ordinal = self.dispatches;
        let matching = previous.map_or(0, |p| {
            p.items
                .iter()
                .zip(&items)
                .take_while(|(a, b)| a == b)
                .count()
        });
        let comparable = previous.is_some_and(|p| {
            !p.items.is_empty()
                && p.items.len() == matching
                && p.model == model
                && p.tools == tools
                && p.reasoning == reasoning
        });
        if !comparable {
            self.misses = 0;
            self.affinity = Affinity::Automatic;
            self.turn_state = None;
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
            items,
            tools,
            reasoning,
        });
        (ordinal, comparable)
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
        self.bind_turn(request);
        let (ordinal, comparable) = self.record_prefix(request, trace);
        let mut usage = sky::usage::Counts::default();
        let reply = self.exchange_once(
            Endpoint {
                transport,
                url,
                key,
            },
            data,
            history,
            deadline,
            &mut usage,
        );
        if matches!(reply, Ok((200, _))) {
            self.observe_cache(comparable, &usage);
        } else {
            self.misses = 0;
            self.previous_input_tokens = None;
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
                    (
                        "turn_state_available",
                        JsonValue::Bool(self.turn_state.is_some()),
                    ),
                    ("input_tokens", number(usage.input)),
                    ("cached_input_tokens", number(usage.cached)),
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
        }: Endpoint<'_>,
        data: &[u8],
        history: Context,
        deadline: Instant,
        usage: &mut sky::usage::Counts,
    ) -> Result<(u16, Vec<u8>), u16> {
        let mut headers = vec![
            ("authorization".to_string(), format!("Bearer {key}")),
            ("content-type".to_string(), "application/json".to_string()),
            ("accept".to_string(), "text/event-stream".to_string()),
        ];
        if self.affinity == Affinity::Trying
            && let Some(state) = &self.turn_state
        {
            headers.push(("x-codex-turn-state".into(), state.clone()));
        }
        let mut response = super::net::exchange_connected(
            transport, "POST", url, &headers, data, deadline, MAX_WIRE,
        )
        .map_err(|e| e.status())?;
        if response.status != 200 {
            return Err(response.status);
        }
        // Pin the route that most recently processed the shared prefix. Once
        // recovery starts, keep that token stable for this attempt at reuse.
        if self.affinity == Affinity::Automatic
            && let Some(state) = response.codex_turn_state()
        {
            self.turn_state = Some(state.to_owned());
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
                    *usage = sky::usage::Counts::from_provider(raw);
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
                            Some("subscription_sharing_usage_limit_exceeded") => 429,
                            Some("subscription_sharing_usage_unavailable") => 403,
                            _ => 502,
                        });
                    }
                    _ => {
                        continue;
                    }
                };
                let out = self.completion(&result, length, history, key)?;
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
        let head = super::super::net::read_request_head(socket, 8192).unwrap();
        let (_, value) = head
            .headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .unwrap();
        let size: usize = std::str::from_utf8(value).unwrap().parse().unwrap();
        let remaining = size.checked_sub(head.rest.len()).unwrap();
        let read = std::io::copy(&mut socket.take(remaining as u64), &mut std::io::sink()).unwrap();
        assert_eq!(read, remaining as u64);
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
        for limit in [1, 12000] {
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
    fn hits_unknown_estimates_and_small_prefixes_do_not_enable_affinity() {
        let mut adapter = Conversation {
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
            assert!(adapter.affinity == Affinity::Automatic);
        }
    }

    #[test]
    fn only_a_continuation_replays_the_first_server_routing_token() {
        use std::{io::Write, net::TcpListener, thread};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url =
            super::super::net::parse_url(&format!("http://{}/", listener.local_addr().unwrap()))
                .unwrap();
        let peer = thread::spawn(move || {
            for (index, expected) in [
                None,
                None,
                None,
                Some("route-A"),
                Some("route-A"),
                None,
                None,
                None,
            ]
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
                let next = if expected.is_some() {
                    "ignored-rotation"
                } else {
                    "route-A"
                };
                let cached = if index == 7 { 2048 } else { 0 };
                let body = format!(
                    r#"data: {{"type":"response.completed","response":{{"status":"completed","output":[],"usage":{{"input_tokens":3200,"output_tokens":5,"input_tokens_details":{{"cached_tokens":{cached}}}}}}}}}

"#
                );
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nX-Codex-Turn-State: {next}\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        let temp = super::super::util::TempDir::new().unwrap();
        let trace = temp.path().join("events.jsonl");
        std::fs::File::create(&trace).unwrap();
        let mut adapter = Conversation::default();
        let mut messages = vec![parse(r#"{"role":"user","content":"first task"}"#)];
        for step in 0..8 {
            let key = if step == 7 {
                "second-credential"
            } else {
                "first-credential"
            };
            adapter.bind_credential(key);
            if step == 6 {
                messages.push(parse(r#"{"role":"user","content":"follow-up task"}"#));
            }
            let (request, history) = adapter.request(&worker(messages.clone())).unwrap();
            let wire = json::stringify(&request);
            adapter
                .send(
                    &url,
                    key,
                    (&request, wire.as_bytes()),
                    history,
                    Instant::now() + Duration::from_secs(5),
                    Some(&trace),
                )
                .unwrap();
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
        assert_eq!(sent, [false, false, false, true, true, false, false, false]);
        let ordinals: Vec<_> = log
            .lines()
            .map(parse)
            .filter(|row| row.get("event").and_then(JsonValue::as_str) == Some("responses_usage"))
            .map(|r| r.get("request").unwrap().as_u64().unwrap())
            .collect();
        assert_eq!(ordinals, [1, 2, 3, 4, 5, 6, 7, 8]);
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
    fn every_dispatched_failure_is_terminal_and_usage_is_private() {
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
            (refused(502), 502u16),
            (refused(503), 503),
            (refused(504), 504),
            (String::new(), 502),
            (sse(incomplete), 502),
            (sse(failure), 429),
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
        assert_eq!(rows.len(), 12);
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
            rows[11].get("cached_input_tokens").unwrap().as_u64(),
            Some(1152)
        );
        assert_eq!(rows[11].get("status").unwrap().as_u64(), Some(429));
    }
}
