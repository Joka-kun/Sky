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
const QUEUE: &str = "telemetry-queue.lock";
const LAST: &str = "telemetry-delivery.json";
const COOLDOWN: u64 = 65;
const GRACE: Duration = Duration::from_millis(1500);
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

fn delay(state: Option<&Value>, secret: &str, at: u64) -> Duration {
    let remaining = state
        .filter(|s| util::get_str(s, "period") == Some(ticket(secret, "delivery").as_str()))
        .and_then(|s| s.get("time")?.as_u64())
        .and_then(|stamp| at.checked_sub(stamp))
        // Receipts have second precision. Allow for the fractional second.
        .map_or(0, |age| (COOLDOWN + 1).saturating_sub(age));
    GRACE.max(Duration::from_secs(remaining))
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

// A concurrently started child can briefly inherit an open descriptor.
// Closing our copy alone need not release the OS lock until the child execs.
struct Lease(File);

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn lease(base: &Path, name: &str) -> Option<Lease> {
    let path = base.join(name);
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
    Some(Lease(file))
}

pub(super) fn queue_name(secret: &str) -> String {
    format!("telemetry-queue-{}.lock", ticket(secret, "queue"))
}

fn queue_lease(base: &Path, secret: &str) -> Option<Lease> {
    let name = queue_name(secret);
    // Previous installations only have a fixed queue. Never fall back
    // because of contention on an existing queue.
    if base.join(&name).try_exists().ok()? {
        lease(base, &name)
    } else {
        lease(base, QUEUE)
    }
}

pub(crate) fn schedule(base: &Path, run: &Path, eligibility: Option<&str>) {
    let Some(tag) = eligibility else {
        return;
    };
    let (Some(secret), Some(id)) = (key(base), run.file_name().and_then(|v| v.to_str())) else {
        return;
    };
    if ticket(&secret, id) != tag {
        return;
    }
    // A queued helper will enumerate this already committed run. Probe
    // without waiting, then drop the probe before starting a child. The
    // child takes the actual lease, resolving concurrent launches.
    if queue_lease(base, &secret).is_none() {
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
    // A forged --base cannot select a destination, activate an unowned tree,
    // or direct this helper to execute a binary from that tree.
    let installed = install::installed_executable(base)
        .ok()?
        .canonicalize()
        .ok()?;
    if std::env::current_exe().ok()?.canonicalize().ok()? != installed {
        return None;
    }
    flush(base, &secret, queue_lease(base, &secret)?, transmit)
}

fn flush(
    base: &Path,
    secret: &str,
    queue: Lease,
    mut upload: impl FnMut(&Path, &str, &net::Url, &[u8], Duration) -> Option<Outcome>,
) -> Option<()> {
    let mut retry = false;
    deliver(base, secret, queue, |base, key, url, body, budget| {
        let outcome = upload(base, key, url, body, budget)?;
        retry = outcome == Outcome::Transient;
        Some(outcome)
    })?;
    if retry {
        // A newer completion may already own the retry. Never start a loop.
        deliver(base, secret, queue_lease(base, secret)?, upload)?;
    }
    Some(())
}

fn ready(base: &Path, secret: &str, queue: Lease) -> Option<Lease> {
    // At most one child can wait behind a request already in flight.
    // The previous sender also needs time to enumerate the run directory.
    let deadline = Instant::now() + Duration::from_secs(COOLDOWN) + BUDGET;
    let sender = loop {
        if let Some(file) = lease(base, LOCK) {
            break file;
        }
        if Instant::now() >= deadline || key(base).as_deref() != Some(secret) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let due = Instant::now() + delay(last(base).as_ref(), secret, now());
    loop {
        if key(base).as_deref() != Some(secret) {
            return None;
        }
        let left = due.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_secs(1)));
    }
    // Completions before this point are in the next snapshot. Release the
    // queue BEFORE reading it so later completions can schedule a successor.
    drop(queue);
    Some(sender)
}

fn deliver(
    base: &Path,
    expected: &str,
    queue: Lease,
    upload: impl FnOnce(&Path, &str, &net::Url, &[u8], Duration) -> Option<Outcome>,
) -> Option<()> {
    let secret = key(base).filter(|key| key == expected)?;
    let _sender = ready(base, &secret, queue)?;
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
    let outcome = upload(base, &secret, &url, body.as_bytes(), BUDGET)?;
    mark(
        base,
        &secret,
        time,
        if outcome == Outcome::Sent {
            "sent"
        } else {
            "unavailable"
        },
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Sent,
    Transient,
    Rejected,
}

fn response(status: u16) -> Outcome {
    match status {
        204 => Outcome::Sent,
        408 | 429 | 500..=599 => Outcome::Transient,
        _ => Outcome::Rejected,
    }
}

fn transmit(
    base: &Path,
    secret: &str,
    url: &net::Url,
    body: &[u8],
    budget: Duration,
) -> Option<Outcome> {
    let deadline = Instant::now() + budget;
    if key(base).as_deref() != Some(secret) {
        return None;
    }
    let Ok(transport) = net::connect_for_request(url, deadline) else {
        return Some(Outcome::Transient);
    };
    // A user could have disabled the sender while DNS / TLS was pending.
    if key(base).as_deref() != Some(secret) {
        return None;
    }
    let headers = [
        ("Authorization".into(), format!("SkyInstall {secret}")),
        ("Content-Type".into(), "application/json".into()),
    ];
    Some(
        net::exchange_connected(transport, "PUT", url, &headers, body, deadline, 1024)
            .map_or(Outcome::Transient, |reply| response(reply.status)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queued_upload_includes_the_last_completion_without_another_worker() {
        // CI opts out globally. Isolate synthetic consent in just this test,
        // with no mutation of the environment shared by other test threads.
        if super::super::suppressed() {
            let name = "queued_upload_includes_the_last_completion_without_another_worker";
            let child = Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(format!("telemetry::send::tests::{name}"))
                .env_remove("DO_NOT_TRACK")
                .env_remove("SKY_TELEMETRY")
                .output()
                .unwrap();
            assert!(child.status.success(), "{child:?}");
            assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
            return;
        }
        let tmp = util::TempDir::new().unwrap();
        let base = tmp.path();
        util::write_new(&base.join(LOCK), b"", 0o600).unwrap();
        super::super::store(base, true).unwrap();
        let secret = key(base).unwrap();
        let complete = |n: u32| {
            let id = format!("run-{n:032x}");
            let path = base.join("runs").join(&id);
            std::fs::create_dir_all(&path).unwrap();
            let proof = ticket(&secret, &id);
            let stamp = now() * 1000;
            std::fs::write(
                path.join("events.jsonl"),
                format!(
                    "{{\"event\":\"run_start\",\"ts_ms\":{stamp},\"usage_ticket\":\"{proof}\"}}\n"
                ),
            )
            .unwrap();
            let result = util::obj(vec![
                ("run_id", util::s(id)),
                ("status", util::s("DONE")),
                ("ok", Value::Bool(true)),
                ("version", util::s(crate::VERSION)),
            ]);
            std::fs::write(path.join("RESULT.json"), json::stringify(&result)).unwrap();
        };
        complete(1);
        // Enter the last seconds of a real cooldown. No test URL or request.
        mark(base, &secret, now() - COOLDOWN + 2, "sent").unwrap();
        let queue = queue_lease(base, &secret).unwrap();
        std::thread::scope(|scope| {
            let next = scope.spawn(|| {
                deliver(base, &secret, queue, |_, _, _, payload, _| {
                    let body = std::str::from_utf8(payload).unwrap();
                    assert!(!body.contains("usage_ticket") && !body.contains(&secret));
                    let report = json::parse_control(body).unwrap();
                    let rows = report.get("buckets").unwrap().as_array().unwrap();
                    let done = rows
                        .iter()
                        .map(|r| r.get("done").unwrap().as_u64().unwrap())
                        .sum::<u64>();
                    assert_eq!(done, 2);
                    assert!(queue_lease(base, &secret).is_some());
                    Some(Outcome::Sent)
                })
            });
            let limit = Instant::now() + BUDGET;
            while lease(base, LOCK).is_some() {
                assert!(Instant::now() < limit && !next.is_finished());
                std::thread::sleep(Duration::from_millis(10));
            }
            complete(2);
            assert!(queue_lease(base, &secret).is_none());
            assert_eq!(next.join().unwrap(), Some(()));
        });
        assert_eq!(
            util::get_str(&status(base).unwrap(), "status"),
            Some("sent")
        );
    }

    #[test]
    fn cooldown_defers_the_final_snapshot_only_for_the_same_period() {
        let receipt = util::obj(vec![
            ("period", util::s(ticket("first", "delivery"))),
            ("time", util::n(100)),
        ]);
        assert_eq!(delay(None, "first", 101), GRACE);
        assert_eq!(delay(Some(&receipt), "first", 99), GRACE);
        assert_eq!(delay(Some(&receipt), "second", 101), GRACE);
        assert_eq!(
            delay(Some(&receipt), "first", 105),
            Duration::from_secs(COOLDOWN - 4)
        );
        assert_eq!(delay(Some(&receipt), "first", 100 + COOLDOWN), GRACE);
        assert_eq!(delay(Some(&receipt), "first", u64::MAX), GRACE);
    }

    #[test]
    fn retry_only_transient_responses() {
        assert_eq!(response(204), Outcome::Sent);
        for code in [408, 429, 500, 503, 504] {
            assert_eq!(response(code), Outcome::Transient);
        }
        for code in [200, 307, 400, 401, 403, 409, 413, 422] {
            assert_eq!(response(code), Outcome::Rejected);
        }
    }

    #[test]
    fn one_waiter_can_queue_behind_an_in_flight_snapshot() {
        let tmp = util::TempDir::new().unwrap();
        let base = tmp.path();
        for file in [QUEUE, LOCK] {
            util::write_new(&base.join(file), b"", 0o600).unwrap();
        }
        let queue = lease(base, QUEUE).unwrap();
        let sender = lease(base, LOCK).unwrap();
        assert!(lease(base, QUEUE).is_none());
        drop(queue);
        let _next = lease(base, QUEUE).unwrap();
        assert!(lease(base, QUEUE).is_none());
        assert!(lease(base, LOCK).is_none());
        drop(sender);
        assert!(lease(base, LOCK).is_some());
    }

    #[test]
    fn reactivation_does_not_wait_for_a_retired_queue() {
        let tmp = util::TempDir::new().unwrap();
        let base = tmp.path();
        super::super::store(base, true).unwrap();
        let secret = super::super::stored_key(base).unwrap();
        let old = queue_lease(base, &secret).unwrap();
        assert!(queue_lease(base, &secret).is_none());
        super::super::store(base, false).unwrap();
        super::super::store(base, true).unwrap();
        let new = super::super::stored_key(base).unwrap();
        assert_ne!(queue_name(&secret), queue_name(&new));
        assert!(!queue_name(&new).contains(&new));
        let active = queue_lease(base, &new).unwrap();
        drop(old);
        assert!(queue_lease(base, &new).is_none());
        drop(active);
        assert!(queue_lease(base, &new).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn unrelated_descriptor_copy_does_not_extend_sender_lease() {
        let tmp = util::TempDir::new().unwrap();
        let base = tmp.path();
        util::write_new(&base.join(LOCK), b"", 0o600).unwrap();
        let sender = lease(base, LOCK).unwrap();
        // A fork before exec can keep a duplicate open briefly.
        let inherited = sender.0.try_clone().unwrap();
        assert!(lease(base, LOCK).is_none());
        drop(sender);
        let next = lease(base, LOCK).expect("the owner released its lease");
        drop(inherited);
        assert!(lease(base, LOCK).is_none());
        drop(next);
        assert!(lease(base, LOCK).is_some());
    }

    #[test]
    fn exclusive_sender_releases_on_drop_and_rejects_missing_lock() {
        let tmp = util::TempDir::new().unwrap();
        let base = tmp.path();
        assert!(lease(base, LOCK).is_none());
        util::write_new(&base.join(LOCK), b"", 0o600).unwrap();
        let lock = lease(base, LOCK).unwrap();
        assert!(lease(base, LOCK).is_none());
        drop(lock);
        assert!(lease(base, LOCK).is_some());
    }
}
