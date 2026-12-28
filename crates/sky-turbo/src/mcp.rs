use crate::compress::distill_check_output;
use crate::provider::ModelGateway;
use crate::store::{cancel_run, load_receipt};
use crate::types::{Contract, ProviderConfig, Receipt, SKY_TURBO_VERSION};
use crate::worker::{execute_delegation, execute_delegation_batch, now_ns};
use crate::workspace::apply_verified_receipt;
use serde_json::{Value, json};
use std::path::Path;

fn json_rpc_result(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn json_rpc_error(id: &Value, code: i64, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}).to_string()
}

fn mcp_tool_text(text: String, is_error: bool) -> Value {
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": is_error
    })
}

fn format_mcp_receipt(rec: &Receipt) -> Value {
    let compact_checks: Vec<Value> = rec
        .checks
        .iter()
        .map(|c| {
            if c.passed {
                json!({"id": c.id, "passed": true, "ms": c.elapsed_ms})
            } else {
                json!({
                    "id": c.id,
                    "passed": false,
                    "exit": c.exit_code,
                    "error": distill_check_output(&c.stdout, &c.stderr)
                })
            }
        })
        .collect();
    let mut obj = serde_json::Map::new();
    obj.insert("request_id".into(), json!(rec.request_id));
    obj.insert("state".into(), json!(rec.state));
    obj.insert("candidate".into(), json!(rec.candidate_dir));
    obj.insert("changed_files".into(), json!(rec.changed_files));
    if !rec.applied_files.is_empty() {
        obj.insert("applied_files".into(), json!(rec.applied_files));
    }
    obj.insert("checks".into(), Value::Array(compact_checks));
    obj.insert(
        "usage".into(),
        json!({
            "turns": rec.usage.turns,
            "in": rec.usage.input_tokens,
            "cached": rec.usage.cached_input_tokens,
            "out": rec.usage.output_tokens,
            "cache_hit": rec.usage.cache_hit
        }),
    );
    if let Some(diff) = &rec.unified_diff {
        obj.insert("unified_diff".into(), json!(diff));
    }
    if let Some(tok) = &rec.apply_token {
        obj.insert("apply_token".into(), json!(tok));
    }
    if let Some(art) = &rec.verified_artifact {
        obj.insert("verified_artifact".into(), json!(art));
    }
    if !rec.summary.is_empty() {
        obj.insert("summary".into(), json!(rec.summary));
    }
    if let Some(code) = &rec.error_code {
        obj.insert("error_code".into(), json!(code));
    }
    if let Some(msg) = &rec.error_message {
        obj.insert("error_message".into(), json!(msg));
    }
    Value::Object(obj)
}

fn tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "sky_delegate",
                "description": "Delegate a bounded edit or computation. Returns the verified candidate and apply token unless auto_apply is requested.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project": {"type": "string"},
                        "request_id": {"type": "string"},
                        "task": {"type": "string"},
                        "read": {"type": "array", "items": {"type": "string"}},
                        "check_inputs": {"type": "array", "items": {"type": "string"}},
                        "write": {"type": "array", "items": {"type": "string"}},
                        "create": {"type": "array", "items": {"type": "string"}},
                        "checks": {"type": "array", "items": {"type": "string"}},
                        "return_file": {"type": "string"},
                        "scope_dir": {"type": "string"},
                        "query": {"type": "string"},
                        "auto_checks": {"type": "boolean"},
                        "auto_context": {"type": "boolean"},
                        "enable_cache": {"type": "boolean"},
                        "enable_sandbox": {"type": "boolean"},
                        "turbo_mode": {"type": "boolean"},
                        "max_turns": {"type": "integer","minimum":1,"maximum":64},
                        "max_output_tokens": {"type": "integer","minimum":1,"maximum":crate::types::MAX_OUTPUT_TOKENS_CEILING,"default":crate::types::DEFAULT_MAX_OUTPUT_TOKENS,"description":"Total output tokens across turns, also capped by provider configuration."},
                        "max_context_bytes": {"type": "integer","minimum":1,"maximum":512000},
                        "check_timeout_ms": {"type": "integer","minimum":1,"maximum":120000},
                        "auto_apply": {"type": "boolean"}
                    },
                    "required": ["project", "request_id", "task"]
                }
            },
            {
                "name": "sky_delegate_batch",
                "description": "Run 1..=8 non-overlapping tasks in parallel.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tasks": {"type": "array", "items": {"type": "object"}}
                    },
                    "required": ["tasks"]
                }
            },
            {
                "name": "sky_apply",
                "description": "Apply verified candidate via apply_token.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project": {"type": "string"},
                        "request_id": {"type": "string"},
                        "apply_token": {"type": "string"}
                    },
                    "required": ["project", "request_id", "apply_token"]
                }
            },
            {
                "name": "sky_result",
                "description": "Get receipt for request_id.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project": {"type": "string"},
                        "request_id": {"type": "string"}
                    },
                    "required": ["project", "request_id"]
                }
            },
            {
                "name": "sky_status",
                "description": "Check run state and usage.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project": {"type": "string"},
                        "request_id": {"type": "string"}
                    },
                    "required": ["project", "request_id"]
                }
            },
            {
                "name": "sky_cancel",
                "description": "Cancel running task.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project": {"type": "string"},
                        "request_id": {"type": "string"}
                    },
                    "required": ["project", "request_id"]
                }
            },
            {
                "name": "sky_policy",
                "description": "Report runtime policy.",
                "inputSchema": {"type": "object", "properties": {}}
            }
        ]
    })
}

#[cfg(test)]
pub fn handle_mcp_line<G: ModelGateway + Sync>(
    line: &str,
    provider: &ProviderConfig,
    runs_root: &Path,
    db_path: &Path,
    gateway: &G,
) -> Option<String> {
    match parse_request(line) {
        Ok(root) => handle_request(&root, false, provider, runs_root, db_path, gateway),
        Err(reply) => reply,
    }
}

pub fn parse_request(line: &str) -> Result<Value, Option<String>> {
    if line.trim().is_empty() {
        return Err(None);
    }
    serde_json::from_str(line).map_err(|e| {
        Some(json_rpc_error(
            &Value::Null,
            -32700,
            &format!("parse error: {e}"),
        ))
    })
}

pub fn busy_reply(root: &Value) -> Option<String> {
    Some(json_rpc_error(
        root.get("id")?,
        -32000,
        "Sky request queue full",
    ))
}

type Keys = Vec<(String, String)>;

/// The reader holds only weak references. A rejected or completed request
/// automatically leaves the registry when the work item is dropped.
#[derive(Default)]
pub struct Pending(Vec<std::sync::Weak<Keys>>);

impl Pending {
    pub fn track(&mut self, root: &Value) -> std::sync::Arc<Keys> {
        self.0.retain(|entry| entry.strong_count() > 0);
        let mut keys = Keys::new();
        let args = &root["params"]["arguments"];
        let mut append = |a: &Value| {
            if let (Some(p), Some(id)) = (a["project"].as_str(), a["request_id"].as_str())
                && Path::new(p).is_absolute()
                && crate::contract::validate_request_id(id).is_ok()
                && a["task"].is_string()
            {
                keys.push((p.to_owned(), id.to_owned()));
            }
        };
        if root.get("id").is_some() {
            match root["params"]["name"].as_str() {
                Some("sky_run" | "sky_delegate") => append(args),
                Some("sky_delegate_batch") => {
                    if let Some(items) = args["tasks"].as_array()
                        && items.len() <= 8
                    {
                        for item in items {
                            append(item);
                        }
                    }
                }
                _ => {}
            }
        }
        let ticket = std::sync::Arc::new(keys);
        self.0.push(std::sync::Arc::downgrade(&ticket));
        ticket
    }

    pub fn contains(&self, root: &Value) -> bool {
        let args = &root["params"]["arguments"];
        self.0
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .any(|keys| {
                keys.iter().any(|(p, id)| {
                    args["project"] == p.as_str() && args["request_id"] == id.as_str()
                })
            })
    }
}

fn cancel_pending(
    db_path: &Path,
    project: &str,
    request_id: &str,
    pending: bool,
) -> crate::types::SkyResult<bool> {
    let now = now_ns();
    if pending
        && crate::store::insert_receipt(
            db_path,
            &Receipt {
                project: project.to_owned(),
                request_id: request_id.to_owned(),
                state: "CANCELLED".into(),
                summary: "cancelled before start".into(),
                error_code: Some("CANCELLED".into()),
                error_message: Some("cancelled before start".into()),
                created_at_ns: now,
                updated_at_ns: now,
                ..Receipt::default()
            },
        )?
    {
        return Ok(true);
    }
    cancel_run(db_path, project, request_id, now)
}

pub fn handle_request<G: ModelGateway + Sync>(
    root: &Value,
    pending: bool,
    provider: &ProviderConfig,
    runs_root: &Path,
    db_path: &Path,
    gateway: &G,
) -> Option<String> {
    let id = root.get("id")?;
    let method = root.get("method").and_then(Value::as_str).unwrap_or("");

    match method {
        "initialize" => Some(json_rpc_result(
            id,
            json!({
                "protocolVersion": root.pointer("/params/protocolVersion")
                    .and_then(Value::as_str).filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18"))
                    .unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "sky-turbo", "version": SKY_TURBO_VERSION}
            }),
        )),
        "ping" => Some(json_rpc_result(id, json!({}))),
        "tools/list" => Some(json_rpc_result(id, tools_list())),
        "tools/call" => {
            let Some(params) = root.get("params") else {
                return Some(json_rpc_error(id, -32602, "missing params"));
            };
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let Some(args) = params.get("arguments") else {
                return Some(json_rpc_error(id, -32602, "missing arguments"));
            };

            match tool_name {
                "sky_delegate" | "sky_run" => {
                    let Ok(contract) = serde_json::from_value::<Contract>(args.clone()) else {
                        return Some(json_rpc_error(
                            id,
                            -32602,
                            "invalid Sky delegation arguments",
                        ));
                    };
                    let reply = match execute_delegation(
                        &contract, provider, runs_root, db_path, gateway,
                    ) {
                        Ok(rec) => {
                            let is_err = rec.state != "SUCCEEDED";
                            mcp_tool_text(format_mcp_receipt(&rec).to_string(), is_err)
                        }
                        Err(e) => mcp_tool_text(
                            json!({"error": e.code(), "message": e.to_string()}).to_string(),
                            true,
                        ),
                    };
                    Some(json_rpc_result(id, reply))
                }
                "sky_delegate_batch" => {
                    let Ok(tasks) = serde_json::from_value::<Vec<Contract>>(args["tasks"].clone())
                    else {
                        return Some(json_rpc_error(id, -32602, "invalid Sky delegation batch"));
                    };
                    let reply = match execute_delegation_batch(
                        &tasks, provider, runs_root, db_path, gateway,
                    ) {
                        Ok(recs) => {
                            let any_err = recs.iter().any(|r| r.state != "SUCCEEDED");
                            let compact: Vec<Value> = recs.iter().map(format_mcp_receipt).collect();
                            mcp_tool_text(Value::Array(compact).to_string(), any_err)
                        }
                        Err(e) => mcp_tool_text(
                            json!({"error": e.code(), "message": e.to_string()}).to_string(),
                            true,
                        ),
                    };
                    Some(json_rpc_result(id, reply))
                }
                "sky_apply" => {
                    let project = args.get("project").and_then(Value::as_str).unwrap_or("");
                    let req_id = args.get("request_id").and_then(Value::as_str).unwrap_or("");
                    let token = args
                        .get("apply_token")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let reply = match load_receipt(db_path, project, req_id) {
                        Ok(Some(mut rec)) => match apply_verified_receipt(&rec, token) {
                            Ok(applied) => {
                                rec.applied_files = applied;
                                rec.apply_token = None;
                                rec.updated_at_ns = crate::worker::now_ns();
                                let saved = crate::store::save_receipt(db_path,&rec).is_ok();
                                mcp_tool_text(json!({"ok": true, "request_id": req_id, "applied_files": rec.applied_files, "receipt_saved":saved}).to_string(),false)
                            },
                            Err(e) => mcp_tool_text(
                                json!({"error": e.code(), "message": e.to_string()}).to_string(),
                                true,
                            ),
                        },
                        Ok(None) => mcp_tool_text(
                            json!({"error": "NOT_FOUND", "message": format!("no receipt for {req_id}")}).to_string(),
                            true,
                        ),
                        Err(e) => mcp_tool_text(
                            json!({"error": e.code(), "message": e.to_string()}).to_string(),
                            true,
                        ),
                    };
                    Some(json_rpc_result(id, reply))
                }
                "sky_result" => {
                    let project = args.get("project").and_then(Value::as_str).unwrap_or("");
                    let req_id = args.get("request_id").and_then(Value::as_str).unwrap_or("");
                    let reply = match load_receipt(db_path, project, req_id) {
                        Ok(Some(rec)) => {
                            mcp_tool_text(serde_json::to_string(&rec).unwrap_or_default(), false)
                        }
                        Ok(None) => mcp_tool_text(
                            json!({"error": "NOT_FOUND", "message": format!("no receipt for {req_id}")}).to_string(),
                            true,
                        ),
                        Err(e) => mcp_tool_text(
                            json!({"error": e.code(), "message": e.to_string()}).to_string(),
                            true,
                        ),
                    };
                    Some(json_rpc_result(id, reply))
                }
                "sky_status" => {
                    let project = args.get("project").and_then(Value::as_str).unwrap_or("");
                    let req_id = args.get("request_id").and_then(Value::as_str).unwrap_or("");
                    let reply = match load_receipt(db_path, project, req_id) {
                        Ok(Some(rec)) => mcp_tool_text(
                            json!({
                                "request_id": rec.request_id,
                                "state": rec.state,
                                "turns": rec.usage.turns,
                                "input_tokens": rec.usage.input_tokens,
                                "output_tokens": rec.usage.output_tokens,
                                "cache_hit": rec.usage.cache_hit
                            })
                            .to_string(),
                            false,
                        ),
                        Ok(None) if pending => mcp_tool_text(
                            json!({"request_id":req_id,"state":"QUEUED","turns":0,
                                   "input_tokens":0,"output_tokens":0,"cache_hit":false}).to_string(),
                            false,
                        ),
                        Ok(None) => mcp_tool_text(
                            json!({"error": "NOT_FOUND", "message": format!("no receipt for {req_id}")}).to_string(),
                            true,
                        ),
                        Err(e) => mcp_tool_text(
                            json!({"error": e.code(), "message": e.to_string()}).to_string(),
                            true,
                        ),
                    };
                    Some(json_rpc_result(id, reply))
                }
                "sky_cancel" => {
                    let project = args.get("project").and_then(Value::as_str).unwrap_or("");
                    let req_id = args.get("request_id").and_then(Value::as_str).unwrap_or("");
                    let reply = match cancel_pending(db_path, project, req_id, pending) {
                        Ok(cancelled) => mcp_tool_text(
                            json!({"request_id": req_id, "cancelled": cancelled}).to_string(),
                            false,
                        ),
                        Err(e) => mcp_tool_text(
                            json!({"error": e.code(), "message": e.to_string()}).to_string(),
                            true,
                        ),
                    };
                    Some(json_rpc_result(id, reply))
                }
                "sky_policy" => Some(json_rpc_result(
                    id,
                    mcp_tool_text(
                        json!({
                            "schema": 2,
                            "engine": crate::checks::engine_name().unwrap_or("unavailable"),
                            "provider": provider.kind,
                            "model": provider.model,
                            "turbo_mode": true,
                            "compute_tool": "python3",
                            "cache": "blake3-sqlite-wal"
                        })
                        .to_string(),
                        false,
                    ),
                )),
                _ => Some(json_rpc_error(
                    id,
                    -32601,
                    &format!("unknown tool '{tool_name}'"),
                )),
            }
        }
        _ => Some(json_rpc_error(
            id,
            -32601,
            &format!("method not found: {method}"),
        )),
    }
}
