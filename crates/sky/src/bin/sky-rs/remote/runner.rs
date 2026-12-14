//! Linux side. Keep the existing policy validator, job manager, receipts and
//! container path. A single delegated job owns the relay for its lifetime.
use super::*;
use std::{
    io::{self, BufRead, Read},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
struct Frames(mpsc::Receiver<Vec<u8>>, io::Cursor<Vec<u8>>);
impl Read for Frames {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.position() == self.1.get_ref().len() as u64 {
            let Ok(data) = self.0.recv() else {
                return Ok(0);
            };
            self.1 = io::Cursor::new(data);
        }
        self.1.read(buf)
    }
}
fn input(cancel: Arc<AtomicBool>) -> (Frames, mpsc::SyncSender<Vec<u8>>) {
    let (tx, rx) = mpsc::sync_channel(4);
    // Keep the model pipe open until the job manager has acknowledged
    // cancellation. An early EOF would race the CANCEL marker and turn a
    // cancelled job into a provider failure.
    let keepalive = tx.clone();
    thread::spawn(move || {
        let mut reader = io::stdin().lock();
        loop {
            let mut data = Vec::new();
            if reader
                .by_ref()
                .take(32769)
                .read_until(b'\n', &mut data)
                .is_err()
                || data.last() != Some(&b'\n')
                || data.len() > 32768
                || data == b"cancel\n"
            {
                break;
            }
            if tx.send(data).is_err() {
                return;
            }
        }
        cancel.store(true, Ordering::Release);
    });
    (Frames(rx, io::Cursor::new(Vec::new())), keepalive)
}
pub fn run(base: &Path, opts: &Opts) -> Result<i32, String> {
    let sha = opts.one("policy-sha256").ok_or("Missing pin")?;
    digest(sha)?;
    let policy_path = base.join("policies").join(format!("{sha}.json"));
    let binary = std::env::current_exe().map_err(|_| "Cannot resolve executable")?;
    let policy = sky::mcp_server::verify_standalone(&policy_path, sha, binary)?;
    if get_str(&policy, "installation") != base.to_str()
        || !matches!(get_str(&policy, "engine"), Some("docker" | "podman"))
        || policy
            .get("scoped_inputs")
            .and_then(Value::as_array)
            .is_none()
        || policy.get("allow_apply").and_then(Value::as_bool) != Some(false)
    {
        return Err("SSH requires a scoped, candidate-only Docker or Podman policy".into());
    }
    let cfg = config::load(base)?;
    let model = get_str(&policy, "model").unwrap_or(&cfg.model);
    let req = session_mcp::read(&mut io::stdin().lock(), LIMIT)?.ok_or("Missing SSH request")?;
    let tool = require_str(&req, "tool")?;
    let args = req.get("args").ok_or("Missing arguments")?;
    let registration = obj(vec![
        ("policy", s(policy_path.display().to_string())),
        ("policy_sha256", s(sha)),
    ]);
    let relay = cfg.provider_name == "controller";
    if req.get("controller").and_then(Value::as_bool) != Some(relay) {
        return Err("Controller mode mismatch".into());
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let scratch = util::TempDir::new_in(&base.join("runtime"))?;
    if relay
        && get_str(&req, "model") != Some(model)
        && matches!(tool.as_str(), "sky_policy" | "sky_delegate")
    {
        return Err("Controller and runner models differ".into());
    }
    let _keepalive;
    let bridge = if tool == "sky_delegate" {
        let reader;
        (reader, _keepalive) = input(cancel.clone());
        if relay {
            Some(provider::Bridge::ssh_relay(
                scratch.path().join("relay"),
                model,
                reader,
            )?)
        } else {
            None
        }
    } else {
        None
    };
    let mut client = session_mcp::Connection::start_with(&registration, bridge.as_ref())?;
    let result = match tool.as_str() {
        "sky_policy" => {
            client.tool("sky_policy", obj(vec![]))?;
            let mut report = obj(vec![
                ("policy_sha256", s(sha)),
                ("engine", policy.get("engine").unwrap().clone()),
                ("model", s(model)),
                ("controller", Value::Bool(relay)),
                ("version", s(crate::VERSION)),
            ]);
            let free = util::available_space(base).ok();
            let ready = config::report_run_disk(&mut report, free);
            util::set_field(&mut report, "ok", Value::Bool(ready));
            if !ready {
                let reason = match free {
                    Some(_) => "Insufficient free space on the remote installation volume",
                    None => "Cannot measure free space on the remote installation volume",
                };
                util::set_field(&mut report, "error", s(reason));
            }
            Ok(report)
        }
        "sky_status" | "sky_result" | "sky_cancel" => client.tool(&tool, args.clone()),
        "sky_delegate" => delegate(&mut client, args, &cancel),
        _ => Err("Unknown SSH tool".into()),
    };
    let reply = match result {
        Ok(data) => obj(vec![("result", data)]),
        Err(err) => obj(vec![("error", s(err))]),
    };
    session_mcp::write_response(&reply).map_err(|_| "Cannot deliver receipt")?;
    Ok(0)
}
fn delegate(
    client: &mut session_mcp::Connection,
    args: &Value,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    let id = obj(vec![("request_id", s(require_str(args, "request_id")?))]);
    let mut state = client.tool("sky_submit", args.clone())?;
    let mut cancelling = false;
    while !session_mcp::terminal(&state) {
        thread::sleep(Duration::from_millis(150));
        let action = if !cancelling && cancel.load(Ordering::Acquire) {
            cancelling = true;
            "sky_cancel"
        } else {
            "sky_status"
        };
        state = client.tool(action, id.clone())?;
    }
    client.tool("sky_result", id)
}
