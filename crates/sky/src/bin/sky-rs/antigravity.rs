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

// The CLI owns the catalog. Only validate the shape of the operator's slug
// here. Headless agy rejects unavailable variants without retrying another.
pub(super) const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub(super) fn validate_model(model: &str) -> Result<(), String> {
    if !cfg!(unix) {
        return Err("The agy worker requires macOS or Linux".into());
    }
    let valid = sky::model_client::valid_model_name(model)
        && model.starts_with(|c: char| c.is_ascii_alphanumeric())
        && model.ends_with(|c: char| c.is_ascii_alphanumeric())
        && !model.contains(['/', ':']);
    if !valid {
        return Err("Use an exact model ID from agy models".into());
    }
    Ok(())
}

pub(super) fn effort(model: &str) -> Option<&str> {
    model
        .rsplit_once('-')
        .map(|(_, level)| level)
        .filter(|level| EFFORTS.contains(level))
}

/// Pin one full slug for config, grants, the process and its receipt. A
/// separate effort replaces the final level, never the model family.
pub(super) fn variant(model: &str, level: &str) -> Result<String, String> {
    validate_model(model)?;
    if !EFFORTS.contains(&level) {
        return Err("Use an agy effort of low, medium, high, xhigh or max".into());
    }
    let family = model
        .rsplit_once('-')
        .filter(|(_, suffix)| EFFORTS.contains(suffix))
        .map_or(model, |(base, _)| base);
    let id = format!("{family}-{level}");
    validate_model(&id)?;
    Ok(id)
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn model_slugs_are_not_flags_paths_or_prompts() {
        for bad in [
            "", "--help", "../model", "a/b", "http:foo", "a b", "model\nx",
        ] {
            assert!(validate_model(bad).is_err(), "{bad:?}");
        }
        assert!(validate_model("gemini-3.8-flash-high").is_ok());
        assert!(validate_model("fixture-new-model").is_ok());
        assert!(variant("gemini-4-neon", "unlimited").is_err());
        assert!(variant(&"a".repeat(128), "low").is_err());
    }

    #[test]
    fn level_is_replaced_once_and_only_at_the_end() {
        for level in EFFORTS {
            let id = variant("future-high-model-medium", level).unwrap();
            assert_eq!(id, format!("future-high-model-{level}"));
            assert_eq!(effort(&id), Some(*level));
            assert_eq!(variant(&id, level).unwrap(), id);
        }
        assert_eq!(effort("fixed-budget"), None);
    }
}
