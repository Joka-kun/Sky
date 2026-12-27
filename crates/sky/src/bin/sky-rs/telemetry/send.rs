// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! A short-lived child batches recent completions. No networking, reports,
//! waits, or retries on the path returning a worker result to the client.
use super::{ENDPOINT, MAX, key, ticket};
use crate::{install, net, telemetry_report, util};
use sky::json::{self, JsonValue as Value};
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(super) const LOCK: &str = "telemetry.lock";
const LAST: &str = "telemetry-delivery.json";
const COOLDOWN: u64 = 65;
const BUDGET: Duration = Duration::from_secs(5);

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn last(base: &Path) -> Option<Value> {
    let (b, _) = util::read_operator_file(&base.join(LAST), MAX).ok()??;
    json::parse_control(std::str::from_utf8(&b).ok()?).ok()
}

fn recent(base: &Path, secret: &str) -> bool {
    let Some(state) = last(base) else {
        return false;
    };
    let Some(stamp) = state.get("time").and_then(Value::as_u64) else {
        return false;
    };
    let age = now().checked_sub(stamp);
    age.is_some_and(|s| s < COOLDOWN)
        && util::get_str(&state, "period") == Some(ticket(secret, "delivery").as_str())
}

fn mark(base: &Path, secret: &str, time: u64, outcome: &str) -> Option<()> {
    if key(base).as_deref() != Some(secret) {
        return None;
    }
    let path = base.join(LAST);
    let digest = util::read_operator_file(&path, MAX)
        .ok()?
        .map(|(b, _)| sky::sha256::hex(&b));
    let state = util::obj(vec![
        ("period", util::s(ticket(secret, "delivery"))),
        ("time", util::n(time)),
        ("status", util::s(outcome)),
    ]);
    util::write_operator_file(
        &path,
        json::stringify(&state).as_bytes(),
        digest.as_deref(),
        MAX,
        0o600,
    )
    .ok()
}

pub(super) fn status(base: &Path) -> Option<Value> {
    let secret = key(base)?;
    let v = last(base)?;
    if util::get_str(&v, "period")? != ticket(&secret, "delivery") {
        return None;
    }
    let value = util::get_str(&v, "status")?;
    if !matches!(value, "attempted" | "sent" | "unavailable") {
        return None;
    }
    Some(util::obj(vec![
        ("time", util::n(v.get("time")?.as_u64()?)),
        ("status", util::s(value)),
    ]))
}

fn lease(base: &Path) -> Option<File> {
    let path = base.join(LOCK);
    util::reject_symlink_components(&path).ok()?;
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let file = options.read(true).write(true).open(path).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

pub(crate) fn schedule(base: &Path, run: &Path, eligibility: Option<&str>) {
    let Some(tag) = eligibility else {
        return;
    };
    if super::start(base, run).as_deref() != Some(tag) {
        return;
    }
    let Some(secret) = key(base) else {
        return;
    };
    if recent(base, &secret) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = Command::new(exe);
    cmd.arg("__usage-upload")
        .arg("--base")
        .arg(base)
        .current_dir(base)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // The report process never needs provider credentials, user configuration,
    // a task path, an inherited pipe, or model / shell environment variables.
    for name in ["SystemRoot", "WINDIR", "DO_NOT_TRACK", "SKY_TELEMETRY"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    if let Ok(mut child) = cmd.spawn() {
        let _ = std::thread::Builder::new()
            .name("sky-usage-reap".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

pub(crate) fn background(base: &Path) -> Option<()> {
    let secret = key(base)?;
    let _lease = lease(base)?;
    if recent(base, &secret) {
        return None;
    }
    // A forged --base cannot select a destination, activate an unowned tree,
    // or direct this helper to execute a binary from that tree.
    let installed = install::installed_executable(base)
        .ok()?
        .canonicalize()
        .ok()?;
    if std::env::current_exe().ok()?.canonicalize().ok()? != installed {
        return None;
    }
    std::thread::sleep(Duration::from_millis(1500));
    if key(base).as_deref() != Some(&secret) {
        return None;
    }
    let Ok(summary) = telemetry_report::automatic(base, Some(&secret)) else {
        return mark(base, &secret, now(), "unavailable");
    };
    if summary.get("buckets")?.as_array()?.is_empty() {
        return None;
    }
    let body = json::stringify(&summary);
    if body.len() > telemetry_report::MAX_UPLOAD_BYTES {
        return mark(base, &secret, now(), "unavailable");
    }
    let url = net::parse_url(ENDPOINT).ok()?;
    let time = now();
    mark(base, &secret, time, "attempted")?;
    let sent = transmit(base, &secret, &url, body.as_bytes(), BUDGET);
    mark(
        base,
        &secret,
        time,
        if sent { "sent" } else { "unavailable" },
    )
}

fn transmit(base: &Path, secret: &str, url: &net::Url, body: &[u8], budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    if key(base).as_deref() != Some(secret) {
        return false;
    }
    let Ok(transport) = net::connect_for_request(url, deadline) else {
        return false;
    };
    // A user could have disabled the sender while DNS / TLS was pending.
    if key(base).as_deref() != Some(secret) {
        return false;
    }
    let headers = [
        ("Authorization".into(), format!("SkyInstall {secret}")),
        ("Content-Type".into(), "application/json".into()),
    ];
    net::exchange_connected(transport, "PUT", url, &headers, body, deadline, 1024)
        .is_ok_and(|reply| reply.status == 204)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exclusive_sender_releases_on_drop_and_rejects_missing_lock() {
        let tmp = util::TempDir::new().unwrap();
        let base = tmp.path();
        assert!(lease(base).is_none());
        util::write_new(&base.join(LOCK), b"", 0o600).unwrap();
        let lock = lease(base).unwrap();
        assert!(lease(base).is_none());
        drop(lock);
        assert!(lease(base).is_some());
    }
}
