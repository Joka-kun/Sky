// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Structured live event stream, atomic status snapshot, and native `sky watch` viewer.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::json::{JsonValue, parse as parse_json, stringify};

static STATUS_LOCK: Mutex<()> = Mutex::new(());

/// Writes one diagnostic line to stderr, ignoring write errors.
///
/// A detached worker outliving its MCP server has no reader on the other end
/// of the stderr pipe; `eprintln!` would panic on the write failure and kill
/// the run, so every worker-path diagnostic goes through here instead.
pub fn eprint_line(line: &str) {
    let _ = writeln!(std::io::stderr().lock(), "{line}");
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Emit a structured JSONL event to stderr and (if configured) to SKY_EVENT_LOG.
pub fn emit(mut fields: Vec<(String, JsonValue)>) {
    fields.insert(0, ("ts_ms".into(), JsonValue::Number(now_ms().to_string())));
    let line = stringify(&JsonValue::Object(fields));
    eprint_line(&line);
    if let Ok(path) = std::env::var("SKY_EVENT_LOG")
        && !path.is_empty()
        && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path)
    {
        let _ = writeln!(f, "{line}");
        let _ = f.flush();
    }
}

/// Atomically write live status JSON to SKY_STATUS_FILE (if configured) for `sky_status` / `sky watch`.
pub fn update_status(fields: Vec<(String, JsonValue)>) {
    let Ok(path_str) = std::env::var("SKY_STATUS_FILE") else {
        return;
    };
    if path_str.is_empty() {
        return;
    }
    let _guard = STATUS_LOCK.lock().ok();
    let path = PathBuf::from(&path_str);
    let mut all = fields;
    all.push((
        "updated_at_ms".into(),
        JsonValue::Number(now_ms().to_string()),
    ));
    let payload = stringify(&JsonValue::Object(all)) + "\n";
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if fs::write(&tmp, payload.as_bytes()).is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}

fn format_clock(ts_ms: Option<u64>) -> String {
    let secs = ts_ms.unwrap_or_else(now_ms) / 1000;
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// Format one JSONL event line into a concise human-readable line.
pub fn format_event_line(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(val) = parse_json(trimmed) else {
        return Some(format!("  {trimmed}"));
    };
    let event = val.get("event").and_then(JsonValue::as_str)?;
    let ts_ms = val.get("ts_ms").and_then(JsonValue::as_u64).or_else(|| {
        val.get("ts")
            .and_then(JsonValue::as_f64)
            .map(|s| (s * 1000.0) as u64)
    });
    let clock = format_clock(ts_ms);

    let msg = match event {
        "turn_start" => {
            let turn = val.get("turn").and_then(JsonValue::as_u64).unwrap_or(0);
            let msgs = val.get("messages").and_then(JsonValue::as_u64).unwrap_or(0);
            format!("[{clock}] ▶ turn {turn} ({msgs} msgs)")
        }
        "reasoning_route" => {
            let model = val.get("model").and_then(JsonValue::as_str).unwrap_or("?");
            let effort = val
                .get("effective_effort")
                .and_then(JsonValue::as_str)
                .unwrap_or("default");
            format!("[{clock}]   model {model} (effort={effort})")
        }
        "provider_request" => {
            let turn = val.get("turn").and_then(JsonValue::as_u64).unwrap_or(0);
            let bytes = val
                .get("payload_bytes")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            format!(
                "[{clock}]   → provider turn {turn} ({:.1} KB)",
                bytes as f64 / 1024.0
            )
        }
        "provider_response" => {
            let ms = val
                .get("elapsed_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let inp = val
                .get("input_tokens")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let out = val
                .get("output_tokens")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            format!(
                "[{clock}]   ← provider {:.2}s ({inp} in / {out} out)",
                ms as f64 / 1000.0
            )
        }
        "provider_http_error"
        | "provider_timeout"
        | "provider_conn_error"
        | "provider_error"
        | "provider_exception" => {
            let err = val
                .get("error")
                .or_else(|| val.get("body"))
                .and_then(JsonValue::as_str)
                .unwrap_or(event);
            format!("[{clock}]   ✗ {event}: {err}")
        }
        "check_start" => {
            let id = val.get("id").and_then(JsonValue::as_str).unwrap_or("?");
            let backend = val
                .get("backend")
                .and_then(JsonValue::as_str)
                .unwrap_or("?");
            format!("[{clock}]   ⚙ check {id} [{backend}]")
        }
        "check_done" => {
            let id = val.get("id").and_then(JsonValue::as_str).unwrap_or("?");
            let ms = val.get("wall_ms").and_then(JsonValue::as_u64).unwrap_or(0);
            let timed_out = val
                .get("timed_out")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let exit_code = val.get("exit_code").and_then(JsonValue::as_i64);
            if exit_code == Some(0) && !timed_out {
                format!("[{clock}]   ✓ check {id} PASS ({ms} ms)")
            } else if timed_out {
                format!("[{clock}]   ✗ check {id} TIMEOUT ({ms} ms)")
            } else {
                format!("[{clock}]   ✗ check {id} FAIL (exit={exit_code:?}, {ms} ms)")
            }
        }
        "check_error" => {
            let id = val.get("id").and_then(JsonValue::as_str).unwrap_or("?");
            let err = val.get("error").and_then(JsonValue::as_str).unwrap_or("?");
            format!("[{clock}]   ✗ check {id} ERROR: {err}")
        }
        "turn_done" => {
            let turn = val.get("turn").and_then(JsonValue::as_u64).unwrap_or(0);
            let ms = val
                .get("elapsed_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let tools: Vec<&str> = val
                .get("tool_calls")
                .and_then(JsonValue::as_array)
                .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect())
                .unwrap_or_default();
            let err = val.get("error").and_then(JsonValue::as_str);
            if let Some(e) = err {
                format!(
                    "[{clock}] ✗ turn {turn} failed in {:.2}s: {e}",
                    ms as f64 / 1000.0
                )
            } else {
                format!(
                    "[{clock}] ◀ turn {turn} done in {:.2}s [{}]",
                    ms as f64 / 1000.0,
                    tools.join(", ")
                )
            }
        }
        "run_done" => {
            let ok = val.get("ok").and_then(JsonValue::as_bool).unwrap_or(false);
            let ms = val
                .get("elapsed_ms")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            if ok {
                format!("[{clock}] ★ DONE in {:.2}s", ms as f64 / 1000.0)
            } else {
                let err = val
                    .get("error")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("FAILED");
                format!("[{clock}] ✗ FAILED in {:.2}s: {err}", ms as f64 / 1000.0)
            }
        }
        _ => format!("[{clock}]   {event}: {trimmed}"),
    };
    Some(msg)
}

fn resolve_log_target(target: &Path) -> Option<PathBuf> {
    if target.is_file() {
        return Some(target.to_path_buf());
    }
    if target.is_dir() {
        let direct_events = target.join("state/events.jsonl");
        if direct_events.is_file() {
            return Some(direct_events);
        }
        let direct_stderr = target.join("stderr.log");
        if direct_stderr.is_file() {
            return Some(direct_stderr);
        }
        let latest = target.join("latest.log");
        if latest.exists() {
            return Some(latest);
        }
        let runs_latest = target.join("runs/latest.log");
        if runs_latest.exists() {
            return Some(runs_latest);
        }
    }
    None
}

// Only commit complete live lines. A new reader will retry the same byte range
// after the writer appends the remaining bytes of a split JSON event.
fn consume_watch_line(line: &str, bytes: usize, final_read: bool, offset: &mut u64) -> bool {
    if !final_read && !line.ends_with('\n') {
        return false;
    }
    *offset += bytes as u64;
    true
}

/// Native `sky watch <path> [--once]` command.
pub fn run_watch(target: &Path, once: bool) -> i32 {
    let mut active_path: Option<PathBuf> = None;
    let mut offset: u64 = 0;

    loop {
        // Capture completion before reading so a result written during this
        // pass triggers one more read, including a final line without a newline.
        let final_read = once || target.join("RESULT.json").is_file();
        if let Some(resolved) = resolve_log_target(target) {
            let canon = fs::canonicalize(&resolved).unwrap_or(resolved);
            if active_path.as_ref() != Some(&canon) {
                active_path = Some(canon.clone());
                offset = 0;
                println!("--- watching {} ---", canon.display());
            }
            if let Ok(mut file) = fs::File::open(&canon) {
                if let Ok(meta) = file.metadata()
                    && meta.len() < offset
                {
                    offset = 0;
                }
                if file.seek(SeekFrom::Start(offset)).is_ok() {
                    let mut reader = BufReader::new(file);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(n) => {
                                if !consume_watch_line(&line, n, final_read, &mut offset) {
                                    break;
                                }
                                if let Some(formatted) = format_event_line(&line) {
                                    println!("{formatted}");
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        } else if once {
            eprintln!("No Sky log found at {}", target.display());
            return 1;
        }
        if final_read {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_core_events_cleanly() {
        let s = format_event_line(
            r#"{"ts_ms":1700000000000,"event":"turn_start","turn":1,"messages":3}"#,
        )
        .unwrap();
        assert!(s.contains("▶ turn 1 (3 msgs)"), "got: {s}");
        let c = format_event_line(r#"{"ts_ms":1700000000000,"event":"check_done","id":"acceptance","exit_code":0,"timed_out":false,"wall_ms":42}"#).unwrap();
        assert!(c.contains("✓ check acceptance PASS (42 ms)"), "got: {c}");
        let d = format_event_line(r#"{"ts_ms":1700000000000,"event":"turn_done","turn":2,"elapsed_ms":3100,"tool_calls":["code_change","code_verify"],"error":null}"#).unwrap();
        assert!(
            d.contains("◀ turn 2 done in 3.10s [code_change, code_verify]"),
            "got: {d}"
        );
    }
}

#[cfg(test)]
mod watch_offset_tests {
    use super::*;

    #[test]
    fn live_reader_retries_a_partial_event_until_complete() {
        let partial = r#"{"event":"turn_start","turn":1}"#;
        let mut offset = 10;
        assert!(!consume_watch_line(
            partial,
            partial.len(),
            false,
            &mut offset
        ));
        assert_eq!(offset, 10);
        assert!(consume_watch_line(
            partial,
            partial.len(),
            true,
            &mut offset
        ));
        assert_eq!(offset, 10 + partial.len() as u64);
        let full = "готово\n";
        assert!(consume_watch_line(full, full.len(), false, &mut offset));
        assert_eq!(offset, (10 + partial.len() + full.len()) as u64);
    }
}
