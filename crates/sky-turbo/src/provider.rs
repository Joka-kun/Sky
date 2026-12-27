use crate::compress::estimate_tokens;
use crate::contract::blake3_hex;
use crate::types::{ProviderConfig, SkyError, SkyResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

// Allow a slow gateway to return its terminal response and usage before
// the client gives up. This bounds idle reads, not the whole worker job.
fn resolve_read_timeout(value: Option<&str>) -> Duration {
    let secs = value
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|n| (1..=600).contains(n))
        .unwrap_or(310);
    Duration::from_secs(secs)
}

pub(crate) fn provider_read_timeout() -> Duration {
    resolve_read_timeout(
        std::env::var("SKY_PROVIDER_READ_TIMEOUT_SECS")
            .ok()
            .as_deref(),
    )
}

#[test]
fn slow_provider_read_budget_is_bounded_and_configurable() {
    for invalid in [None, Some("0"), Some("601"), Some("not a number")] {
        assert_eq!(resolve_read_timeout(invalid).as_secs(), 310);
    }
    for secs in [1, 240, 600] {
        assert_eq!(
            resolve_read_timeout(Some(&secs.to_string())).as_secs(),
            secs
        );
    }
}

fn shared_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .redirects(0)
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(provider_read_timeout())
            .build()
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub reasoning_items: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub counters_present: bool,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTurnResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: String,
    pub usage: TokenUsage,
    #[serde(default)]
    pub reasoning_items: Vec<Value>,
}

pub trait ModelGateway {
    fn complete(
        &self,
        config: &ProviderConfig,
        system_prompt: &str,
        messages: &[ChatMessage],
        max_output_tokens: u64,
        turbo_mode: bool,
    ) -> SkyResult<ModelTurnResponse>;
}

pub struct HttpGateway;

pub fn validate_endpoint(config: &ProviderConfig) -> SkyResult<()> {
    if !matches!(config.kind.as_str(), "openai" | "anthropic" | "chatgpt")
        || config.model.trim().is_empty()
        || !(1..=crate::types::MAX_OUTPUT_TOKENS_CEILING).contains(&config.max_output_tokens)
    {
        return Err(SkyError::Provider(
            "choose openai, anthropic or chatgpt, a model and a valid token budget".into(),
        ));
    }
    let url = url::Url::parse(&config.base_url)
        .map_err(|_| SkyError::Provider("invalid provider URL".into()))?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https" || (local && url.scheme() == "http"))
    {
        return Err(SkyError::Provider(
            "use HTTPS or a loopback URL without embedded credentials".into(),
        ));
    }
    if config.kind == "chatgpt"
        && config.api_key.is_empty()
        && config.base_url.trim_end_matches('/') != "https://api.openai.com/v1"
    {
        return Err(SkyError::Provider(
            "ChatGPT session is restricted to its original API endpoint".into(),
        ));
    }
    Ok(())
}

impl ModelGateway for HttpGateway {
    fn complete(
        &self,
        config: &ProviderConfig,
        system_prompt: &str,
        messages: &[ChatMessage],
        max_output_tokens: u64,
        turbo_mode: bool,
    ) -> SkyResult<ModelTurnResponse> {
        validate_endpoint(config)?;
        if config.kind != "chatgpt" && config.api_key.is_empty() {
            return Err(SkyError::Provider(
                "missing API key for the selected provider".into(),
            ));
        }
        let cache_key = if config.prompt_cache_key.is_empty() {
            "sky-turbo-v1"
        } else {
            &config.prompt_cache_key
        };
        if config.kind == "chatgpt" {
            let tools = openai_tools(turbo_mode);
            crate::chatgpt::call_chatgpt_responses(
                config,
                system_prompt,
                messages,
                &tools,
                max_output_tokens,
                cache_key,
            )
        } else if config.kind == "anthropic" {
            call_anthropic(
                config,
                system_prompt,
                messages,
                max_output_tokens,
                turbo_mode,
            )
        } else {
            call_openai(
                config,
                system_prompt,
                messages,
                max_output_tokens,
                turbo_mode,
                cache_key,
            )
        }
    }
}

#[allow(dead_code)]
pub struct ScriptedGateway {
    replies: Vec<ModelTurnResponse>,
    idx: AtomicUsize,
}

#[allow(dead_code)]
impl ScriptedGateway {
    pub fn new(replies: Vec<ModelTurnResponse>) -> Self {
        Self {
            replies,
            idx: AtomicUsize::new(0),
        }
    }
}

impl ModelGateway for ScriptedGateway {
    fn complete(
        &self,
        _config: &ProviderConfig,
        _system_prompt: &str,
        _messages: &[ChatMessage],
        _max_output_tokens: u64,
        _turbo_mode: bool,
    ) -> SkyResult<ModelTurnResponse> {
        let cur = self.idx.fetch_add(1, Ordering::SeqCst);
        self.replies.get(cur).cloned().ok_or_else(|| {
            SkyError::Provider(format!("scripted gateway exhausted after {cur} turns"))
        })
    }
}

pub struct MeteredGateway {
    replies: Vec<ModelTurnResponse>,
    prefix_cache: bool,
    idx: AtomicUsize,
    prev_bytes: AtomicUsize,
}

impl MeteredGateway {
    pub fn new(replies: Vec<ModelTurnResponse>, prefix_cache: bool) -> Self {
        Self {
            replies,
            prefix_cache,
            idx: AtomicUsize::new(0),
            prev_bytes: AtomicUsize::new(0),
        }
    }
}

impl ModelGateway for MeteredGateway {
    fn complete(
        &self,
        _config: &ProviderConfig,
        system_prompt: &str,
        messages: &[ChatMessage],
        _max_output_tokens: u64,
        _turbo_mode: bool,
    ) -> SkyResult<ModelTurnResponse> {
        let mut serialized = String::with_capacity(2048);
        serialized.push_str(system_prompt);
        serialized.push('\n');
        for m in messages {
            serialized.push_str(&m.role);
            serialized.push_str(": ");
            serialized.push_str(&m.content);
            serialized.push('\n');
            for tc in &m.tool_calls {
                serialized.push_str(&tc.name);
                serialized.push_str(&tc.arguments_json);
                serialized.push('\n');
            }
        }
        let input_tokens = estimate_tokens(&serialized);
        let cur = self.idx.fetch_add(1, Ordering::SeqCst);
        let prev_len = self.prev_bytes.swap(serialized.len(), Ordering::SeqCst);
        let resp = self.replies.get(cur).cloned().ok_or_else(|| {
            SkyError::Provider(format!("metered gateway exhausted after {cur} turns"))
        })?;
        let cached_input_tokens =
            if self.prefix_cache && prev_len >= 256 && prev_len <= serialized.len() {
                (prev_len / 4) as u64
            } else {
                0
            };
        let mut out_bytes = resp.content.len();
        for tc in &resp.tool_calls {
            out_bytes += tc.name.len() + tc.arguments_json.len();
        }
        let output_tokens = if out_bytes == 0 {
            8
        } else {
            (out_bytes as u64).div_ceil(4) + 8
        };
        Ok(ModelTurnResponse {
            usage: TokenUsage {
                input_tokens,
                cached_input_tokens,
                output_tokens,
                ..Default::default()
            },
            ..resp
        })
    }
}

fn openai_tools(turbo_mode: bool) -> Value {
    if turbo_mode {
        // Minimal 4-tool set in turbo_mode: saves ~250 schema tokens/turn and structurally
        // prevents multi-turn edit -> run_checks -> finish chains.
        return json!([
            {
                "type": "function",
                "function": {
                    "name": "batch_edit_verify",
                    "description": "Apply edits/writes and check. Pass finishes.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "edits": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "path": {"type": "string"},
                                        "symbol": {"type": "string"},
                                        "line_start": {"type": "integer"},
                                        "line_end": {"type": "integer"},
                                        "target": {"type": "string"},
                                        "replacement": {"type": "string"},
                                        "content": {"type": "string"}
                                    },
                                    "required": ["path"]
                                }
                            }
                        },
                        "required": ["edits"]
                    }
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "compute_and_verify",
                    "description": "Python 3 opens full Read files. path saves and checks stdout; omit to inspect.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "code": {"type": "string"},
                            "path": {"type": "string"}
                        },
                        "required": ["code"]
                    }
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "code_read",
                    "description": "Read scoped lines [start..end], offset in bytes.",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string"},
                            "start": {"type": "integer"},
                            "end": {"type": "integer"},
                            "offset": {"type": "integer"}
                        },
                        "required": ["path"]
                    }
                }
            },
            {
                "type": "function",
                "function": {
                    "name": "finish",
                    "description": "Finish with summary.",
                    "parameters": {
                        "type": "object",
                        "properties": {"summary": {"type": "string"}},
                        "required": ["summary"]
                    }
                }
            }
        ]);
    }
    json!([
        {
            "type": "function",
            "function": {
                "name": "code_read",
                "description": "Read scoped lines or hex rows, text offset in bytes",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "start": {"type": "integer"},
                        "end": {"type": "integer"},
                        "offset": {"type": "integer"}
                    },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "code_write",
                "description": "Write full content to a declared write/create file",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"}
                    },
                    "required": ["path", "content"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "code_edit",
                "description": "Replace exact target substring in a declared write file",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "target": {"type": "string"},
                        "replacement": {"type": "string"}
                    },
                    "required": ["path", "target", "replacement"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "run_checks",
                "description": "Run contract verification checks",
                "parameters": {"type": "object", "properties": {}}
            }
        },
        {
            "type": "function",
            "function": {
                "name": "finish",
                "description": "Complete the task with a brief summary",
                "parameters": {
                    "type": "object",
                    "properties": {"summary": {"type": "string"}},
                    "required": ["summary"]
                }
            }
        }
    ])
}

pub fn encode_openai_request(
    config: &ProviderConfig,
    system_prompt: &str,
    messages: &[ChatMessage],
    max_output_tokens: u64,
    turbo_mode: bool,
    cache_key: &str,
) -> Value {
    let mut wire_msgs = vec![json!({"role": "system", "content": system_prompt})];
    for m in messages {
        let mut obj = serde_json::Map::new();
        obj.insert("role".into(), json!(m.role));
        obj.insert("content".into(), json!(m.content));
        if let Some(tcid) = &m.tool_call_id {
            obj.insert("tool_call_id".into(), json!(tcid));
        }
        if !m.tool_calls.is_empty() {
            let tcs: Vec<Value> = m
                .tool_calls
                .iter()
                .map(|tc| {
                    json!({
                        "id": tc.id,
                        "type": "function",
                        "function": {"name": tc.name, "arguments": tc.arguments_json}
                    })
                })
                .collect();
            obj.insert("tool_calls".into(), Value::Array(tcs));
        }
        wire_msgs.push(Value::Object(obj));
    }
    let key = if cache_key.is_empty() {
        format!("sky-turbo-{}", &blake3_hex(system_prompt.as_bytes())[..12])
    } else {
        cache_key.to_string()
    };
    let mut req = json!({
        "model": config.model,
        "max_tokens": max_output_tokens,
        "prompt_cache_key": key,
        "tools": openai_tools(turbo_mode),
        "messages": wire_msgs,
    });
    if !config.reasoning_effort.is_empty() {
        req["reasoning_effort"] = json!(config.reasoning_effort);
    }
    req
}

pub(crate) fn parse_openai_usage(v: &Value) -> TokenUsage {
    let Some(u) = v.get("usage") else {
        return TokenUsage::default();
    };
    let inp = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let out = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = u
        .get("prompt_tokens_details")
        .or_else(|| u.get("input_tokens_details"))
        .and_then(|d| d.get("cached_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    TokenUsage {
        counters_present: u
            .get("prompt_tokens")
            .or_else(|| u.get("input_tokens"))
            .is_some_and(Value::is_u64)
            && u.get("completion_tokens")
                .or_else(|| u.get("output_tokens"))
                .is_some_and(Value::is_u64)
            && u.get("prompt_tokens_details")
                .or_else(|| u.get("input_tokens_details"))
                .and_then(|d| d.get("cached_tokens"))
                .is_some_and(Value::is_u64)
            && cached <= inp,
        reasoning_tokens: u
            .get("completion_tokens_details")
            .or_else(|| u.get("output_tokens_details"))
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(Value::as_u64),
        input_tokens: inp,
        cached_input_tokens: cached,
        output_tokens: out,
    }
}

pub fn parse_openai_response(raw: &str) -> SkyResult<ModelTurnResponse> {
    let trimmed = raw.trim();
    if trimmed.starts_with("data:") || trimmed.starts_with("event:") || trimmed.starts_with(':') {
        let mut content = String::new();
        let mut fragments = std::collections::BTreeMap::<u64, ToolCall>::new();
        let mut finish_reason = String::new();
        let mut usage = TokenUsage::default();
        let mut got_any = false;

        for line in trimmed.lines() {
            let l = line.trim();
            let Some(payload) = l.strip_prefix("data:") else {
                continue;
            };
            let payload = payload.trim();
            if payload.is_empty() {
                continue;
            }
            if payload == "[DONE]" {
                break;
            }
            let v = serde_json::from_str::<Value>(payload)
                .map_err(|_| SkyError::Provider("malformed Chat Completions stream".into()))?;
            if v.get("error").is_some_and(|e| !e.is_null()) {
                return Err(SkyError::Provider("Chat Completions stream failed".into()));
            }
            let u = parse_openai_usage(&v);
            if u.input_tokens > 0 || u.output_tokens > 0 || u.cached_input_tokens > 0 {
                usage = u;
            }
            if let Some(first) = v
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
            {
                got_any = true;
                if let Some(fr) = first.get("finish_reason").and_then(Value::as_str)
                    && !fr.is_empty()
                {
                    finish_reason = fr.to_string();
                }
                if let Some(msg) = first.get("delta").or_else(|| first.get("message")) {
                    if let Some(c) = msg.get("content").and_then(Value::as_str) {
                        content.push_str(c);
                    }
                    if let Some(arr) = msg.get("tool_calls").and_then(Value::as_array) {
                        for (pos, tc) in arr.iter().enumerate() {
                            let index = tc
                                .get("index")
                                .and_then(Value::as_u64)
                                .unwrap_or(pos as u64);
                            let current = fragments.entry(index).or_insert_with(|| ToolCall {
                                id: String::new(),
                                name: String::new(),
                                arguments_json: String::new(),
                            });
                            if let Some(id) = tc.get("id").and_then(Value::as_str) {
                                if !current.id.is_empty() && id != current.id {
                                    return Err(SkyError::Provider(
                                        "conflicting tool call IDs".into(),
                                    ));
                                }
                                current.id = id.into();
                            }
                            if let Some(name) = tc.pointer("/function/name").and_then(Value::as_str)
                            {
                                current.name.push_str(name);
                            }
                            if let Some(part) =
                                tc.pointer("/function/arguments").and_then(Value::as_str)
                            {
                                current.arguments_json.push_str(part);
                            }
                        }
                    }
                }
            }
        }
        if !got_any || finish_reason.is_empty() {
            return Err(SkyError::Provider(
                "Chat Completions stream ended before completion".into(),
            ));
        }
        let tool_calls: Vec<_> = fragments.into_values().collect();
        if tool_calls
            .iter()
            .any(|t| t.id.is_empty() || t.name.is_empty())
        {
            return Err(SkyError::Provider("incomplete streamed tool call".into()));
        }
        return Ok(ModelTurnResponse {
            content,
            tool_calls,
            finish_reason,
            usage,
            reasoning_items: Vec::new(),
        });
    }

    let v: Value = serde_json::from_str(trimmed)
        .map_err(|e| SkyError::Provider(format!("invalid OpenAI JSON: {e}")))?;
    let usage = parse_openai_usage(&v);
    let first = v
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .ok_or_else(|| SkyError::Provider("OpenAI response missing choices[0]".into()))?;
    let finish_reason = first
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop")
        .to_string();
    let msg = first
        .get("message")
        .ok_or_else(|| SkyError::Provider("OpenAI choice missing message".into()))?;
    let content = msg
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut tool_calls = Vec::new();
    if let Some(arr) = msg.get("tool_calls").and_then(Value::as_array) {
        for tc in arr {
            let id = tc
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call_0")
                .to_string();
            if let Some(func) = tc.get("function") {
                let name = func
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = func
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}")
                    .to_string();
                if !name.is_empty() {
                    tool_calls.push(ToolCall {
                        id,
                        name,
                        arguments_json: args,
                    });
                }
            }
        }
    }
    Ok(ModelTurnResponse {
        content,
        tool_calls,
        finish_reason,
        usage,
        reasoning_items: Vec::new(),
    })
}

fn call_openai(
    config: &ProviderConfig,
    system_prompt: &str,
    messages: &[ChatMessage],
    max_output_tokens: u64,
    turbo_mode: bool,
    cache_key: &str,
) -> SkyResult<ModelTurnResponse> {
    let url = format!("{}/chat/completions", config.base_url.trim_end_matches('/'));
    let payload = encode_openai_request(
        config,
        system_prompt,
        messages,
        max_output_tokens,
        turbo_mode,
        cache_key,
    );
    let agent = shared_agent();
    let mut req = agent.post(&url).set("Content-Type", "application/json");
    if !config.api_key.is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", config.api_key));
    }
    let body_str = serde_json::to_string(&payload).map_err(|e| SkyError::Json(e.to_string()))?;
    let resp = req.send_string(&body_str).map_err(|e| match e {
        ureq::Error::Status(code, _) => SkyError::Provider(format!("OpenAI HTTP {code}")),
        ureq::Error::Transport(_) => SkyError::Provider("OpenAI transport error".into()),
    })?;
    let text = resp
        .into_string()
        .map_err(|e| SkyError::Provider(format!("OpenAI read body error: {e}")))?;
    parse_openai_response(&text)
}

pub fn parse_anthropic_response(raw: &str) -> SkyResult<ModelTurnResponse> {
    let v: Value = serde_json::from_str(raw.trim())
        .map_err(|e| SkyError::Provider(format!("invalid Anthropic JSON: {e}")))?;
    let finish_reason = v
        .get("stop_reason")
        .and_then(Value::as_str)
        .unwrap_or("end_turn")
        .to_string();
    let usage = v
        .get("usage")
        .map(|u| TokenUsage {
            counters_present: [
                "input_tokens",
                "output_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ]
            .iter()
            .all(|k| u.get(k).is_some_and(Value::is_u64)),
            reasoning_tokens: None,
            input_tokens: [
                "input_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ]
            .iter()
            .filter_map(|key| u.get(*key)?.as_u64())
            .fold(0u64, u64::saturating_add),
            cached_input_tokens: u
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output_tokens: u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        })
        .unwrap_or_default();
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    if let Some(arr) = v.get("content").and_then(Value::as_array) {
        for item in arr {
            match item.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = item.get("text").and_then(Value::as_str) {
                        content.push_str(t);
                    }
                }
                Some("tool_use") => {
                    let id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("toolu_0")
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let args = item
                        .get("input")
                        .map(|i| i.to_string())
                        .unwrap_or_else(|| "{}".into());
                    if !name.is_empty() {
                        tool_calls.push(ToolCall {
                            id,
                            name,
                            arguments_json: args,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    Ok(ModelTurnResponse {
        content,
        tool_calls,
        finish_reason,
        usage,
        reasoning_items: Vec::new(),
    })
}

fn anthropic_payload(
    config: &ProviderConfig,
    system_prompt: &str,
    messages: &[ChatMessage],
    max_output_tokens: u64,
    turbo_mode: bool,
) -> SkyResult<Value> {
    let mut wire = Vec::new();
    for m in messages {
        if m.role == "tool" {
            let id = m
                .tool_call_id
                .as_ref()
                .ok_or_else(|| SkyError::Provider("missing tool use id".into()))?;
            wire.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":m.content}]}));
        } else {
            let mut blocks = Vec::new();
            if !m.content.is_empty() {
                blocks.push(json!({"type":"text","text":m.content}));
            }
            for tc in &m.tool_calls {
                let input: Value = serde_json::from_str(&tc.arguments_json)
                    .map_err(|_| SkyError::Provider("invalid tool arguments".into()))?;
                blocks.push(json!({"type":"tool_use","id":tc.id,"name":tc.name,"input":input}));
            }
            wire.push(json!({"role":m.role,"content":blocks}));
        }
    }
    let schema = openai_tools(turbo_mode);
    let tools: Vec<_> = schema
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            let f = &t["function"];
            json!({"name":f["name"],"description":f["description"],"input_schema":f["parameters"]})
        })
        .collect();
    Ok(json!({
        "model": config.model,
        "max_tokens": max_output_tokens,
        "system": [{"type":"text","text":system_prompt,"cache_control":{"type":"ephemeral"}}],
        "messages":wire, "tools":tools
    }))
}

fn call_anthropic(
    config: &ProviderConfig,
    system_prompt: &str,
    messages: &[ChatMessage],
    max_output_tokens: u64,
    turbo_mode: bool,
) -> SkyResult<ModelTurnResponse> {
    let url = format!("{}/messages", config.base_url.trim_end_matches('/'));
    let payload = anthropic_payload(
        config,
        system_prompt,
        messages,
        max_output_tokens,
        turbo_mode,
    )?;
    let agent = shared_agent();
    let resp = agent
        .post(&url)
        .set("Content-Type", "application/json")
        .set("x-api-key", &config.api_key)
        .set("anthropic-version", "2023-06-01")
        .send_string(&payload.to_string())
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => SkyError::Provider(format!("Anthropic HTTP {code}")),
            ureq::Error::Transport(_) => SkyError::Provider("Anthropic transport error".into()),
        })?;
    let text = resp
        .into_string()
        .map_err(|e| SkyError::Provider(format!("Anthropic read error: {e}")))?;
    parse_anthropic_response(&text)
}

#[test]
fn fused_tools_do_not_require_or_request_a_summary() {
    let tools = openai_tools(true);
    let list = tools.as_array().unwrap();
    assert_eq!(list.len(), 4);
    for t in &list[..2] {
        assert!(
            t["function"]["parameters"]["properties"]
                .get("summary")
                .is_none()
        );
    }
    assert_eq!(list[2]["function"]["name"], "code_read");
    assert_eq!(list[3]["function"]["name"], "finish");
    assert!(list[3]["function"]["parameters"]["properties"]["summary"].is_object());
}
