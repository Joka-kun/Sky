// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Operator-selected, whole-task CLI. This route never opens an inference bridge.
use super::util::{self, get_str, obj, s};
use ring::digest::{Context, SHA256};
use sky::json::JsonValue;
use std::io::Read;
use std::path::{Path, PathBuf};

mod events;
mod process;
pub(super) use events::Report;
pub(super) use process::invoke;

const CREDITS: &str = "AGY_CREDITS_NOT_DISABLED";

pub(super) fn validate_model(model: &str) -> Result<(), String> {
    if !cfg!(unix) {
        return Err("The agy worker requires macOS or Linux".into());
    }
    match model {
        "gemini-4-neon-medium" | "gemini-4-hydrogen-medium" => Ok(()),
        _ => Err("Choose gemini-4-neon-medium or gemini-4-hydrogen-medium for agy".into()),
    }
}

fn fingerprint(path: &Path) -> Result<String, String> {
    let bad = "AGY_BINARY_UNAVAILABLE";
    let meta = path.symlink_metadata().map_err(|_| bad)?;
    if !path.is_absolute() || !meta.is_file() || meta.len() > 1 << 30 {
        return Err(bad.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 || mode & 0o002 != 0 {
            return Err(bad.into());
        }
    }
    let mut file = std::fs::File::open(path).map_err(|_| bad)?;
    let mut hash = Context::new(&SHA256);
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf).map_err(|_| bad)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub(super) fn pin(path: &Path) -> Result<String, String> {
    if !path.is_absolute() {
        return Err("--agy-bin must be absolute".into());
    }
    let path = path.canonicalize().map_err(|_| "AGY_BINARY_UNAVAILABLE")?;
    Ok(sky::json::stringify(&obj(vec![
        ("path", s(path.to_str().ok_or("Invalid agy path")?)),
        ("sha256", s(fingerprint(&path)?)),
    ])))
}

pub(super) fn executable(base: &Path) -> Result<PathBuf, String> {
    let pin = util::read_json(&base.join("runtime/antigravity.json"), 16384)?;
    let path = PathBuf::from(get_str(&pin, "path").ok_or("AGY_BINARY_UNAVAILABLE")?);
    if get_str(&pin, "sha256") != Some(fingerprint(&path)?.as_str()) {
        return Err("AGY_BINARY_CHANGED".into());
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(CREDITS)?;
    let settings = util::read_json(&home.join(".gemini/antigravity-cli/settings.json"), 1 << 20)
        .map_err(|_| CREDITS)?;
    if settings.get("useG1Credits").and_then(JsonValue::as_bool) != Some(false) {
        return Err(CREDITS.into());
    }
    Ok(path)
}
