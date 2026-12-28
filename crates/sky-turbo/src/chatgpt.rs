use crate::provider::{ChatMessage, ModelTurnResponse, ToolCall};
use crate::types::{ProviderConfig, SkyError, SkyResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn shared_http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .redirects(0)
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(crate::provider::provider_read_timeout())
            .build()
    })
}

const OPENAI_API_BASE: &str = "https://api.openai.com/v1";
const CHATGPT_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
const TOOL_NAMESPACE: &str = "sky";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChatGptSessionFile {
    access_token: String,
    refresh_token: String,
    expires_at: i64,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn session_file_path(base_dir: &Path) -> PathBuf {
    base_dir.join("auth").join("chatgpt.json")
}

/// Loads a ChatGPT OAuth access token from `<base_dir>/auth/chatgpt.json`,
/// cached in memory until within 90s of expiry and auto-refreshed via `refresh_token`.
pub fn load_chatgpt_access_token(base_dir: &Path) -> SkyResult<String> {
    static CACHE: OnceLock<Mutex<Option<(PathBuf, String, i64)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let mut cache_guard = cache
        .lock()
        .map_err(|_| SkyError::Provider("session lock unavailable".into()))?;
    let now = now_epoch_secs();
    if let Some((cached_dir, tok, exp)) = cache_guard.as_ref()
        && cached_dir == base_dir
        && *exp > now + 90
    {
        return Ok(tok.clone());
    }

    let path = session_file_path(base_dir);
    let raw = fs::read_to_string(&path).map_err(|e| {
        SkyError::Provider(format!(
            "cannot read ChatGPT session '{}': {e}",
            path.display()
        ))
    })?;
    let mut sess: ChatGptSessionFile = serde_json::from_str(&raw)
        .map_err(|e| SkyError::Provider(format!("corrupt chatgpt.json: {e}")))?;

    if sess.expires_at > now + 90 {
        *cache_guard = Some((
            base_dir.to_path_buf(),
            sess.access_token.clone(),
            sess.expires_at,
        ));
        return Ok(sess.access_token);
    }

    let client_id = sess.client_id.clone().unwrap_or_default();
    if client_id.is_empty() || sess.refresh_token.is_empty() {
        return Ok(sess.access_token);
    }

    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(25))
        .build();
    let resp = agent
        .post(CHATGPT_TOKEN_URL)
        .send_form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &client_id),
            ("refresh_token", &sess.refresh_token),
            ("resource", OPENAI_API_BASE),
        ])
        .map_err(|e| SkyError::Provider(format!("ChatGPT token refresh failed: {e}")))?;
    let body: Value = serde_json::from_str(
        &resp
            .into_string()
            .map_err(|e| SkyError::Provider(format!("token refresh read: {e}")))?,
    )
    .map_err(|e| SkyError::Provider(format!("token refresh JSON: {e}")))?;

    let new_access = body
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| SkyError::Provider("refresh response missing access_token".into()))?;
    let new_refresh = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or(&sess.refresh_token);
    let expires_in = body
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);

    sess.access_token = new_access.to_string();
    sess.refresh_token = new_refresh.to_string();
    sess.expires_at = now_epoch_secs().saturating_add(expires_in);
    let updated = serde_json::to_vec_pretty(&sess)
        .map_err(|_| SkyError::Provider("cannot encode session".into()))?;
    let temp = path.with_file_name(format!(".session-{}", crate::worker::now_ns()));
    crate::workspace::new_file(&temp, &updated)?;
    if fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(SkyError::Provider("cannot save refreshed session".into()));
    }
    *cache_guard = Some((
        base_dir.to_path_buf(),
        sess.access_token.clone(),
        sess.expires_at,
    ));
    Ok(sess.access_token)
}

/// Calls OpenAI Responses API (`POST /v1/responses`) directly in Rust — zero Python bridge,
/// with stable `prompt_cache_key`, `reasoning.effort`, and SSE parsing.
pub fn call_chatgpt_responses(
    config: &ProviderConfig,
    system_prompt: &str,
    messages: &[ChatMessage],
    tools_json: &Value,
    max_output_tokens: u64,
    cache_key: &str,
) -> SkyResult<ModelTurnResponse> {
    crate::provider::validate_endpoint(config)?;
    let token = if !config.api_key.is_empty() {
        config.api_key.clone()
    } else if !config.chatgpt_base_dir.is_empty() {
        load_chatgpt_access_token(Path::new(&config.chatgpt_base_dir))?
    } else {
        return Err(SkyError::Provider(
            "chatgpt provider requires SKY_API_KEY or chatgpt_base_dir".into(),
        ));
    };

    let mut inputs = vec![json!({
        "role": "developer",
        "content": system_prompt
    })];
    for m in messages {
        if m.role == "tool" {
            inputs.push(json!({
                "type": "function_call_output",
                "call_id": m.tool_call_id.as_deref().unwrap_or("call_0"),
                "output": m.content
            }));
            continue;
        }
        for r_item in &m.reasoning_items {
            inputs.push(r_item.clone());
        }
        if !m.content.is_empty() {
            let role = if m.role == "system" {
                "developer"
            } else {
                m.role.as_str()
            };
            inputs.push(json!({
                "role": role,
                "content": m.content
            }));
        }
        for tc in &m.tool_calls {
            inputs.push(json!({
                "type": "function_call",
                "call_id": tc.id,
                "namespace": TOOL_NAMESPACE,
                "name": tc.name,
                "arguments": tc.arguments_json
            }));
        }
    }

    let mut ns_tools = Vec::new();
    if let Some(arr) = tools_json.as_array() {
        for t in arr {
            if let Some(f) = t.get("function") {
                let mut obj = f.as_object().cloned().unwrap_or_default();
                obj.insert("type".into(), json!("function"));
                obj.insert("strict".into(), json!(false));
                ns_tools.push(Value::Object(obj));
            }
        }
    }

    let mut body = json!({
        "model": config.model,
        "input": inputs,
        "stream": true,
        "store": false,
        "max_output_tokens": max_output_tokens,
        "prompt_cache_key": cache_key,
        "include": ["reasoning.encrypted_content"],
    });
    if !ns_tools.is_empty() {
        body["tools"] = json!([{
            "type": "namespace",
            "name": TOOL_NAMESPACE,
            "description": "Tools governed by the Sky task contract.",
            "tools": ns_tools
        }]);
    }
    if !config.reasoning_effort.is_empty() {
        body["reasoning"] = json!({"effort": config.reasoning_effort});
    }

    let api_base = config.base_url.trim_end_matches('/');
    let url = format!("{api_base}/responses");

    let agent = shared_http_agent();
    let payload_str = serde_json::to_string(&body).map_err(|e| SkyError::Json(e.to_string()))?;
    let resp = agent
        .post(&url)
        .set("Content-Type", "application/json")
        .set("Authorization", &format!("Bearer {token}"))
        .send_string(&payload_str)
        .map_err(|e| match e {
            ureq::Error::Status(code, _) => SkyError::Provider(format!("Responses HTTP {code}")),
            ureq::Error::Transport(_) => SkyError::Provider("Responses transport error".into()),
        })?;

    parse_responses_sse(BufReader::new(resp.into_reader()))
}

pub fn parse_responses_sse<R: BufRead>(reader: R) -> SkyResult<ModelTurnResponse> {
    let mut final_response: Option<Value> = None;
    let mut incomplete = false;

    for line in reader.lines() {
        let line = line.map_err(|e| SkyError::Provider(format!("SSE read error: {e}")))?;
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        let kind = ev.get("type").and_then(Value::as_str).unwrap_or("");
        let response = ev.get("response").unwrap_or(&ev);
        if matches!(kind, "response.failed" | "response.cancelled" | "error")
            || (matches!(kind, "response.completed" | "response.incomplete")
                && matches!(
                    response.get("status").and_then(Value::as_str),
                    Some("failed" | "cancelled")
                ))
        {
            // A terminal failure may still carry billable counters. Do not
            // forward its partial output or any diagnostic text as a tool call.
            if response.get("usage").is_some_and(Value::is_object) {
                return Ok(ModelTurnResponse {
                    finish_reason: "provider_error".into(),
                    usage: crate::provider::parse_openai_usage(response),
                    ..Default::default()
                });
            }
            return Err(SkyError::Provider("Responses stream failed".into()));
        }
        if kind == "response.completed" || kind == "response.incomplete" {
            incomplete = kind == "response.incomplete";
            if let Some(r) = ev.get("response") {
                final_response = Some(r.clone());
            }
            break;
        }
    }

    let resp = final_response.ok_or_else(|| {
        SkyError::Provider("Responses SSE ended without terminal response".into())
    })?;

    let mut content = String::new();
    let mut tool_calls = Vec::new();
    let mut reasoning_items = Vec::new();
    if let Some(output) = resp.get("output").and_then(Value::as_array) {
        for item in output {
            match item.get("type").and_then(Value::as_str) {
                Some("reasoning") => {
                    reasoning_items.push(item.clone());
                }
                Some("message") => {
                    if let Some(parts) = item.get("content").and_then(Value::as_array) {
                        for part in parts {
                            if part.get("type").and_then(Value::as_str) == Some("output_text")
                                && let Some(t) = part.get("text").and_then(Value::as_str)
                            {
                                content.push_str(t);
                            }
                        }
                    }
                }
                Some("function_call") => {
                    let id = item
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_0")
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let args = item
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
                _ => {}
            }
        }
    }

    let usage = crate::provider::parse_openai_usage(&resp);

    let finish_reason =
        if incomplete || resp.get("status").and_then(Value::as_str) == Some("incomplete") {
            "length".to_string()
        } else if !tool_calls.is_empty() {
            "tool_calls".to_string()
        } else {
            "stop".to_string()
        };

    Ok(ModelTurnResponse {
        content,
        tool_calls,
        finish_reason,
        usage,
        reasoning_items,
    })
}
