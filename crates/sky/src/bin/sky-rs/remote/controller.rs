//! Controller side of the Sky v1 stdio relay. Only the installed local
//! provider bridge sees provider credentials. Never forward provider headers.
use super::*;
use std::{
    io::{BufReader, Write},
    process::{ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

#[derive(Default, Clone)]
pub(super) struct Control(Arc<Mutex<(bool, Option<ChildStdin>)>>);
impl Control {
    pub fn cancel(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.0 = true;
        if let Some(mut out) = state.1.take() {
            let _ = out.write_all(b"cancel\n");
        }
    }
    fn cancelled(&self) -> bool {
        self.0.lock().map(|state| state.0).unwrap_or(true)
    }
    fn send(&self, frame: &Value) -> Result<(), String> {
        let mut state = self.0.lock().map_err(|_| "Broken SSH writer")?;
        let out = state.1.as_mut().ok_or("SSH job cancelled")?;
        writeln!(out, "{}", json::stringify(frame))
            .and_then(|_| out.flush())
            .map_err(|_| "SSH write failed".into())
    }
}
fn request(frame: &Value, seq: u64, cfg: &config::ConfigFile) -> Result<Vec<u8>, String> {
    if seq > 32
        || frame.get("v").and_then(Value::as_u64) != Some(1)
        || frame.get("n").and_then(Value::as_u64) != Some(seq)
        || get_str(frame, "type") != Some("request")
    {
        return Err("Invalid SSH relay sequence".into());
    }
    let raw = sky::b64::decode_standard(&require_str(frame, "body_b64")?)
        .map_err(|_| "Invalid request encoding")?;
    if raw.len() > sky::model_client::MAX_REQUEST_BODY_BYTES
        || require_str(frame, "sha256")? != sky::sha256::hex(&raw)
    {
        return Err("Invalid SSH request digest or length".into());
    }
    let body =
        util::parse_json(std::str::from_utf8(&raw).map_err(|_| "Invalid SSH model request")?)?;
    if get_str(&body, "model") != Some(cfg.model.as_str())
        || body.get("stream").and_then(Value::as_bool) != Some(true)
        || !body
            .get("max_tokens")
            .and_then(Value::as_u64)
            .is_some_and(|v| v > 0 && v <= cfg.max_output_tokens)
        || body.get("messages").and_then(Value::as_array).is_none()
        || body.as_object().unwrap().iter().any(|(k, _)| {
            !matches!(
                k.as_str(),
                "model"
                    | "messages"
                    | "tools"
                    | "stream"
                    | "stream_options"
                    | "max_tokens"
                    | "reasoning_effort"
            )
        })
    {
        return Err("SSH model request violates controller limits".into());
    }
    Ok(raw)
}

fn forward(
    control: &Control,
    bridge: &provider::Bridge,
    seq: u64,
    raw: &[u8],
    deadline: Instant,
) -> Result<(), String> {
    let url = provider::endpoint(&bridge.url)?;
    let headers = vec![
        ("authorization".into(), format!("Bearer {}", bridge.token)),
        ("content-type".into(), "application/json".into()),
    ];
    // The operator may cancel while a provider is still generating. Stop
    // relaying immediately and drain the terminal receipt from the runner.
    let (tx, rx) = mpsc::sync_channel(1);
    let raw = raw.to_vec();
    thread::spawn(move || {
        let result = (|| -> Result<_, String> {
            let mut reply = net::exchange("POST", &url, &headers, &raw, deadline)
                .map_err(|_| "Controller model connection failed")?;
            let bytes = if reply.status == 200 {
                reply
                    .read_to_end(16 * 1024 * 1024)
                    .map_err(|_| "Incomplete controller model response")?
            } else {
                Vec::new()
            };
            Ok((reply.status, bytes))
        })();
        let _ = tx.send(result);
    });
    let (status, bytes) = loop {
        if control.cancelled() {
            return Ok(());
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(reply) => break reply?,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(_) => return Err("Controller model request stopped".into()),
        }
    };
    let send = |kind: &str, a, b| {
        control.send(&obj(vec![
            ("v", n(1)),
            ("n", n(seq)),
            ("type", s(kind)),
            a,
            b,
        ]))
    };
    send(
        "headers",
        ("status", n(status.into())),
        ("headers", obj(vec![])),
    )?;
    for (i, chunk) in bytes.chunks(8192).enumerate() {
        send(
            "chunk",
            ("seq", n(i as u64)),
            ("data_b64", s(sky::b64::encode_standard(chunk))),
        )?;
    }
    send(
        "end",
        ("bytes", n(bytes.len() as u64)),
        ("sha256", s(sky::sha256::hex(&bytes))),
    )
}

pub(super) fn call(
    base: &Path,
    target: &Target,
    tool: &str,
    args: Value,
    control: Control,
) -> Result<Value, String> {
    let cfg = target.controller.then(|| config::load(base)).transpose()?;
    if cfg
        .as_ref()
        .is_some_and(|v| v.provider_name == "controller")
    {
        return Err("Configure a model on the local controller".into());
    }
    let req = obj(vec![
        ("tool", s(tool)),
        ("args", args),
        ("controller", Value::Bool(target.controller)),
        ("model", util::opt_s(cfg.as_ref().map(|v| v.model.as_str()))),
    ]);
    if json::stringify(&req).len() >= LIMIT {
        return Err("SSH request too large".into());
    }
    let cmd = format!(
        "{}/bin/sky-rs __remote-worker --base {} --policy-sha256 {}",
        target.root, target.root, target.sha
    );
    let mut ssh = Command::new("ssh");
    ssh.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "SystemRoot",
        "SSH_AUTH_SOCK",
        "TMPDIR",
        "TEMP",
    ] {
        if let Some(v) = std::env::var_os(key) {
            ssh.env(key, v);
        }
    }
    let mut child = ssh
        .args([
            "-T",
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ForwardX11=no",
            "-o",
            "ClearAllForwardings=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "ServerAliveInterval=15",
            "-o",
            "ServerAliveCountMax=2",
            "--",
            &target.host,
            &cmd,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Cannot start OpenSSH")?;
    let (tx, rx) = mpsc::sync_channel(2);
    let mut out = BufReader::new(child.stdout.take().ok_or("Missing SSH output")?);
    thread::spawn(move || {
        while let Ok(Some(value)) = session_mcp::read(&mut out, 1_048_576) {
            if tx.send(value).is_err() {
                break;
            }
        }
    });
    let outcome = (|| {
        {
            let mut state = control.0.lock().map_err(|_| "Broken SSH writer")?;
            if state.0 {
                return Err("Cancelled".into());
            }
            state.1 = child.stdin.take();
        }
        control.send(&req)?;
        let deadline =
            Instant::now() + Duration::from_secs(if tool == "sky_delegate" { 720 } else { 30 });
        let mut bridge = None;
        let mut seq = 0;
        loop {
            let frame=rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|_|"SSH runner stopped or timed out. Check host trust, installation, model, mode and policy pin.")?;
            if let Some(result) = frame.get("result") {
                return Ok(result.clone());
            }
            if let Some(err) = get_str(&frame, "error") {
                return Err(err.to_owned());
            }
            if tool != "sky_delegate" || !target.controller {
                return Err("Unexpected inference request".into());
            }
            if control.cancelled() {
                continue;
            }
            seq += 1;
            let cfg = cfg.as_ref().ok_or("Controller not enabled")?;
            let raw = request(&frame, seq, cfg)?;
            if bridge.is_none() {
                bridge = cfg.worker_route(base)?.1;
            }
            if let Err(error) = forward(
                &control,
                bridge.as_ref().ok_or("Missing controller bridge")?,
                seq,
                &raw,
                deadline,
            ) && !control.cancelled()
            {
                return Err(error);
            }
        }
    })();
    control.0.lock().unwrap_or_else(|e| e.into_inner()).1.take();
    // Bound teardown even if remote shell startup or termination hangs.
    let end = Instant::now() + Duration::from_secs(3);
    while child.try_wait().ok() == Some(None) {
        if Instant::now() >= end {
            let _ = child.kill();
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.wait();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(body: &str) -> Value {
        obj(vec![
            ("v", n(1)),
            ("n", n(1)),
            ("type", s("request")),
            ("sha256", s(sky::sha256::hex(body.as_bytes()))),
            ("body_b64", s(sky::b64::encode_standard(body.as_bytes()))),
        ])
    }
    #[test]
    fn model_and_budget_are_owned_by_the_controller() {
        let cfg=config::parse_text(r#"{"base_url":"http://127.0.0.1:1/v1","model":"fixture","api_key_env":"TEST_KEY","max_output_tokens":1000,"reasoning_effort":"high"}"#).unwrap();
        let body = r#"{"model":"fixture","stream":true,"max_tokens":500,"messages":[]}"#;
        assert_eq!(request(&frame(body), 1, &cfg).unwrap(), body.as_bytes());
        assert!(request(&frame(body), 2, &cfg).is_err());
        for text in [
            body.replace("fixture", "other"),
            body.replace("500", "1001"),
            body.replace("true", "false"),
            body.replace("messages", "extra"),
        ] {
            assert!(request(&frame(&text), 1, &cfg).is_err());
        }
        let mut bad = frame(body);
        util::set_field(&mut bad, "sha256", s("wrong"));
        assert!(request(&bad, 1, &cfg).is_err());
    }
}
