//! Explicit target list is the MCP authority. Hold a snapshot until restart.
use super::*;
use sky::mcp_server::ClientGuide;
use sky::mcp_server::rpc::{error_response, parse_frame, read_frame, result_response};
use std::{collections::BTreeMap, io, thread};

struct Active {
    id: Value,
    request: String,
    control: controller::Control,
    handle: thread::JoinHandle<()>,
}

const REMOTE_INSTRUCTIONS: &str = "Only use a user-authorized SSH target. If a brief exists, send only 'Follow <path>' plus missing constraints. Inspect the receipt and relevant changes. Expand review for risk, gaps or requirements. Never auto-apply.";
const EXEC_MS: u64 = sky::mcp_server::TERMINAL_TOOL_TIMEOUT_SECONDS * 1000;

fn instructions(guide: ClientGuide) -> String {
    let policy = crate::info_hook::guidance();
    if guide == ClientGuide::Native {
        return format!("{policy} {REMOTE_INSTRUCTIONS}");
    }
    format!(
        "{policy} {REMOTE_INSTRUCTIONS} Use one concise functions.exec for Sky and all requested follow-ups:\n\
         // @exec: {{\"yield_time_ms\": {EXEC_MS}}}\n\
         Await r. If r.isError || JSON.parse(r.content[0].text).state!=='SUCCEEDED', print r and exit(). \
         Then await explicit follow-ups in order, stopping on error. Print only last result or first failure. No store/load."
    )
}

fn tools(targets: &BTreeMap<String, Target>, guide: ClientGuide) -> Value {
    let names = util::strings(&targets.keys().cloned().collect::<Vec<_>>());
    let delegate = match guide {
        ClientGuide::Codex => format!(
            "Pinned SSH. Never auto-apply. Start functions.exec with:\n\
             // @exec: {{\"yield_time_ms\": {EXEC_MS}}}\n\
             Await SUCCEEDED without polling. Chain requested follow-ups in the same cell, stopping on error. \
             If yielded, use functions.wait.",
        ),
        ClientGuide::Native => "Run one pinned SSH task without polling. Review the SUCCEEDED receipt. Never auto-apply.".into(),
    };
    let mut list = Vec::new();
    for (name, description) in [
        ("sky_delegate", delegate.as_str()),
        (
            "sky_status",
            "Check an outstanding SSH job by its original target and request_id.",
        ),
        (
            "sky_result",
            "Recover a missing SSH receipt using the original target and request_id. Do not resubmit.",
        ),
        (
            "sky_cancel",
            "Request cancellation of a remote job. Check its final status.",
        ),
    ] {
        let text = || obj(vec![("type", s("string"))]);
        let mut fields = vec![
            (
                "target",
                obj(vec![("type", s("string")), ("enum", names.clone())]),
            ),
            ("request_id", text()),
        ];
        if name == "sky_delegate" {
            fields.push(("task", text()));
        }
        let required = Value::Array(fields.iter().map(|(k, _)| s(*k)).collect());
        let schema = obj(vec![
            ("type", s("object")),
            ("properties", obj(fields)),
            ("required", required),
            ("additionalProperties", Value::Bool(false)),
        ]);
        list.push(obj(vec![
            ("name", s(name)),
            ("description", s(description)),
            ("inputSchema", schema),
        ]));
    }
    obj(vec![("tools", Value::Array(list))])
}

fn call(
    base: &Path,
    targets: &BTreeMap<String, Target>,
    active: &mut BTreeMap<String, Active>,
    id: &Value,
    params: &Value,
) -> Result<Option<Value>, String> {
    let name = require_str(params, "name")?;
    if !matches!(
        name.as_str(),
        "sky_delegate" | "sky_result" | "sky_cancel" | "sky_status"
    ) {
        return Err("Unknown remote tool".into());
    }
    let args = params.get("arguments").ok_or("Missing arguments")?;
    let key = require_str(args, "target")?;
    let target = targets.get(&key).ok_or("Target not granted")?.clone();
    let request = accounts::name(&require_str(args, "request_id")?)?.to_owned();
    let mut fields = vec![("request_id", s(&request))];
    if name == "sky_delegate" {
        fields.push(("task", s(require_str(args, "task")?)))
    }
    if args.as_object().unwrap().len() != fields.len() + 1 {
        return Err("Remote scope is fixed by the operator".into());
    }
    if let Some(job) = active.get(&key) {
        if request != job.request || name == "sky_delegate" {
            return Err("Target busy".into());
        }
        let state = if name == "sky_cancel" {
            job.control.cancel();
            "CANCELLING"
        } else {
            "IN_PROGRESS"
        };
        return Ok(Some(obj(vec![
            ("state", s(state)),
            ("request_id", s(request)),
        ])));
    }
    let control = controller::Control::default();
    let args = obj(fields);
    if name != "sky_delegate" {
        return controller::call(base, &target, &name, args, control).map(Some);
    }
    let base = base.to_owned();
    let channel = control.clone();
    let rpc_id = id.clone();
    let handle = thread::spawn(move || {
        let result = controller::call(&base, &target, &name, args, channel);
        let _ = session_mcp::write_response(&result_response(
            rpc_id,
            session_mcp::content(result, false),
        ));
    });
    active.insert(
        key,
        Active {
            id: id.clone(),
            request,
            control,
            handle,
        },
    );
    Ok(None)
}
pub fn serve(base: &Path, opts: &Opts) -> Result<i32, String> {
    if !opts.flags.is_empty()
        || opts
            .values
            .keys()
            .any(|k| !matches!(k.as_str(), "base" | "target"))
    {
        return Err("Use only --target and --base for remote MCP".into());
    }
    let targets = selected(base, opts)?;
    let mut active = BTreeMap::<String, Active>::new();
    let mut reader = io::stdin().lock();
    let mut client_guide = None;
    while let Ok(Some(frame)) = read_frame(&mut reader) {
        active.retain(|_, job| !job.handle.is_finished());
        let req = match parse_frame(&frame) {
            Ok(req) => req,
            Err(response) => {
                let _ = session_mcp::write_response(&response);
                if frame.oversized {
                    break;
                }
                continue;
            }
        };
        let Some(id) = req.id else {
            if req.method == "notifications/cancelled" {
                for job in active.values() {
                    if req.params.get("requestId") == Some(&job.id) {
                        job.control.cancel()
                    }
                }
            }
            continue;
        };
        let result = match req.method.as_str() {
            "initialize" => {
                let guide =
                    *client_guide.get_or_insert_with(|| ClientGuide::from_initialize(&req.params));
                result_response(
                    id,
                    obj(vec![
                        (
                            "protocolVersion",
                            s(sky::mcp_server::negotiate_protocol(get_str(
                                &req.params,
                                "protocolVersion",
                            ))),
                        ),
                        (
                            "serverInfo",
                            obj(vec![
                                ("name", s("sky-remote")),
                                ("version", s(crate::VERSION)),
                            ]),
                        ),
                        ("capabilities", obj(vec![("tools", obj(vec![]))])),
                        ("instructions", s(instructions(guide))),
                    ]),
                )
            }
            _ if client_guide.is_none() => error_response(id, -32600, "Initialize first"),
            "ping" => result_response(id, obj(vec![])),
            "tools/list" => result_response(id, tools(&targets, client_guide.unwrap())),
            "tools/call" => {
                let reply = match call(base, &targets, &mut active, &id, &req.params) {
                    Ok(None) => continue,
                    Ok(Some(v)) => Ok(v),
                    Err(e) => Err(e),
                };
                result_response(id, session_mcp::content(reply, false))
            }
            _ => error_response(id, -32601, "Unknown method"),
        };
        if session_mcp::write_response(&result).is_err() {
            break;
        }
    }
    for job in active.values() {
        job.control.cancel()
    }
    for (_, job) in active {
        let _ = job.handle.join();
    }
    Ok(0)
}
