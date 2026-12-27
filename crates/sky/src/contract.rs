// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::collections::HashSet;
#[cfg(any(test, not(windows)))]
use std::fs;
#[cfg(target_os = "macos")]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::Read;
use std::path::Path;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::os::unix::fs::MetadataExt;
#[cfg(target_os = "macos")]
use std::os::unix::fs::OpenOptionsExt;

use crate::json::parse_control as parse;

pub const MAX_CONTROL_FILE_BYTES: u64 = 1_048_576;
pub const MAX_PATH_LEN: usize = 240;

#[derive(Debug, Clone)]
pub struct Contract {
    pub schema_version: i64,
    pub task_id: String,
    pub goal: String,
    pub inputs: Vec<String>,
    pub write_scope: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct OperatorCaps {
    pub read: Vec<String>,
    pub write: Vec<String>,
}

pub fn read_control_file(path: &Path) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        let parent = path.parent().ok_or("control file has no parent")?;
        let leaf = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or("control file has no Unicode leaf")?;
        let root = crate::native_fs::Root::open(parent)?;
        let snapshot = root
            .read(leaf, MAX_CONTROL_FILE_BYTES as usize)?
            .ok_or("control file absent")?;
        return String::from_utf8(snapshot.bytes).map_err(|_| "control file must be UTF-8".into());
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        const O_NONBLOCK: i32 = if cfg!(target_os = "linux") { 0o4000 } else { 4 };

        let mut file = secure_open(path, O_NONBLOCK)
            .map_err(|e| format!("cannot open control file '{}': {e}", path.display()))?;

        let meta_before = file.metadata().map_err(|e| {
            format!(
                "cannot access control file metadata '{}': {e}",
                path.display()
            )
        })?;

        if !meta_before.file_type().is_file() {
            return Err(format!(
                "control file '{}' is not a regular file (symlinks, directories and devices are denied)",
                path.display()
            ));
        }

        if meta_before.nlink() != 1 {
            return Err(format!(
                "control file '{}' has link count {} (hard links denied)",
                path.display(),
                meta_before.nlink()
            ));
        }

        if meta_before.len() > MAX_CONTROL_FILE_BYTES {
            return Err(format!(
                "control file '{}' exceeds maximum allowed size of {} bytes",
                path.display(),
                MAX_CONTROL_FILE_BYTES
            ));
        }

        let mut buf = Vec::new();
        file.by_ref()
            .take(MAX_CONTROL_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| format!("cannot read control file '{}': {e}", path.display()))?;

        if buf.len() > MAX_CONTROL_FILE_BYTES as usize {
            return Err(format!(
                "control file '{}' exceeds maximum allowed size of {} bytes",
                path.display(),
                MAX_CONTROL_FILE_BYTES
            ));
        }

        let meta_after = file.metadata().map_err(|e| {
            format!(
                "cannot access control file metadata after read '{}': {e}",
                path.display()
            )
        })?;

        if meta_before.dev() != meta_after.dev()
            || meta_before.ino() != meta_after.ino()
            || meta_before.len() != meta_after.len()
            || meta_before.mtime() != meta_after.mtime()
            || meta_before.mtime_nsec() != meta_after.mtime_nsec()
            || meta_before.ctime() != meta_after.ctime()
            || meta_before.ctime_nsec() != meta_after.ctime_nsec()
            || meta_after.nlink() != 1
            || buf.len() as u64 != meta_after.len()
        {
            return Err(format!(
                "control file '{}' metadata changed during read",
                path.display()
            ));
        }

        let path_meta = fs::symlink_metadata(path)
            .map_err(|e| format!("cannot verify control file path '{}': {e}", path.display()))?;

        if !path_meta.file_type().is_file()
            || path_meta.nlink() != 1
            || path_meta.dev() != meta_before.dev()
            || path_meta.ino() != meta_before.ino()
            || path_meta.len() != meta_before.len()
            || path_meta.mtime() != meta_before.mtime()
            || path_meta.mtime_nsec() != meta_before.mtime_nsec()
            || path_meta.ctime() != meta_before.ctime()
            || path_meta.ctime_nsec() != meta_before.ctime_nsec()
        {
            return Err(format!(
                "control file '{}' path identity changed",
                path.display()
            ));
        }

        let _ = secure_open(path, O_NONBLOCK).map_err(|e| {
            format!(
                "cannot re-verify control file path '{}': {e}",
                path.display()
            )
        })?;

        String::from_utf8(buf)
            .map_err(|e| format!("control file '{}' is not valid UTF-8: {e}", path.display()))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = path;
        Err("secure control file read is only supported on macOS".to_string())
    }
}

/// Project Unicode full-casefold ASCII projections for security name comparison.
/// Iterates chars Unicode `to_lowercase`, then expands:
/// ß -> ss, ſ -> s, ligatures FB00..FB06 -> listed ASCII strings (ẞ -> ss, K -> k).
/// Other chars retain Unicode lowercase exact scalars; does not strip accents or transliterate.
/// Comparison helper only; original path strings/digests are never changed.
pub fn security_name_fold(name: &str) -> String {
    let mut folded = String::with_capacity(name.len());
    for ch in name.chars() {
        for lower_ch in ch.to_lowercase() {
            match lower_ch {
                'ß' => folded.push_str("ss"),
                'ſ' => folded.push('s'),
                '\u{fb00}' => folded.push_str("ff"),
                '\u{fb01}' => folded.push_str("fi"),
                '\u{fb02}' => folded.push_str("fl"),
                '\u{fb03}' => folded.push_str("ffi"),
                '\u{fb04}' => folded.push_str("ffl"),
                '\u{fb05}' => folded.push_str("st"),
                '\u{fb06}' => folded.push_str("st"),
                // Python str.casefold() folds these even though Unicode
                // lowercase alone does not; keep one canonical implementation
                // here so every caller collides the same names.
                '\u{00b5}' => folded.push('\u{03bc}'),
                '\u{03c2}' => folded.push('\u{03c3}'),
                '\u{03d0}' => folded.push('\u{03b2}'),
                '\u{03d1}' => folded.push('\u{03b8}'),
                '\u{03d5}' => folded.push('\u{03c6}'),
                '\u{03d6}' => folded.push('\u{03c0}'),
                '\u{03f0}' => folded.push('\u{03ba}'),
                '\u{03f1}' => folded.push('\u{03c1}'),
                '\u{03f5}' => folded.push('\u{03b5}'),
                other => folded.push(other),
            }
        }
    }
    folded
}

#[cfg(feature = "study-public-inputs")]
fn study_public_input_pins(path: &str) -> Option<&'static Vec<&'static str>> {
    use std::{collections::HashMap, sync::OnceLock};

    static PINS: OnceLock<HashMap<&'static str, Vec<&'static str>>> = OnceLock::new();
    PINS.get_or_init(|| {
        let mut pins: HashMap<_, Vec<_>> = HashMap::new();
        for line in include_str!("study_public_inputs.tsv").lines() {
            let (name, hash) = line.split_once('\t').expect("invalid public input pin");
            pins.entry(name).or_default().push(hash);
        }
        pins
    })
    .get(path)
}

#[cfg(feature = "study-public-inputs")]
pub(crate) fn verify_study_public_input(path: &str, sha256: &str) -> Result<(), String> {
    if let Some(hashes) = study_public_input_pins(path)
        && !hashes.contains(&sha256)
    {
        return Err(format!(
            "study public input '{path}' differs from pinned bytes"
        ));
    }
    Ok(())
}

pub fn validate_path_syntax(p: &str, is_write: bool) -> Result<(), String> {
    validate_path(p, is_write, false)
}

pub(crate) fn validate_private_directory_path(path: &str) -> Result<(), String> {
    validate_path(path, false, true)
}

fn literal_next_route_segment(segment: &str) -> bool {
    let parameter = if let Some(optional) = segment
        .strip_prefix("[[...")
        .and_then(|s| s.strip_suffix("]]"))
    {
        optional
    } else if let Some(dynamic) = segment.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        dynamic.strip_prefix("...").unwrap_or(dynamic)
    } else {
        return false;
    };
    let mut bytes = parameter.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn validate_path(p: &str, is_write: bool, _is_private_directory: bool) -> Result<(), String> {
    if p.is_empty() {
        return Err("path cannot be empty".to_string());
    }
    if p.len() > MAX_PATH_LEN {
        return Err(format!(
            "path '{}' exceeds maximum length of {}",
            p, MAX_PATH_LEN
        ));
    }
    if p.contains('\0') {
        return Err("path contains NUL byte".to_string());
    }
    if p.contains('\\') {
        return Err("path contains backslash; use forward slash".to_string());
    }
    if p.starts_with('/') {
        return Err(format!("path '{}' is absolute; must be relative", p));
    }
    if p.ends_with('/') {
        return Err(format!("path '{}' has trailing slash", p));
    }
    if p.contains("//") {
        return Err(format!("path '{}' contains consecutive slashes", p));
    }
    if p.contains(':') {
        return Err(format!("path '{}' contains drive or colon character", p));
    }
    if p.contains(['*', '?']) {
        return Err(format!("path '{}' contains glob characters", p));
    }

    let segments: Vec<&str> = p.split('/').collect();
    let num_segments = segments.len();
    let next_app_parent = match segments.as_slice() {
        ["app", ..] => Some(1),
        ["src", "app", ..] | ["Inputs", "app", ..] => Some(2),
        ["Inputs", "src", "app", ..] => Some(3),
        _ => None,
    };
    for (idx, &seg) in segments.iter().enumerate() {
        if seg.is_empty() {
            return Err(format!("path '{}' contains empty component", p));
        }
        if seg == "." || seg == ".." {
            return Err(format!("path '{}' contains dot/traversal component", p));
        }
        if seg.contains(['[', ']'])
            && (is_write
                || !next_app_parent.is_some_and(|parent| idx >= parent)
                || (idx + 1 == num_segments && !_is_private_directory)
                || !literal_next_route_segment(seg))
        {
            return Err(format!("path '{}' contains unsupported bracket syntax", p));
        }
        if seg.starts_with('.')
            && !matches!(
                seg,
                ".github"
                    | ".cargo"
                    | ".gitignore"
                    | ".gitattributes"
                    | ".editorconfig"
                    | ".clippy.toml"
                    | ".eslintrc.json"
                    | ".eslintrc"
                    | ".prettierrc"
                    | ".prettierrc.json"
                    | ".npmignore"
            )
        {
            return Err(format!("path '{}' contains hidden component '{}'", p, seg));
        }

        let seg_lower = security_name_fold(seg);
        // Python relative(): components with trailing dots/spaces are not
        // portable (Windows strips them, creating aliases).
        if seg.trim_end_matches([' ', '.']) != seg {
            return Err(format!(
                "path '{}' contains component with trailing dot/space",
                p
            ));
        }
        // Python relative(): Windows reserved device names, with optional
        // extension, are nonportable aliases for every project file.
        let reserved_stem = seg_lower.split('.').next().unwrap_or("");
        if matches!(
            reserved_stem,
            "con"
                | "prn"
                | "aux"
                | "nul"
                | "com1"
                | "com2"
                | "com3"
                | "com4"
                | "com5"
                | "com6"
                | "com7"
                | "com8"
                | "com9"
                | "lpt1"
                | "lpt2"
                | "lpt3"
                | "lpt4"
                | "lpt5"
                | "lpt6"
                | "lpt7"
                | "lpt8"
                | "lpt9"
        ) {
            return Err(format!(
                "path '{}' contains reserved device name '{}'",
                p, seg
            ));
        }
        // Python relative(): private-key material extensions are never
        // portable project files.
        if seg_lower.ends_with(".pem")
            || seg_lower.ends_with(".key")
            || seg_lower.ends_with(".p12")
            || seg_lower.ends_with(".pfx")
        {
            return Err(format!("path '{}' refers to private key material", p));
        }
        if seg_lower == "auth.json" {
            return Err(format!("path '{}' refers to credential file auth.json", p));
        }
        const SOURCE_EXTS: &[&str] = &[
            "rs", "py", "js", "mjs", "cjs", "ts", "tsx", "jsx", "go", "java", "kt", "kts", "swift",
            "c", "cc", "cpp", "h", "hpp", "cs", "rb", "php", "lua",
        ];
        let is_terminal = idx + 1 == num_segments;
        // Go lexers often define package token in token/token.go. Check the
        // complete suffix, since admitting a directory alone must never admit
        // arbitrary descendants. Private copies also validate each parent.
        let go_source = if _is_private_directory {
            is_terminal && seg == "token"
        } else {
            matches!(
                &segments[idx..],
                ["token.go" | "token_test.go"] | ["token", "token.go" | "token_test.go"]
            )
        };
        // Other lexical source exceptions apply only to the final component.
        let is_lexical_source = is_terminal
            && seg.is_ascii()
            && seg_lower.rsplit_once('.').is_some_and(|(stem, ext)| {
                (matches!(stem, "tokenize" | "tokenizer" | "tokenization")
                    || matches!(
                        stem.strip_prefix('_').unwrap_or(stem),
                        "option_tokens"
                            | "syntax_tokens"
                            | "grammar_tokens"
                            | "lexer_tokens"
                            | "parser_tokens"
                    ))
                    && SOURCE_EXTS.contains(&ext)
            });
        // An exact Python source name for validation logic is a read-only input.
        // Arbitrary password-bearing paths and data remain forbidden.
        let is_password_validation_source = !is_write
            && is_terminal
            && seg.is_ascii()
            && seg.eq_ignore_ascii_case("password_validation.py");
        // A read-only React password component is ordinary UI source, not a
        // credential file. Keep the exception narrow: PascalCase component,
        // tsx/jsx, read-only. Writes and lowercase/data secret-looking names
        // retain the lexical policy (token.py, secrets.ts, tokenizer-password.ts).
        let is_component_password_source = !is_write
            && is_terminal
            && seg.is_ascii()
            && seg.rsplit_once('.').is_some_and(|(stem, ext)| {
                matches!(ext, "tsx" | "jsx")
                    && stem
                        .as_bytes()
                        .first()
                        .is_some_and(|c| c.is_ascii_uppercase())
                    && stem.contains("Password")
            });
        let is_forbidden_keyword = seg_lower.contains("secret")
            || seg_lower.contains("credential")
            || (seg_lower.contains("password")
                && !is_password_validation_source
                && !is_component_password_source)
            || (seg_lower.contains("token") && !is_lexical_source && !go_source);

        let has_config = seg_lower.contains("config");
        let is_allowed_config = if has_config && is_terminal && seg.is_ascii() {
            (!is_write && seg == ".editorconfig") || seg.rsplit('.').next().is_some_and(|ext| {
                SOURCE_EXTS.iter().any(|&e| ext.eq_ignore_ascii_case(e)) || matches!(seg, "tsconfig.json" | "jsconfig.json")
                    // Read-only specifications follow the existing JSON input
                    // exception. This does not admit credential keywords,
                    // hidden components, config directories or document writes.
                    || (!is_write && ["json", "md", "rst", "toml", "yaml", "yml", "xml", "cfg", "ini"].iter().any(|doc| ext.eq_ignore_ascii_case(doc)))
            })
        } else {
            false
        };

        if is_forbidden_keyword || (has_config && !is_allowed_config) {
            // The study permits exact public snapshots as read-only inputs.
            // Root::read verifies the pinned digest before returning any bytes.
            #[cfg(feature = "study-public-inputs")]
            if !is_write {
                let approved = if _is_private_directory {
                    // The only blocked ancestor in the frozen cohort. A private tree
                    // still walks the exact expected paths and checks each leaf's pin.
                    p == "src/_pytest/config"
                } else {
                    study_public_input_pins(p).is_some()
                };
                if approved {
                    continue;
                }
            }
            return Err(format!(
                "path '{}' refers to forbidden secret/config/credential file",
                p
            ));
        }

        if is_write && (seg_lower == "agents.md" || seg_lower == "license") {
            return Err(format!("writing {} is prohibited", seg));
        }
    }

    Ok(())
}

pub fn parse_contract(json_str: &str) -> Result<Contract, String> {
    let val = parse(json_str)?;
    let obj = val
        .as_object()
        .ok_or_else(|| "contract root must be a JSON object".to_string())?;

    let allowed_keys: HashSet<&str> = ["schema_version", "task_id", "goal", "inputs", "scope"]
        .iter()
        .copied()
        .collect();

    for (k, _) in obj {
        if !allowed_keys.contains(k.as_str()) {
            return Err(format!("unknown key in contract: '{}'", k));
        }
    }

    let schema_val = val
        .get("schema_version")
        .ok_or_else(|| "missing 'schema_version' in contract".to_string())?;
    match schema_val.as_integer_lexeme() {
        Some("1") => {}
        _ => {
            return Err(
                "schema_version must be integer lexeme 1 (not float, bool or other integer)"
                    .to_string(),
            );
        }
    }

    let task_id_val = val
        .get("task_id")
        .ok_or_else(|| "missing 'task_id' in contract".to_string())?;
    let task_id = task_id_val
        .as_str()
        .ok_or_else(|| "'task_id' must be a string".to_string())?;
    if task_id.is_empty() || task_id.len() > 64 {
        return Err("'task_id' length must be between 1 and 64 characters".to_string());
    }
    let first = task_id.chars().next().unwrap();
    if !first.is_ascii_alphanumeric() {
        return Err("first character of 'task_id' must be ASCII alphanumeric".to_string());
    }
    for c in task_id.chars() {
        if !c.is_ascii_alphanumeric() && c != '_' && c != '-' {
            return Err(format!("invalid character '{}' in 'task_id'", c));
        }
    }

    let goal_val = val
        .get("goal")
        .ok_or_else(|| "missing 'goal' in contract".to_string())?;
    let goal = goal_val
        .as_str()
        .ok_or_else(|| "'goal' must be a string".to_string())?;
    if goal.trim().is_empty() {
        return Err("'goal' cannot be blank".to_string());
    }
    if goal.chars().count() > 4000 {
        return Err("'goal' exceeds maximum length of 4000 characters".to_string());
    }

    let inputs_val = val
        .get("inputs")
        .ok_or_else(|| "missing 'inputs' in contract".to_string())?;
    let inputs_arr = inputs_val
        .as_array()
        .ok_or_else(|| "'inputs' must be an array".to_string())?;
    if inputs_arr.len() > 2048 {
        return Err("'inputs' exceeds maximum count of 2048".to_string());
    }
    let mut inputs = Vec::new();
    let mut seen_inputs = HashSet::new();
    for item in inputs_arr {
        let p = item
            .as_str()
            .ok_or_else(|| "each item in 'inputs' must be a string".to_string())?;
        validate_path_syntax(p, false)?;
        if !seen_inputs.insert(p.to_string()) {
            return Err(format!("duplicate path in 'inputs': '{}'", p));
        }
        inputs.push(p.to_string());
    }

    let scope_val = val
        .get("scope")
        .ok_or_else(|| "missing 'scope' in contract".to_string())?;
    let scope_obj = scope_val
        .as_object()
        .ok_or_else(|| "'scope' must be a JSON object".to_string())?;
    for (k, _) in scope_obj {
        if k != "write" {
            return Err(format!("unknown key in 'scope': '{}'", k));
        }
    }
    let write_val = scope_val
        .get("write")
        .ok_or_else(|| "missing 'write' in 'scope'".to_string())?;
    let write_arr = write_val
        .as_array()
        .ok_or_else(|| "'scope.write' must be an array".to_string())?;
    if write_arr.is_empty() || write_arr.len() > 64 {
        return Err("'scope.write' count must be between 1 and 64".to_string());
    }
    let mut write_scope = Vec::new();
    let mut seen_writes = HashSet::new();
    for item in write_arr {
        let p = item
            .as_str()
            .ok_or_else(|| "each item in 'scope.write' must be a string".to_string())?;
        validate_path_syntax(p, true)?;
        if !seen_writes.insert(p.to_string()) {
            return Err(format!("duplicate path in 'scope.write': '{}'", p));
        }
        write_scope.push(p.to_string());
    }

    // Check file-parent conflict among all selected paths
    let mut all_selected = Vec::new();
    all_selected.extend(inputs.iter().cloned());
    for w in &write_scope {
        if !all_selected.contains(w) {
            all_selected.push(w.clone());
        }
    }
    check_file_parent_conflicts(&all_selected)?;

    Ok(Contract {
        schema_version: 1,
        task_id: task_id.to_string(),
        goal: goal.to_string(),
        inputs,
        write_scope,
    })
}

pub fn parse_operator(json_str: &str) -> Result<OperatorCaps, String> {
    let val = parse(json_str)?;
    let obj = val
        .as_object()
        .ok_or_else(|| "operator root must be a JSON object".to_string())?;

    for (k, _) in obj {
        if k != "read" && k != "write" {
            return Err(format!("unknown key in operator: '{}'", k));
        }
    }

    let read_val = val
        .get("read")
        .ok_or_else(|| "missing 'read' in operator".to_string())?;
    let read_arr = read_val
        .as_array()
        .ok_or_else(|| "'read' in operator must be an array".to_string())?;
    let mut read = Vec::new();
    let mut seen_read = HashSet::new();
    for item in read_arr {
        let p = item
            .as_str()
            .ok_or_else(|| "each item in operator 'read' must be a string".to_string())?;
        validate_path_syntax(p, false)?;
        if !seen_read.insert(p.to_string()) {
            return Err(format!("duplicate path in operator 'read': '{}'", p));
        }
        read.push(p.to_string());
    }

    let write_val = val
        .get("write")
        .ok_or_else(|| "missing 'write' in operator".to_string())?;
    let write_arr = write_val
        .as_array()
        .ok_or_else(|| "'write' in operator must be an array".to_string())?;
    let mut write = Vec::new();
    let mut seen_write = HashSet::new();
    for item in write_arr {
        let p = item
            .as_str()
            .ok_or_else(|| "each item in operator 'write' must be a string".to_string())?;
        validate_path_syntax(p, true)?;
        if !seen_write.insert(p.to_string()) {
            return Err(format!("duplicate path in operator 'write': '{}'", p));
        }
        write.push(p.to_string());
    }

    Ok(OperatorCaps { read, write })
}

pub fn validate_operator_caps(contract: &Contract, operator: &OperatorCaps) -> Result<(), String> {
    let op_read_set: HashSet<&str> = operator.read.iter().map(|s| s.as_str()).collect();
    let op_write_set: HashSet<&str> = operator.write.iter().map(|s| s.as_str()).collect();

    for inp in &contract.inputs {
        if !op_read_set.contains(inp.as_str()) {
            return Err(format!(
                "contract input '{}' not permitted by operator read capabilities",
                inp
            ));
        }
    }

    for wr in &contract.write_scope {
        if !op_write_set.contains(wr.as_str()) {
            return Err(format!(
                "contract write '{}' not permitted by operator write capabilities",
                wr
            ));
        }
    }

    Ok(())
}

pub(crate) fn check_file_parent_conflicts(paths: &[String]) -> Result<(), String> {
    let mut indices = std::collections::HashMap::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        indices.entry(path.as_str()).or_insert(index);
    }
    let mut first = None;
    for (child, path) in paths.iter().enumerate() {
        for (offset, _) in path.match_indices('/') {
            if let Some(&parent) = indices.get(&path[..offset]) {
                let pair = (parent, child);
                first = Some(first.map_or(pair, |previous| std::cmp::min(previous, pair)));
            }
        }
    }
    if let Some((parent, child)) = first {
        return Err(format!(
            "file-parent conflict between '{}' and '{}'",
            paths[parent], paths[child]
        ));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn file_parent_conflicts_preserve_path_boundaries_and_input_order() {
    let paths = |items: &[&str]| {
        items
            .iter()
            .map(|path| path.to_string())
            .collect::<Vec<_>>()
    };
    assert!(check_file_parent_conflicts(&paths(&["a", "a-b/c", "ab/c"])).is_ok());
    assert_eq!(
        check_file_parent_conflicts(&paths(&["z", "a/leaf", "a", "z/deep/first", "z/second"])),
        Err("file-parent conflict between 'z' and 'z/deep/first'".into()),
    );
}

pub fn validate_filesystem(project_dir: &Path, contract: &Contract) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let root = crate::native_fs::Root::open(project_dir)?;
        for input in &contract.inputs {
            if root.read(input, 4_194_304)?.is_none() {
                return Err(format!("input '{input}' absent"));
            }
        }
        for write in &contract.write_scope {
            if root.read(write, 4_194_304)?.is_some() && !contract.inputs.contains(write) {
                return Err(format!(
                    "existing writable file '{write}' must also be input"
                ));
            }
        }
        return root.verify_visible_root();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let root_meta = fs::symlink_metadata(project_dir).map_err(|e| {
            format!(
                "project directory '{}' does not exist or inaccessible: {e}",
                project_dir.display()
            )
        })?;

        if root_meta.file_type().is_symlink() {
            return Err(format!(
                "project directory '{}' is a symlink",
                project_dir.display()
            ));
        }

        if !root_meta.file_type().is_dir() {
            return Err(format!(
                "project directory '{}' is not a directory",
                project_dir.display()
            ));
        }

        let mut all_paths = Vec::new();
        all_paths.extend(contract.inputs.iter());
        for w in &contract.write_scope {
            if !all_paths.contains(&w) {
                all_paths.push(w);
            }
        }

        // Component-wise traversal for symlink detection and directory ancestry
        for path_str in &all_paths {
            let mut curr = project_dir.to_path_buf();
            let segments: Vec<&str> = path_str.split('/').collect();
            for (i, seg) in segments.iter().enumerate() {
                curr.push(seg);
                match fs::symlink_metadata(&curr) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(format!(
                                "path '{}' component '{}' is a symlink",
                                path_str, seg
                            ));
                        }
                        if i < segments.len() - 1 && !meta.file_type().is_dir() {
                            return Err(format!(
                                "path '{}' component '{}' is not a directory",
                                path_str, seg
                            ));
                        }
                    }
                    Err(_) => {
                        // Component does not exist; stop checking further components for this path
                        break;
                    }
                }
            }
        }

        // Validate public snapshots on Unix during sealing as well as at read time.
        #[cfg(all(feature = "study-public-inputs", unix))]
        {
            let mut pinned = contract
                .inputs
                .iter()
                .filter(|p| study_public_input_pins(p).is_some());
            if let Some(first) = pinned.next() {
                let root = crate::native_fs::Root::open(project_dir)?;
                for input in std::iter::once(first).chain(pinned) {
                    if root.read(input, 4_194_304)?.is_none() {
                        return Err(format!("input '{input}' absent"));
                    }
                }
            }
        }

        // Inputs must exist and be regular files
        for inp in &contract.inputs {
            let full = project_dir.join(inp);
            let meta = fs::symlink_metadata(&full)
                .map_err(|_| format!("declared input '{}' does not exist", inp))?;
            if meta.file_type().is_symlink() {
                return Err(format!("input '{}' is a symlink", inp));
            }
            if !meta.file_type().is_file() {
                return Err(format!("input '{}' is not a regular file", inp));
            }
        }

        // Scope write validation: existing writable files must be in inputs
        for wr in &contract.write_scope {
            let full = project_dir.join(wr);
            match fs::symlink_metadata(&full) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(format!("write path '{}' is a symlink", wr));
                    }
                    if !meta.file_type().is_file() {
                        return Err(format!(
                            "write path '{}' exists but is not a regular file",
                            wr
                        ));
                    }
                    if !contract.inputs.contains(wr) {
                        return Err(format!(
                            "existing writable file '{}' must also be declared in inputs",
                            wr
                        ));
                    }
                }
                Err(_) => {
                    // Absent new output accepted because ancestors were already verified above
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_path_syntax_valid() {
        assert!(validate_path_syntax("src/main.rs", false).is_ok());
        assert!(validate_path_syntax("Cargo.toml", false).is_ok());
        assert!(validate_path_syntax("docs/api/v1/readme.txt", false).is_ok());
    }

    #[test]
    fn next_route_segments_and_editorconfig_are_literal_read_inputs() {
        for path in [
            ".editorconfig",
            "web/.editorconfig",
            "app/[lang]/page.tsx",
            "app/[[...slug]]/page.tsx",
            "src/app/docs/[...segments]/route.ts",
            "Inputs/app/[lang]/page.tsx",
            "Inputs/src/app/docs/[[...rest]]/route.ts",
        ] {
            assert!(validate_path_syntax(path, false).is_ok(), "{path}");
            assert!(validate_path_syntax(path, true).is_err(), "{path}");
        }
        for directory in [
            "app/[lang]",
            "Inputs/app/[lang]",
            "src/app/docs/[...slug]",
            "app/[[...rest]]",
        ] {
            assert!(
                validate_private_directory_path(directory).is_ok(),
                "{directory}"
            );
            assert!(
                validate_path_syntax(directory, false).is_err(),
                "{directory}"
            );
            assert!(
                validate_path_syntax(directory, true).is_err(),
                "{directory}"
            );
        }
        for directory in [
            "docs/[lang]",
            "app/[secret]",
            "app/[l*]",
            "app/[[lang]]",
            "app/[lang]/..",
        ] {
            assert!(
                validate_private_directory_path(directory).is_err(),
                "{directory}"
            );
        }
        for path in [
            ".editorconfig/auth.json",
            "app/[lang]/auth.json",
            "app/[secret]/page.tsx",
            "app/[lang]/../page.tsx",
            "app/[lang]suffix/page.tsx",
            "app/[[lang]]/page.tsx",
            "app/[lang]/page?.tsx",
            "app/[l*]/page.tsx",
            "app/[]/page.tsx",
            "docs/[lang]/page.tsx",
            "Inputs/docs/[lang]/page.tsx",
            "Inputs/app/[lang]/auth.json",
            "Inputs/app/[[lang]]/page.tsx",
        ] {
            assert!(validate_path_syntax(path, false).is_err(), "{path}");
        }
    }

    #[test]
    fn read_only_source_names_with_secret_words_are_inputs() {
        for path in [
            "app/src/components/admin/AdminResetPasswordForm.tsx",
            "app/src/components/admin/AdminResetPasswordView.tsx",
            "app/src/components/admin/StepUpPasswordField.tsx",
            "app/src/components/admin/ResetPasswordForm.jsx",
        ] {
            assert!(validate_path_syntax(path, false).is_ok(), "{path}");
            assert!(validate_path_syntax(path, true).is_err(), "{path}");
        }
        for path in [
            "secrets.ts",
            "src/token-store.ts",
            "src/credential-helper.py",
            "tokenizer-password.ts",
            "password.txt",
            "secrets.json",
            "passwordForm.tsx",
            "src/SecretPasswordForm.tsx",
            "src/CredentialPasswordForm.jsx",
            "src/TokenPasswordForm.tsx",
            "src/PasswordComponents/Form.tsx",
        ] {
            assert!(validate_path_syntax(path, false).is_err(), "{path}");
        }
    }

    #[test]
    fn go_lexer_sources_do_not_grant_the_directory() {
        for write in [false, true] {
            for path in [
                "token.go",
                "lang/token.go",
                "token/token.go",
                "src/token/token_test.go",
            ] {
                assert!(validate_path_syntax(path, write).is_ok(), "{path}");
            }
            for path in [
                "token",
                "token/helper.go",
                "token/token.json",
                "token/token.go.bak",
                "token/secret.go",
                "token/token/token.go",
                "token/nested/token.go",
                "api_token.go",
                "tokens/token.go",
                "Token/token.go",
                "TOKEN.go",
                "token.env",
                "token/token.go/key",
                "secret/token.go",
                "token/../token.go",
            ] {
                assert!(validate_path_syntax(path, write).is_err(), "{path}");
            }
        }
        assert!(validate_private_directory_path("src/token").is_ok());
        for path in [
            "token/token",
            "token/data",
            "token.go",
            "api_token",
            "secret/token",
        ] {
            assert!(validate_private_directory_path(path).is_err(), "{path}");
        }
    }

    #[test]
    fn lexical_modules_remain_scoped_source_files() {
        for write in [false, true] {
            for path in [
                "cli/_option_tokens.py",
                "src/grammar_tokens.rs",
                "syntax_tokens.ts",
            ] {
                assert!(validate_path_syntax(path, write).is_ok(), "{path}");
            }
            for path in [
                "cli/api_tokens.py",
                "cli/_option_tokens.json",
                "lexer_tokens/config.py",
                "secret/grammar_tokens.rs",
            ] {
                assert!(validate_path_syntax(path, write).is_err(), "{path}");
            }
        }
    }

    #[test]
    fn test_path_syntax_invalid() {
        assert!(validate_path_syntax("", false).is_err());
        assert!(validate_path_syntax("/src/main.rs", false).is_err());
        assert!(validate_path_syntax("src/../main.rs", false).is_err());
        assert!(validate_path_syntax("src/./main.rs", false).is_err());
        assert!(validate_path_syntax("src//main.rs", false).is_err());
        assert!(validate_path_syntax("src/main.rs/", false).is_err());
        assert!(validate_path_syntax("src\\.git", false).is_err());
        assert!(validate_path_syntax(".hidden", false).is_err());
        assert!(validate_path_syntax("secret_key.pem", false).is_err());
        assert!(validate_path_syntax("app.config", false).is_err());
        assert!(validate_path_syntax("auth.json", false).is_err());
        assert!(validate_path_syntax("AGENTS.md", true).is_err());
        assert!(validate_path_syntax("LICENSE", true).is_err());
        assert!(validate_path_syntax("LICENSE", false).is_ok());
    }

    #[test]
    fn selected_config_specifications_are_read_only() {
        for path in [
            "docs/CURRENT-CONFIG.md",
            "docs/configuration.rst",
            "CONFIG.MD",
        ] {
            assert!(validate_path_syntax(path, false).is_ok(), "{path}");
            assert!(validate_path_syntax(path, true).is_err(), "{path}");
        }
        for path in [
            "config/passwords.md",
            "docs/config-secrets.md",
            "docs/config-token.rst",
            ".config/spec.md",
            "docs/../config.md",
            "config/spec.md",
            "docs/config.txt",
        ] {
            assert!(validate_path_syntax(path, false).is_err(), "{path}");
        }
        assert!(validate_path_syntax("src/config.rs", true).is_ok());
        assert!(validate_path_syntax("config.json", false).is_ok());
        assert!(validate_path_syntax("config.json", true).is_err());
    }

    #[test]
    fn exact_lexical_source_names_do_not_imply_credentials() {
        for path in [
            "src/tokenizer.rs",
            "tokenize.py",
            "lib/tokenization.ts",
            "TOKENIZER.PY",
        ] {
            assert!(validate_path_syntax(path, false).is_ok(), "{path}");
            assert!(validate_path_syntax(path, true).is_ok(), "{path}");
        }
        for path in [
            "token.py",
            "token.json",
            "tokenizer.json",
            "tokenizer.env",
            "tokenizer.txt",
            "tokenizer.py.bak",
            "tokenizer/tokenizer.py",
            "tokenizer-secret.py",
            "tokenizer_credentials.rs",
            "tokenizer-password.ts",
            "toKenizer.rs",
            ".tokenizer.py",
            "src/../tokenizer.py",
        ] {
            assert!(validate_path_syntax(path, false).is_err(), "{path}");
            assert!(validate_path_syntax(path, true).is_err(), "{path}");
        }
    }

    #[test]
    #[cfg(any(unix, target_os = "windows"))]
    fn beta_accepts_other_password_validation_source_and_research_checks_the_pin() {
        let path = "django/contrib/auth/password_validation.py";
        assert!(validate_path_syntax(path, false).is_ok());
        assert!(validate_path_syntax(path, true).is_err());
        assert!(validate_path_syntax("password_validation.json", false).is_err());
        let base = std::env::temp_dir().canonicalize().unwrap();
        #[cfg(target_os = "windows")]
        let base = std::path::PathBuf::from(base.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let root = base.join(format!(
            "sky-profile-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let target = root.join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"def validate(value): return len(value) > 23\n").unwrap();
        let result = crate::native_fs::Root::open(&root)
            .unwrap()
            .read(path, 4096);
        fs::remove_dir_all(root).unwrap();
        #[cfg(not(feature = "study-public-inputs"))]
        assert!(result.unwrap().is_some());
        #[cfg(feature = "study-public-inputs")]
        assert!(result.unwrap_err().contains("differs from pinned bytes"));
    }

    #[test]
    fn test_security_name_fold_and_unicode_mappings() {
        // Exact listed ASCII projections
        assert_eq!(security_name_fold("ß"), "ss");
        assert_eq!(security_name_fold("ſ"), "s");
        assert_eq!(security_name_fold("ẞ"), "ss");
        assert_eq!(security_name_fold("K"), "k");
        assert_eq!(security_name_fold("ﬀ"), "ff");
        assert_eq!(security_name_fold("ﬁ"), "fi");
        assert_eq!(security_name_fold("ﬂ"), "fl");
        assert_eq!(security_name_fold("ﬃ"), "ffi");
        assert_eq!(security_name_fold("ﬄ"), "ffl");
        assert_eq!(security_name_fold("ﬅ"), "st");
        assert_eq!(security_name_fold("ﬆ"), "st");

        // Generic Unicode paths retained in lowercase without transliteration/stripping
        assert_eq!(security_name_fold("Тест"), "тест");
        assert_eq!(security_name_fold("München"), "münchen");

        // Credential/secret aliases rejected in read and write
        assert!(validate_path_syntax("auth.jſon", false).is_err());
        assert!(validate_path_syntax("auth.jſon", true).is_err());
        assert!(validate_path_syntax("paßword.txt", false).is_err());
        assert!(validate_path_syntax("toKen.txt", false).is_err());
        assert!(validate_path_syntax("conﬁg.toml", false).is_err());

        // Protected names (LICENSE and AGENTS.md) write rejected, read allowed if syntax valid
        assert!(validate_path_syntax("LICENſE", true).is_err());
        assert!(validate_path_syntax("LICENſE", false).is_ok());
        assert!(validate_path_syntax("AGENTſ.md", true).is_err());
        assert!(validate_path_syntax("AGENTſ.md", false).is_ok());

        // Generic Unicode paths allowed
        assert!(validate_path_syntax("документы/файл.txt", false).is_ok());
        assert!(validate_path_syntax("src/münchen.rs", true).is_ok());
    }

    #[test]
    fn test_operator_caps_verification() {
        let contract = Contract {
            schema_version: 1,
            task_id: "test-task".to_string(),
            goal: "Run test".to_string(),
            inputs: vec!["src/lib.rs".to_string()],
            write_scope: vec!["src/lib.rs".to_string()],
        };

        let valid_op = OperatorCaps {
            read: vec!["src/lib.rs".to_string(), "Cargo.toml".to_string()],
            write: vec!["src/lib.rs".to_string()],
        };
        assert!(validate_operator_caps(&contract, &valid_op).is_ok());

        let invalid_op = OperatorCaps {
            read: vec!["Cargo.toml".to_string()],
            write: vec!["src/lib.rs".to_string()],
        };
        assert!(validate_operator_caps(&contract, &invalid_op).is_err());
    }

    #[test]
    fn test_filesystem_symlink_rejection() {
        use std::env::temp_dir;
        let dir = temp_dir().join(format!(
            "sky_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.txt");
        fs::write(&target, "data").unwrap();
        #[cfg(unix)]
        let link = dir.join("sym.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();

        #[cfg(unix)]
        {
            let contract = Contract {
                schema_version: 1,
                task_id: "symlink-test".to_string(),
                goal: "Check symlink".to_string(),
                inputs: vec!["sym.txt".to_string()],
                write_scope: vec!["target.txt".to_string()],
            };
            assert!(validate_filesystem(&dir, &contract).is_err());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_read_control_file_valid() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "sky_ctrl_valid_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("valid.json");
        fs::write(&file_path, "{\"test\": 123}").unwrap();

        let res = read_control_file(&file_path);
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        assert_eq!(res.unwrap(), "{\"test\": 123}");
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        assert!(res.is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn test_read_control_file_symlinks() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "sky_ctrl_sym_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.json");
        fs::write(&target, "{\"test\": 123}").unwrap();
        let symlink = dir.join("link.json");
        std::os::unix::fs::symlink(&target, &symlink).unwrap();

        assert!(read_control_file(&symlink).is_err());

        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let sub_file = sub.join("f.json");
        fs::write(&sub_file, "{\"sub\": 1}").unwrap();
        let sub_sym = dir.join("sub_link");
        std::os::unix::fs::symlink(&sub, &sub_sym).unwrap();
        assert!(read_control_file(&sub_sym.join("f.json")).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn test_read_control_file_hardlinks() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "sky_ctrl_hl_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.json");
        fs::write(&target, "{\"test\": 123}").unwrap();
        let hardlink = dir.join("hl.json");
        fs::hard_link(&target, &hardlink).unwrap();

        assert!(read_control_file(&target).is_err());
        assert!(read_control_file(&hardlink).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_read_control_file_bounds_and_invalid() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "sky_ctrl_bounds_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let big = dir.join("big.json");
        let big_data = vec![b'a'; (MAX_CONTROL_FILE_BYTES + 1) as usize];
        fs::write(&big, &big_data).unwrap();
        assert!(read_control_file(&big).is_err());

        let bad_utf8 = dir.join("bad.json");
        fs::write(&bad_utf8, [0xff, 0xfe, 0xfd]).unwrap();
        assert!(read_control_file(&bad_utf8).is_err());

        assert!(read_control_file(&dir).is_err());

        let missing = dir.join("nonexistent.json");
        assert!(read_control_file(&missing).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn secure_open(path: &Path, flags: i32) -> std::io::Result<std::fs::File> {
    #[cfg(target_os = "linux")]
    {
        crate::linux_posix::open_nofollow(path, flags)
    }
    #[cfg(target_os = "macos")]
    {
        OpenOptions::new()
            .read(true)
            .custom_flags(0x2000_0000 | flags)
            .open(path)
    }
}

#[cfg(test)]
mod repository_boundary_tests {
    use super::*;
    #[test]
    fn public_repository_configs_keep_credential_denials() {
        for p in [
            ".gitignore",
            ".cargo/config.toml",
            ".github/workflows/ci.yml",
            ".clippy.toml",
            "src/main.ts",
        ] {
            assert!(validate_path_syntax(p, false).is_ok(), "{p}");
        }
        assert!(validate_path_syntax("tsconfig.json", true).is_ok());
        for p in [
            ".env",
            ".ssh/id_ed25519",
            ".aws/credentials",
            ".git/config",
            "secret.json",
            "auth.json",
            "src/../x.rs",
        ] {
            assert!(validate_path_syntax(p, false).is_err(), "{p}");
        }
    }
    #[test]
    fn repository_input_count_is_bounded() {
        let inputs = (0..2048)
            .map(|i| format!("\"src/f{i}.rs\""))
            .collect::<Vec<_>>()
            .join(",");
        let text = format!(
            r#"{{"schema_version":1,"task_id":"repo","goal":"test","inputs":[{}],"scope":{{"write":["src/f0.rs"]}}}}"#,
            inputs
        );
        assert!(parse_contract(&text).is_ok());
        let too_many = text.replace("src/f2047.rs\"", "src/f2047.rs\",\"src/f2048.rs\"");
        assert!(parse_contract(&too_many).is_err());
    }
}
