use crate::types::{
    Contract, MAX_CHECKS, MAX_CONTEXT_BYTES_CEILING, MAX_OUTPUT_TOKENS_CEILING, MAX_PATH_LEN,
    MAX_REQUEST_ID_LEN, MAX_TASK_CHARS, MAX_WRITABLE_PATHS, SkyError, SkyResult,
};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    hex_encode(&digest)
}

pub fn blake3_hex(data: &[u8]) -> String {
    let hash = blake3::hash(data);
    hex_encode(hash.as_bytes())
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Port of Sky's `security_name_fold`: folds ASCII uppercase and Unicode case-folding
/// ligatures so colliding case-insensitive filenames on macOS/Windows are caught.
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
                '\u{fb05}' | '\u{fb06}' => folded.push_str("st"),
                other => folded.push(other),
            }
        }
    }
    folded
}

pub fn validate_request_id(id: &str) -> SkyResult<()> {
    if id.is_empty() || id.len() > MAX_REQUEST_ID_LEN {
        return Err(SkyError::InvalidContract(
            "request_id must be 1..=64 ASCII characters".into(),
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(SkyError::InvalidContract(format!(
            "request_id '{id}' contains invalid character (allowed: [A-Za-z0-9_-])"
        )));
    }
    #[cfg(windows)]
    sky::native_fs::validate_component(id).map_err(SkyError::InvalidContract)?;
    Ok(())
}

pub fn validate_rel_path(p: &str) -> SkyResult<()> {
    if p.is_empty() {
        return Err(SkyError::InvalidContract("path cannot be empty".into()));
    }
    if p.len() > MAX_PATH_LEN {
        return Err(SkyError::InvalidContract(format!(
            "path '{p}' exceeds {MAX_PATH_LEN} bytes"
        )));
    }
    if p.starts_with('/') || p.ends_with('/') {
        return Err(SkyError::InvalidContract(format!(
            "path '{p}' must be relative without leading/trailing '/'"
        )));
    }
    if p.chars()
        .any(|ch| ch.is_control() || matches!(ch, '\\' | ':'))
    {
        return Err(SkyError::InvalidContract(format!(
            "path '{p}' contains a control character, backslash or colon"
        )));
    }
    for seg in p.split('/') {
        #[cfg(windows)]
        sky::native_fs::validate_component(seg).map_err(SkyError::InvalidContract)?;
        if seg.is_empty() || seg == "." || seg == ".." || seg.eq_ignore_ascii_case(".git") {
            return Err(SkyError::InvalidContract(format!(
                "path '{p}' contains disallowed segment '{seg}'"
            )));
        }
    }
    Ok(())
}

pub fn is_write_allowed(c: &Contract, rel: &str) -> bool {
    c.write_paths.iter().any(|p| p == rel)
}

pub fn is_create_allowed(c: &Contract, rel: &str) -> bool {
    c.create_paths.iter().any(|p| p == rel)
}

pub fn is_read_allowed(c: &Contract, rel: &str) -> bool {
    c.read_paths.iter().any(|p| p == rel)
        || c.write_paths.iter().any(|p| p == rel)
        || c.create_paths.iter().any(|p| p == rel)
}

// Run before any discovery or cache access. A scoped task may still
// be waiting for its writable target or checks to be resolved.
pub fn validate_request(c: &Contract) -> SkyResult<()> {
    if !std::path::Path::new(&c.project).is_absolute() {
        return Err(SkyError::InvalidContract(
            "project path must be absolute".into(),
        ));
    }
    validate_request_id(&c.request_id)?;
    if c.task.trim().is_empty() {
        return Err(SkyError::InvalidContract("task cannot be blank".into()));
    }
    if c.task.chars().count() > MAX_TASK_CHARS {
        return Err(SkyError::InvalidContract(format!(
            "task exceeds {MAX_TASK_CHARS} Unicode characters"
        )));
    }
    if let Some(dir) = &c.scope_dir
        && dir != "."
    {
        validate_rel_path(dir)?;
    }
    if c.read_paths.len() + c.check_inputs.len() > 4096
        || c.write_paths.len() + c.create_paths.len() > MAX_WRITABLE_PATHS
        || c.checks.len() > MAX_CHECKS
    {
        return Err(SkyError::InvalidContract("too many files or checks".into()));
    }
    for chk in &c.checks {
        if chk.trim().is_empty() || chk.len() > 16_384 || chk.contains('\0') {
            return Err(SkyError::InvalidContract(
                "invalid or oversized check command".into(),
            ));
        }
    }
    if c.max_output_tokens == 0 || c.max_output_tokens > MAX_OUTPUT_TOKENS_CEILING {
        return Err(SkyError::InvalidContract(format!(
            "max_output_tokens must be in 1..={MAX_OUTPUT_TOKENS_CEILING}"
        )));
    }
    if c.max_context_bytes == 0 || c.max_context_bytes > MAX_CONTEXT_BYTES_CEILING {
        return Err(SkyError::InvalidContract(format!(
            "max_context_bytes must be in 1..={MAX_CONTEXT_BYTES_CEILING}"
        )));
    }
    if !(1..=64).contains(&c.max_turns) || !(1..=120_000).contains(&c.check_timeout_ms) {
        return Err(SkyError::InvalidContract(
            "invalid turn or check time limit".into(),
        ));
    }
    let mut inputs = HashSet::new();
    for p in c
        .read_paths
        .iter()
        .chain(&c.check_inputs)
        .chain(&c.write_paths)
        .chain(&c.create_paths)
    {
        validate_rel_path(p)?;
        let folded = security_name_fold(p);
        if !inputs.insert(folded) {
            return Err(SkyError::InvalidContract(format!(
                "duplicate or case-colliding scope path '{p}'"
            )));
        }
    }
    for p in &inputs {
        if p.match_indices('/')
            .any(|(idx, _)| inputs.contains(&p[..idx]))
        {
            return Err(SkyError::InvalidContract(
                "file and parent paths overlap".into(),
            ));
        }
    }
    Ok(())
}

pub fn validate_contract(c: &Contract) -> SkyResult<()> {
    validate_request(c)?;
    let total_writable = c.write_paths.len() + c.create_paths.len();
    if total_writable == 0 || total_writable > MAX_WRITABLE_PATHS {
        return Err(SkyError::InvalidContract(format!(
            "declare 1..={MAX_WRITABLE_PATHS} writable/create paths in total"
        )));
    }
    if c.checks.is_empty() || c.checks.len() > MAX_CHECKS {
        return Err(SkyError::InvalidContract(format!(
            "declare 1..={MAX_CHECKS} checks"
        )));
    }
    if let Some(rf) = &c.return_file {
        validate_rel_path(rf)?;
        if !(is_write_allowed(c, rf) || is_create_allowed(c, rf)) {
            return Err(SkyError::InvalidContract(format!(
                "return_file '{rf}' must be in write_paths or create_paths"
            )));
        }
    }
    Ok(())
}
