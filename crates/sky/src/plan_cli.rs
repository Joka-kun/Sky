// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::io::Write;
use std::path::Path;

use crate::json::{self, JsonValue};
use crate::model_plan;
use crate::native_fs::{FileSnapshot, Root};
use crate::sealed;

const PLAN_FILE_LIMIT: usize = 16384;
const OPERATOR_FILE_LIMIT: usize = 262144;
const MAX_STDOUT_BYTES: usize = 16384;

const ERROR_JSON: &[u8] = b"{\"ok\":false,\"code\":\"INVALID_PLAN\"}\n";

fn emit_error() -> i32 {
    let _ = std::io::stdout().write_all(ERROR_JSON);
    let _ = std::io::stdout().flush();
    2
}

fn contains_unicode_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control())
}

/// Checks if raw path is an ordinary absolute path without repeated slashes,
/// trailing slashes (unless root "/"), or literal dot / dotdot components.
fn validate_raw_path_components(raw: &str) -> bool {
    if !raw.starts_with('/') {
        return false;
    }
    if raw == "/" {
        return true;
    }
    if raw.ends_with('/') {
        return false;
    }
    for seg in raw[1..].split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
    }
    true
}

/// Validates file leaf for plan/operator: ordinary non-empty leaf not starting with dot.
fn validate_file_leaf(leaf: &str) -> bool {
    !leaf.is_empty() && !leaf.starts_with('.') && !leaf.contains('/')
}

fn split_path_ancestor_and_leaf(raw: &str) -> Option<(&str, &str)> {
    if !raw.starts_with('/') || raw == "/" {
        return None;
    }
    let last_slash = raw.rfind('/')?;
    let (ancestor, leaf) = if last_slash == 0 {
        ("/", &raw[1..])
    } else {
        (&raw[..last_slash], &raw[last_slash + 1..])
    };
    Some((ancestor, leaf))
}

fn validate_snapshot_mode(snapshot: &FileSnapshot) -> bool {
    (snapshot.mode & 0o7022) == 0
}

pub fn run(args: &[String]) -> i32 {
    // Before allocation, path construction or traversal bounds check:
    // args count <= 8, each <= 4096 bytes, total <= 24576 bytes, no NUL
    if args.is_empty() || args.len() > 8 {
        return emit_error();
    }
    let mut total_bytes: usize = 0;
    for arg in args {
        let b = arg.len();
        if b > 4096 {
            return emit_error();
        }
        total_bytes += b;
        if total_bytes > 24576 {
            return emit_error();
        }
        if arg.contains('\0') {
            return emit_error();
        }
    }

    if args[0] != "plan" {
        return emit_error();
    }
    if args.len() < 2 || args[1] != "validate" {
        return emit_error();
    }

    let mut plan_val: Option<&str> = None;
    let mut project_val: Option<&str> = None;
    let mut operator_val: Option<&str> = None;

    let mut i = 2;
    while i < args.len() {
        let arg = args[i].as_str();
        let (flag_name, flag_value) = if let Some(stripped) = arg.strip_prefix("--") {
            if let Some(eq_idx) = stripped.find('=') {
                let name = &stripped[..eq_idx];
                let val = &stripped[eq_idx + 1..];
                (name, Some(val))
            } else {
                (stripped, None)
            }
        } else {
            return emit_error();
        };

        let val_str = match flag_value {
            Some(v) => v,
            None => {
                i += 1;
                if i >= args.len() {
                    return emit_error();
                }
                args[i].as_str()
            }
        };

        if val_str.is_empty() {
            return emit_error();
        }

        match flag_name {
            "plan" => {
                if plan_val.is_some() {
                    return emit_error();
                }
                plan_val = Some(val_str);
            }
            "project" => {
                if project_val.is_some() {
                    return emit_error();
                }
                project_val = Some(val_str);
            }
            "operator" => {
                if operator_val.is_some() {
                    return emit_error();
                }
                operator_val = Some(val_str);
            }
            _ => return emit_error(),
        }
        i += 1;
    }

    let plan_raw = match plan_val {
        Some(v) => v,
        None => return emit_error(),
    };
    let project_raw = match project_val {
        Some(v) => v,
        None => return emit_error(),
    };
    let operator_raw = match operator_val {
        Some(v) => v,
        None => return emit_error(),
    };

    // Public Unicode grammar: reject every Unicode scalar classified as a control character
    if contains_unicode_control(plan_raw)
        || contains_unicode_control(project_raw)
        || contains_unicode_control(operator_raw)
    {
        return emit_error();
    }

    // Path grammar validation
    if !validate_raw_path_components(plan_raw)
        || !validate_raw_path_components(project_raw)
        || !validate_raw_path_components(operator_raw)
    {
        return emit_error();
    }

    let (plan_dir_raw, plan_leaf) = match split_path_ancestor_and_leaf(plan_raw) {
        Some(pair) => pair,
        None => return emit_error(),
    };
    if !validate_file_leaf(plan_leaf) {
        return emit_error();
    }

    let (op_dir_raw, op_leaf) = match split_path_ancestor_and_leaf(operator_raw) {
        Some(pair) => pair,
        None => return emit_error(),
    };
    if !validate_file_leaf(op_leaf) {
        return emit_error();
    }

    // Filesystem checks and admissions
    let plan_root = match Root::open(Path::new(plan_dir_raw)) {
        Ok(r) => r,
        Err(_) => return emit_error(),
    };
    let snap_plan_1 = match plan_root.read(plan_leaf, PLAN_FILE_LIMIT) {
        Ok(Some(s)) => s,
        _ => return emit_error(),
    };
    if !validate_snapshot_mode(&snap_plan_1) {
        return emit_error();
    }

    let op_root = match Root::open(Path::new(op_dir_raw)) {
        Ok(r) => r,
        Err(_) => return emit_error(),
    };
    let snap_op_1 = match op_root.read(op_leaf, OPERATOR_FILE_LIMIT) {
        Ok(Some(s)) => s,
        _ => return emit_error(),
    };
    if !validate_snapshot_mode(&snap_op_1) {
        return emit_error();
    }

    let project_root = match Root::open(Path::new(project_raw)) {
        Ok(r) => r,
        Err(_) => return emit_error(),
    };

    let plan_text = match std::str::from_utf8(&snap_plan_1.bytes) {
        Ok(t) => t,
        Err(_) => return emit_error(),
    };
    let op_text = match std::str::from_utf8(&snap_op_1.bytes) {
        Ok(t) => t,
        Err(_) => return emit_error(),
    };

    let policy = match sealed::parse_policy(op_text) {
        Ok(p) => p,
        Err(_) => return emit_error(),
    };

    let advisory_val = match model_plan::validate(plan_text, &policy) {
        Ok(v) => v,
        Err(_) => return emit_error(),
    };

    let status_str = match advisory_val.get("status").and_then(|s| s.as_str()) {
        Some(s) => s,
        None => return emit_error(),
    };

    match status_str {
        "ready" => {
            let envelope_json = match json::parse(plan_text) {
                Ok(j) => j,
                Err(_) => return emit_error(),
            };
            let draft_val = match envelope_json.get("draft") {
                Some(d) => d,
                None => return emit_error(),
            };
            let draft_str = json::stringify(draft_val);
            let draft = match sealed::parse_draft(&draft_str) {
                Ok(d) => d,
                Err(_) => return emit_error(),
            };

            if project_root.verify_visible_root().is_err() {
                return emit_error();
            }
            if sealed::validate_draft_filesystem(Path::new(project_raw), &draft).is_err() {
                return emit_error();
            }
            if project_root.verify_visible_root().is_err() {
                return emit_error();
            }
        }
        "needs_context" => {
            // Preserve advisory without fabricating context or draft validation
        }
        _ => return emit_error(),
    }

    // Re-read using the same held roots and compare complete snapshots immediately before output.
    let snap_plan_2 = match plan_root.read(plan_leaf, PLAN_FILE_LIMIT) {
        Ok(Some(s)) => s,
        _ => return emit_error(),
    };
    if snap_plan_1 != snap_plan_2 {
        return emit_error();
    }

    let snap_op_2 = match op_root.read(op_leaf, OPERATOR_FILE_LIMIT) {
        Ok(Some(s)) => s,
        _ => return emit_error(),
    };
    if snap_op_1 != snap_op_2 {
        return emit_error();
    }

    // Keep project Root alive and verify_visible_root before output
    if project_root.verify_visible_root().is_err() {
        return emit_error();
    }

    let response_val = JsonValue::Object(vec![
        ("ok".to_string(), JsonValue::Bool(true)),
        ("plan".to_string(), advisory_val),
    ]);
    let mut out_str = json::stringify(&response_val);
    out_str.push('\n');

    if out_str.len() > MAX_STDOUT_BYTES {
        return emit_error();
    }

    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    if handle.write_all(out_str.as_bytes()).is_err() || handle.flush().is_err() {
        return 1;
    }

    0
}
