// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{
    Adapter, AtomicBool, Deadline, INVALID_ARGUMENTS, JsonValue, NEVER_CANCELLED, OperatorGrant,
    Snapshot, UI_BOUNDS_EXCEEDED, UI_DENIED, UI_EXPIRED, UI_PERMISSION_DENIED, UI_STALE, UiKind,
    check_execution, parse_lexical_u64, valid_id, validate_snapshot_val,
};

pub struct UiBridgeProfile {
    kind: UiKind,
    host: String,
    surface: String,
    port: u16,
    timeout_ms: u64,
    auth_env: String,
    grant: OperatorGrant,
}

impl UiBridgeProfile {
    pub fn parse(val: &JsonValue) -> Result<Self, &'static str> {
        let entries = val.as_object().ok_or(INVALID_ARGUMENTS)?;
        if entries.len() != 7 {
            return Err(INVALID_ARGUMENTS);
        }

        let mut kind_raw: Option<&str> = None;
        let mut host_raw: Option<&str> = None;
        let mut surface_raw: Option<&str> = None;
        let mut endpoint_raw: Option<&str> = None;
        let mut timeout_ms_raw: Option<&str> = None;
        let mut auth_env_raw: Option<&str> = None;
        let mut grant_val: Option<&JsonValue> = None;

        for (k, v) in entries {
            match k.as_str() {
                "kind" => {
                    if kind_raw.is_some() {
                        return Err(INVALID_ARGUMENTS);
                    }
                    kind_raw = Some(v.as_str().ok_or(INVALID_ARGUMENTS)?);
                }
                "host" => {
                    if host_raw.is_some() {
                        return Err(INVALID_ARGUMENTS);
                    }
                    host_raw = Some(v.as_str().ok_or(INVALID_ARGUMENTS)?);
                }
                "surface" => {
                    if surface_raw.is_some() {
                        return Err(INVALID_ARGUMENTS);
                    }
                    surface_raw = Some(v.as_str().ok_or(INVALID_ARGUMENTS)?);
                }
                "endpoint" => {
                    if endpoint_raw.is_some() {
                        return Err(INVALID_ARGUMENTS);
                    }
                    endpoint_raw = Some(v.as_str().ok_or(INVALID_ARGUMENTS)?);
                }
                "timeout_ms" => {
                    if timeout_ms_raw.is_some() {
                        return Err(INVALID_ARGUMENTS);
                    }
                    timeout_ms_raw = Some(v.as_integer_lexeme().ok_or(INVALID_ARGUMENTS)?);
                }
                "auth_env" => {
                    if auth_env_raw.is_some() {
                        return Err(INVALID_ARGUMENTS);
                    }
                    auth_env_raw = Some(v.as_str().ok_or(INVALID_ARGUMENTS)?);
                }
                "grant" => {
                    if grant_val.is_some() {
                        return Err(INVALID_ARGUMENTS);
                    }
                    grant_val = Some(v);
                }
                _ => return Err(INVALID_ARGUMENTS),
            }
        }

        let kind_str = kind_raw.ok_or(INVALID_ARGUMENTS)?;
        let kind = match kind_str {
            "browser" => UiKind::Browser,
            "computer" => UiKind::Computer,
            _ => return Err(INVALID_ARGUMENTS),
        };

        let host = host_raw.ok_or(INVALID_ARGUMENTS)?;
        if !valid_id(host) {
            return Err(INVALID_ARGUMENTS);
        }

        let surface = surface_raw.ok_or(INVALID_ARGUMENTS)?;
        if !valid_id(surface) {
            return Err(INVALID_ARGUMENTS);
        }

        let endpoint = endpoint_raw.ok_or(INVALID_ARGUMENTS)?;
        let prefix = "http://127.0.0.1:";
        let suffix = "/sky-ui";
        if !endpoint.starts_with(prefix) || !endpoint.ends_with(suffix) {
            return Err(INVALID_ARGUMENTS);
        }
        let port_str = &endpoint[prefix.len()..endpoint.len() - suffix.len()];
        let port_u64 = parse_lexical_u64(port_str).map_err(|_| INVALID_ARGUMENTS)?;
        if !(1024..=65535).contains(&port_u64) {
            return Err(UI_BOUNDS_EXCEEDED);
        }
        let port = port_u64 as u16;

        let timeout_str = timeout_ms_raw.ok_or(INVALID_ARGUMENTS)?;
        let timeout_ms = parse_lexical_u64(timeout_str).map_err(|_| INVALID_ARGUMENTS)?;
        if timeout_ms < 100 || timeout_ms > ui_timeout_limit(kind) {
            return Err(UI_BOUNDS_EXCEEDED);
        }

        let auth_env = auth_env_raw.ok_or(INVALID_ARGUMENTS)?;
        if auth_env.len() < 5 || auth_env.len() > 32 {
            return Err(INVALID_ARGUMENTS);
        }
        if !auth_env.starts_with("SKY_") {
            return Err(INVALID_ARGUMENTS);
        }
        let rest = &auth_env[4..];
        let mut chars = rest.chars();
        let first = chars.next().ok_or(INVALID_ARGUMENTS)?;
        if !matches!(first, 'A'..='Z' | '_') {
            return Err(INVALID_ARGUMENTS);
        }
        for c in chars {
            if !matches!(c, 'A'..='Z' | '0'..='9' | '_') {
                return Err(INVALID_ARGUMENTS);
            }
        }

        let grant = OperatorGrant::parse(grant_val.ok_or(INVALID_ARGUMENTS)?)?;
        if grant.kind != kind || grant.host != host || grant.surface != surface {
            return Err(INVALID_ARGUMENTS);
        }

        Ok(UiBridgeProfile {
            kind,
            host: host.to_string(),
            surface: surface.to_string(),
            port,
            timeout_ms,
            auth_env: auth_env.to_string(),
            grant,
        })
    }

    pub fn auth_environment(&self) -> &str {
        &self.auth_env
    }

    pub fn kind(&self) -> UiKind {
        self.kind
    }
}

const UI_BACKEND_UNAVAILABLE: &str = "UI_BACKEND_UNAVAILABLE";

// Match the already bounded native host. Browser profiles retain their old cap.
fn ui_timeout_limit(kind: UiKind) -> u64 {
    match kind {
        UiKind::Browser => 10000,
        UiKind::Computer => 30000,
    }
}

pub fn local_ui_exchange(
    port: u16,
    token: &str,
    body: &str,
    timeout_ms: u64,
    expires_at: u64,
) -> Result<crate::json::JsonValue, &'static str> {
    local_ui_exchange_until(
        port,
        token,
        body,
        timeout_ms,
        expires_at,
        &NEVER_CANCELLED,
        Deadline::Unlimited,
    )
}

pub fn local_ui_exchange_until(
    port: u16,
    token: &str,
    body: &str,
    timeout_ms: u64,
    expires_at: u64,
    cancel: &AtomicBool,
    deadline: Deadline,
) -> Result<crate::json::JsonValue, &'static str> {
    // Preserve the public low-level API's existing 10-second bound.
    local_ui_exchange_with_timeout_limit(
        port,
        token,
        body,
        ExchangeBudget {
            timeout_ms,
            expires_at,
            timeout_limit: 10000,
        },
        cancel,
        deadline,
    )
}

struct ExchangeBudget {
    timeout_ms: u64,
    expires_at: u64,
    timeout_limit: u64,
}

struct BridgeAction<'a> {
    kind: UiKind,
    host: &'a str,
    surface: &'a str,
    reference: &'a str,
    action: &'a str,
    value: Option<&'a str>,
}

fn local_ui_exchange_with_timeout_limit(
    port: u16,
    token: &str,
    body: &str,
    ExchangeBudget {
        timeout_ms,
        expires_at,
        timeout_limit,
    }: ExchangeBudget,
    cancel: &AtomicBool,
    deadline: Deadline,
) -> Result<crate::json::JsonValue, &'static str> {
    let start_instant = std::time::Instant::now();
    let total_timeout = std::time::Duration::from_millis(timeout_ms);
    let poll_interval = std::time::Duration::from_millis(25);

    let check_time = || -> Result<std::time::Duration, &'static str> {
        check_execution(cancel, deadline)?;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| UI_EXPIRED)?;
        let grant_remaining = std::time::Duration::from_secs(expires_at)
            .checked_sub(now_unix)
            .filter(|left| !left.is_zero())
            .ok_or(UI_EXPIRED)?;
        let elapsed = start_instant.elapsed();
        if elapsed >= total_timeout {
            return Err(UI_BACKEND_UNAVAILABLE);
        }
        let remaining = total_timeout - elapsed;
        if remaining.is_zero() {
            return Err(UI_BACKEND_UNAVAILABLE);
        }
        let remaining = remaining.min(grant_remaining);
        Ok(match deadline {
            Deadline::Unlimited => remaining,
            Deadline::At(at) => {
                let task_remaining = at.saturating_duration_since(std::time::Instant::now());
                if task_remaining.is_zero() {
                    return Err("BUDGET_EXHAUSTED");
                }
                remaining.min(task_remaining)
            }
        })
    };

    // Validation
    if !(1024..=65535).contains(&port)
        || !(16..=128).contains(&token.len())
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
        || !(100..=timeout_limit).contains(&timeout_ms)
        || body.is_empty()
        || body.len() > 16384
        || expires_at == 0
        || crate::json::parse(body).is_err()
    {
        return Err(INVALID_ARGUMENTS);
    }

    let addr = std::net::SocketAddr::V4(std::net::SocketAddrV4::new(
        std::net::Ipv4Addr::new(127, 0, 0, 1),
        port,
    ));

    // Poll only an unconnected socket. Once connected, request bytes are sent
    // exactly once; cancellation never reconnects or replays an action.
    let mut stream = loop {
        let remaining = check_time()?.min(poll_interval);
        match std::net::TcpStream::connect_timeout(&addr, remaining) {
            Ok(stream) => break stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return Err(UI_BACKEND_UNAVAILABLE),
        }
    };

    let request = format!(
        "POST /sky-ui HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        port,
        token,
        body.len(),
        body
    );

    let mut req_bytes = request.as_bytes();
    while !req_bytes.is_empty() {
        let rem = check_time()?;
        stream
            .set_write_timeout(Some(rem.min(poll_interval)))
            .map_err(|_| UI_BACKEND_UNAVAILABLE)?;
        use std::io::Write;
        match stream.write(req_bytes) {
            Ok(0) => return Err(UI_BACKEND_UNAVAILABLE),
            Ok(n) => req_bytes = &req_bytes[n..],
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return Err(UI_BACKEND_UNAVAILABLE),
        }
    }

    let mut decoder = crate::http_body::Decoder::new();
    let mut header_buf = Vec::new();
    let mut policy_passed = false;
    let mut full_body = Vec::new();
    let mut read_buf = [0u8; 4096];

    while !decoder.is_complete() {
        let rem = check_time()?;
        stream
            .set_read_timeout(Some(rem.min(poll_interval)))
            .map_err(|_| UI_BACKEND_UNAVAILABLE)?;
        use std::io::Read;
        let n = match stream.read(&mut read_buf) {
            Ok(0) => return Err(UI_PERMISSION_DENIED),
            Ok(n) => n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return Err(UI_BACKEND_UNAVAILABLE),
        };

        let chunk = &read_buf[..n];

        if !policy_passed {
            header_buf.extend_from_slice(chunk);
            if let Some(pos) = header_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let header_len = pos + 4;
                if header_len > 8192 {
                    return Err(UI_BOUNDS_EXCEEDED);
                }
                let header_str =
                    std::str::from_utf8(&header_buf[..pos]).map_err(|_| UI_PERMISSION_DENIED)?;
                let mut lines = header_str.split("\r\n");
                let status_line = lines.next().ok_or(UI_PERMISSION_DENIED)?;
                if status_line != "HTTP/1.1 200 OK" {
                    return Err(UI_PERMISSION_DENIED);
                }

                let mut ct_count = 0usize;
                let mut cl_count = 0usize;

                for line in lines {
                    let (name, raw_val) = line.split_once(':').ok_or(UI_PERMISSION_DENIED)?;
                    if name.is_empty()
                        || !name.bytes().all(|b| {
                            matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z')
                        })
                    {
                        return Err(UI_PERMISSION_DENIED);
                    }
                    let val = raw_val.trim_matches(|c| c == ' ' || c == '\t');
                    if val.bytes().any(|b| b == b'\t' || b < 0x20 || b == 0x7f) {
                        return Err(UI_PERMISSION_DENIED);
                    }

                    if name.eq_ignore_ascii_case("Transfer-Encoding") {
                        return Err(UI_PERMISSION_DENIED);
                    } else if name.eq_ignore_ascii_case("Content-Type") {
                        ct_count += 1;
                        if ct_count > 1 {
                            return Err(UI_PERMISSION_DENIED);
                        }
                        if !val.eq_ignore_ascii_case("application/json")
                            && !val.eq_ignore_ascii_case("application/json; charset=utf-8")
                        {
                            return Err(UI_PERMISSION_DENIED);
                        }
                    } else if name.eq_ignore_ascii_case("Content-Length") {
                        cl_count += 1;
                        if cl_count > 1 {
                            return Err(UI_PERMISSION_DENIED);
                        }
                        if val.is_empty()
                            || !val.bytes().all(|b| b.is_ascii_digit())
                            || (val.len() > 1 && val.starts_with('0'))
                        {
                            return Err(UI_PERMISSION_DENIED);
                        }
                        let parsed: usize = val.parse().map_err(|_| UI_PERMISSION_DENIED)?;
                        if parsed > 65536 {
                            return Err(UI_BOUNDS_EXCEEDED);
                        }
                    }
                }

                if ct_count != 1 || cl_count != 1 {
                    return Err(UI_PERMISSION_DENIED);
                }

                policy_passed = true;
                let push_res = decoder.push(&header_buf).map_err(|e| {
                    if e == crate::http_body::HTTP_OVERSIZE {
                        UI_BOUNDS_EXCEEDED
                    } else {
                        UI_PERMISSION_DENIED
                    }
                })?;
                full_body.extend_from_slice(&push_res);
                if full_body.len() > 65536 {
                    return Err(UI_BOUNDS_EXCEEDED);
                }
                header_buf.clear();
            } else if header_buf.len() >= 8192 {
                return Err(UI_BOUNDS_EXCEEDED);
            }
        } else {
            let push_res = decoder.push(chunk).map_err(|e| {
                if e == crate::http_body::HTTP_OVERSIZE {
                    UI_BOUNDS_EXCEEDED
                } else {
                    UI_PERMISSION_DENIED
                }
            })?;
            full_body.extend_from_slice(&push_res);
            if full_body.len() > 65536 {
                return Err(UI_BOUNDS_EXCEEDED);
            }
        }
    }

    check_time()?;
    if decoder.status() != Some(200) {
        return Err(UI_PERMISSION_DENIED);
    }

    let body_str = std::str::from_utf8(&full_body).map_err(|_| UI_PERMISSION_DENIED)?;
    let parsed_json = crate::json::parse(body_str).map_err(|_| UI_PERMISSION_DENIED)?;

    fn check_token(v: &crate::json::JsonValue, token: &str) -> bool {
        match v {
            crate::json::JsonValue::Null | crate::json::JsonValue::Bool(_) => false,
            crate::json::JsonValue::Number(s) | crate::json::JsonValue::String(s) => {
                s.contains(token)
            }
            crate::json::JsonValue::Array(arr) => arr.iter().any(|item| check_token(item, token)),
            crate::json::JsonValue::Object(obj) => obj
                .iter()
                .any(|(k, val)| k.contains(token) || check_token(val, token)),
        }
    }

    if check_token(&parsed_json, token) {
        return Err(UI_PERMISSION_DENIED);
    }

    let _ = check_time()?;

    Ok(parsed_json)
}

fn is_valid_token(t: &str) -> bool {
    (16..=128).contains(&t.len())
        && t.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

fn parse_bridge_error(r: &JsonValue) -> &'static str {
    if r.as_object().map_or(0, |o| o.len()) != 2 {
        return UI_PERMISSION_DENIED;
    }
    match (r.get("acted"), r.get("code")) {
        (Some(JsonValue::Bool(false)), Some(JsonValue::String(c))) => match c.as_str() {
            "UI_DENIED" => UI_DENIED,
            "UI_PERMISSION_DENIED" => UI_PERMISSION_DENIED,
            "UI_STALE" => UI_STALE,
            "UI_EXPIRED" => UI_EXPIRED,
            "UI_BOUNDS_EXCEEDED" => UI_BOUNDS_EXCEEDED,
            "UI_BACKEND_UNAVAILABLE" => UI_BACKEND_UNAVAILABLE,
            _ => UI_PERMISSION_DENIED,
        },
        _ => UI_PERMISSION_DENIED,
    }
}

fn curr_secs() -> Result<u64, &'static str> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| UI_EXPIRED)
}

struct BridgeAdapter {
    profile: UiBridgeProfile,
    token: String,
    last: Option<Snapshot>,
}

impl BridgeAdapter {
    fn check_binding(&self, kind: UiKind, host: &str, surface: &str) -> Result<(), &'static str> {
        if kind != self.profile.kind || host != self.profile.host || surface != self.profile.surface
        {
            return Err(UI_PERMISSION_DENIED);
        }
        if curr_secs()? >= self.profile.grant.expires_at {
            return Err(UI_EXPIRED);
        }
        Ok(())
    }
}

impl BridgeAdapter {
    fn observe_with_budget(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
        cancel: &AtomicBool,
        deadline: Deadline,
    ) -> Result<Snapshot, &'static str> {
        self.last = None;
        check_execution(cancel, deadline)?;
        self.check_binding(kind, host, surface)?;
        let ks = match kind {
            UiKind::Browser => "browser",
            UiKind::Computer => "computer",
        };
        let req = JsonValue::Object(vec![
            (
                "action".to_string(),
                JsonValue::String("observe".to_string()),
            ),
            ("kind".to_string(), JsonValue::String(ks.to_string())),
            ("host".to_string(), JsonValue::String(host.to_string())),
            (
                "surface".to_string(),
                JsonValue::String(surface.to_string()),
            ),
        ]);
        let rep = local_ui_exchange_with_timeout_limit(
            self.profile.port,
            &self.token,
            &crate::json::stringify(&req),
            ExchangeBudget {
                timeout_ms: self.profile.timeout_ms,
                expires_at: self.profile.grant.expires_at,
                timeout_limit: ui_timeout_limit(self.profile.kind),
            },
            cancel,
            deadline,
        )?;
        if let Some(JsonValue::Bool(false)) = rep.get("acted") {
            return Err(parse_bridge_error(&rep));
        }
        match validate_snapshot_val(kind, &rep) {
            Ok(()) => (),
            Err(UI_BOUNDS_EXCEEDED) => return Err(UI_BOUNDS_EXCEEDED),
            Err(_) => return Err(UI_PERMISSION_DENIED),
        }
        let rh = rep.get("host").and_then(|v| v.as_str()).unwrap_or("");
        let rs = rep.get("surface").and_then(|v| v.as_str()).unwrap_or("");
        if rh != self.profile.host || rs != self.profile.surface {
            return Err(UI_PERMISSION_DENIED);
        }
        let dest = rep
            .get("destination")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !self.profile.grant.destinations.iter().any(|d| d == dest) {
            return Err(UI_PERMISSION_DENIED);
        }
        let rev = rep
            .get("revision")
            .and_then(|v| v.as_integer_lexeme())
            .and_then(|s| parse_lexical_u64(s).ok())
            .ok_or(UI_PERMISSION_DENIED)?;
        let marker = rep.get("marker").and_then(|v| v.as_str()).unwrap_or("");
        let refs_arr = rep
            .get("refs")
            .and_then(|v| v.as_array())
            .ok_or(UI_PERMISSION_DENIED)?;
        let mut refs_vec = Vec::with_capacity(refs_arr.len());
        for r in refs_arr {
            refs_vec.push(r.as_str().ok_or(UI_PERMISSION_DENIED)?);
        }
        let snap = match Snapshot::new(kind, rh, rs, dest, rev, marker, &refs_vec) {
            Ok(s) => s,
            Err(UI_BOUNDS_EXCEEDED) => return Err(UI_BOUNDS_EXCEEDED),
            Err(_) => return Err(UI_PERMISSION_DENIED),
        };
        self.last = Some(snap.clone());
        Ok(snap)
    }

    fn act_with_budget(
        &mut self,
        BridgeAction {
            kind,
            host,
            surface,
            reference,
            action,
            value,
        }: BridgeAction<'_>,
        cancel: &AtomicBool,
        deadline: Deadline,
    ) -> Result<bool, &'static str> {
        check_execution(cancel, deadline)?;
        if !valid_id(reference) {
            return Err(INVALID_ARGUMENTS);
        }
        if !self.profile.grant.actions.iter().any(|a| a == action) {
            return Err(UI_PERMISSION_DENIED);
        }
        match action {
            "click" => {
                if value.is_some() {
                    return Err(INVALID_ARGUMENTS);
                }
            }
            "set_value" => match value {
                Some("") => return Err(INVALID_ARGUMENTS),
                Some(v) if v.len() > 4096 => return Err(UI_BOUNDS_EXCEEDED),
                Some(_) => (),
                None => return Err(INVALID_ARGUMENTS),
            },
            _ => return Err(INVALID_ARGUMENTS),
        }
        self.check_binding(kind, host, surface)?;
        let snap = self.last.take().ok_or(UI_STALE)?;
        if !snap.contains_ref(reference) {
            return Err(UI_STALE);
        }
        let ks = match kind {
            UiKind::Browser => "browser",
            UiKind::Computer => "computer",
        };
        let mut fields = vec![
            ("action".to_string(), JsonValue::String(action.to_string())),
            ("kind".to_string(), JsonValue::String(ks.to_string())),
            ("host".to_string(), JsonValue::String(host.to_string())),
            (
                "surface".to_string(),
                JsonValue::String(surface.to_string()),
            ),
            (
                "revision".to_string(),
                JsonValue::Number(snap.revision().to_string()),
            ),
            ("ref".to_string(), JsonValue::String(reference.to_string())),
        ];
        if action == "set_value"
            && let Some(v) = value
        {
            fields.push(("value".to_string(), JsonValue::String(v.to_string())));
        }
        let rep = local_ui_exchange_with_timeout_limit(
            self.profile.port,
            &self.token,
            &crate::json::stringify(&JsonValue::Object(fields)),
            ExchangeBudget {
                timeout_ms: self.profile.timeout_ms,
                expires_at: self.profile.grant.expires_at,
                timeout_limit: ui_timeout_limit(self.profile.kind),
            },
            cancel,
            deadline,
        )?;
        if let Some(obj) = rep.as_object()
            && obj.len() == 2
        {
            if let (Some(JsonValue::Bool(true)), Some(JsonValue::String(code))) =
                (rep.get("acted"), rep.get("code"))
                && code == "UI_ACTED"
            {
                return Ok(true);
            }
            if let (Some(JsonValue::Bool(false)), Some(JsonValue::String(_))) =
                (rep.get("acted"), rep.get("code"))
            {
                return Err(parse_bridge_error(&rep));
            }
        }
        Err(UI_PERMISSION_DENIED)
    }
}

impl Adapter for BridgeAdapter {
    fn observe(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
    ) -> Result<Snapshot, &'static str> {
        self.observe_with_budget(kind, host, surface, &NEVER_CANCELLED, Deadline::Unlimited)
    }
    fn act(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
        reference: &str,
        action: &str,
        value: Option<&str>,
    ) -> Result<bool, &'static str> {
        self.act_with_budget(
            BridgeAction {
                kind,
                host,
                surface,
                reference,
                action,
                value,
            },
            &NEVER_CANCELLED,
            Deadline::Unlimited,
        )
    }
    fn observe_until(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
        cancel: &AtomicBool,
        deadline: Deadline,
    ) -> Result<Snapshot, &'static str> {
        self.observe_with_budget(kind, host, surface, cancel, deadline)
    }
    fn act_until(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
        reference: &str,
        action: &str,
        value: Option<&str>,
        cancel: &AtomicBool,
        deadline: Deadline,
    ) -> Result<bool, &'static str> {
        self.act_with_budget(
            BridgeAction {
                kind,
                host,
                surface,
                reference,
                action,
                value,
            },
            cancel,
            deadline,
        )
    }
}

impl UiBridgeProfile {
    pub fn attach(
        self,
        token: &str,
    ) -> Result<(UiKind, OperatorGrant, Box<dyn Adapter>), &'static str> {
        if !is_valid_token(token) {
            return Err(INVALID_ARGUMENTS);
        }
        if curr_secs()? >= self.grant.expires_at {
            return Err(UI_EXPIRED);
        }
        let kind = self.kind;
        let grant = self.grant.clone();
        let adapter = Box::new(BridgeAdapter {
            profile: self,
            token: token.to_string(),
            last: None,
        });
        Ok((kind, grant, adapter))
    }
}

#[cfg(test)]
mod computer_timeout_profile_regression {
    use super::*;

    fn profile(kind: &str, timeout: u64) -> Result<UiBridgeProfile, &'static str> {
        let input = format!(
            r#"{{"kind":"{kind}","host":"sky.owned.fixture","surface":"public.window","endpoint":"http://127.0.0.1:4318/sky-ui","timeout_ms":{timeout},"auth_env":"SKY_UI_TOKEN","grant":{{"kind":"{kind}","host":"sky.owned.fixture","surface":"public.window","destinations":["{}"],"actions":["click"],"marker":"DONE_PUBLIC","expires_at":9999999999}}}}"#,
            if kind == "computer" {
                "exe-public"
            } else {
                "http://127.0.0.1:4318/start"
            }
        );
        UiBridgeProfile::parse(&crate::json::parse(&input).unwrap())
    }

    #[test]
    fn computer_profiles_accept_only_explicit_bounded_host_budget() {
        assert!(matches!(profile("computer", 0), Err(INVALID_ARGUMENTS)));
        for timeout in [100, 10000, 10001, 30000] {
            assert!(profile("computer", timeout).is_ok());
        }
        for timeout in [99, 30001] {
            assert!(matches!(
                profile("computer", timeout),
                Err(UI_BOUNDS_EXCEEDED)
            ));
        }
    }

    #[test]
    fn browser_profiles_keep_original_ten_second_limit() {
        assert!(matches!(profile("browser", 0), Err(INVALID_ARGUMENTS)));
        for timeout in [100, 10000] {
            assert!(profile("browser", timeout).is_ok());
        }
        for timeout in [99, 10001, 30000, 30001] {
            assert!(matches!(
                profile("browser", timeout),
                Err(UI_BOUNDS_EXCEEDED)
            ));
        }
    }

    #[test]
    fn expanded_computer_budget_still_obeys_cancel_deadline_and_public_api_bound() {
        let expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 60;
        let cancelled = AtomicBool::new(true);
        let active = AtomicBool::new(false);
        let past = Deadline::At(std::time::Instant::now());
        assert!(matches!(
            local_ui_exchange_with_timeout_limit(
                4318,
                "PUBLIC_TOKEN_123456",
                "{}",
                ExchangeBudget {
                    timeout_ms: 30000,
                    expires_at: expiry,
                    timeout_limit: ui_timeout_limit(UiKind::Computer)
                },
                &cancelled,
                Deadline::Unlimited
            ),
            Err("CANCELLED")
        ));
        assert!(matches!(
            local_ui_exchange_with_timeout_limit(
                4318,
                "PUBLIC_TOKEN_123456",
                "{}",
                ExchangeBudget {
                    timeout_ms: 30000,
                    expires_at: expiry,
                    timeout_limit: ui_timeout_limit(UiKind::Computer)
                },
                &active,
                past
            ),
            Err("BUDGET_EXHAUSTED")
        ));
        assert!(matches!(
            local_ui_exchange_until(
                4318,
                "PUBLIC_TOKEN_123456",
                "{}",
                30000,
                expiry,
                &active,
                past
            ),
            Err(INVALID_ARGUMENTS)
        ));
        assert!(matches!(
            local_ui_exchange_with_timeout_limit(
                4318,
                "PUBLIC_TOKEN_123456",
                "{}",
                ExchangeBudget {
                    timeout_ms: 30001,
                    expires_at: expiry,
                    timeout_limit: ui_timeout_limit(UiKind::Computer)
                },
                &active,
                past
            ),
            Err(INVALID_ARGUMENTS)
        ));
    }
}
