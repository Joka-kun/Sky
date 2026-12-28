// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Validate the current project before reserving any persistent job budget.
use super::Policy;
use crate::admission::{
    self, MAX_WRITABLE as MAX_WRITABLE_PATHS, MIN_RUN_DISK_BYTES, available_space,
    excluded_component as excluded_project_component, is_media_file as media_file,
    parse_command as parse_check_command, validate_input as validate_project_path,
};
use crate::json::JsonValue;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

// ---- Project preflight. This mirrors the admission performed by beta/agent.py
// before REQUEST.json is published; no failed admission may spend max_jobs.

const SELECT_MAX_FILE: u64 = crate::candidate_delivery::MAX_FILE;
const SELECT_MAX_TOTAL: u64 = crate::candidate_delivery::MAX_TOTAL;
const SELECT_MAX_FILES: usize = crate::candidate_delivery::MAX_FILES;

fn walk_project_files(
    project: &Path,
    relative: &str,
    out: &mut Vec<String>,
    depth: usize,
    exclude_media: bool,
) -> Result<(), String> {
    if depth > 64 {
        return Err("Project directory nesting exceeds 64 levels".into());
    }
    let dir = if relative.is_empty() {
        project.to_path_buf()
    } else {
        project.join(relative)
    };
    for entry in fs::read_dir(&dir).map_err(|e| format!("cannot list '{}': {e}", dir.display()))? {
        let entry = entry.map_err(|e| format!("cannot list '{}': {e}", dir.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| format!("non-UTF-8 path under '{}'", dir.display()))?;
        if excluded_project_component(&name) {
            continue;
        }
        let child_rel = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        validate_project_path(&child_rel, false)?;
        let meta = fs::symlink_metadata(dir.join(&name))
            .map_err(|e| format!("cannot inspect '{child_rel}': {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("Symlink path forbidden: {child_rel}"));
        }
        if meta.is_dir() {
            walk_project_files(project, &child_rel, out, depth + 1, exclude_media)?;
        } else if meta.is_file() {
            if !(exclude_media && media_file(&name)) {
                out.push(child_rel);
                if out.len() > SELECT_MAX_FILES {
                    return Err("Repository snapshot file-count limit exceeded".into());
                }
            }
        } else {
            return Err(format!(
                "Only ordinary project files are supported: {child_rel}"
            ));
        }
    }
    Ok(())
}

fn select_policy_files(policy: &Policy) -> Result<(BTreeMap<String, String>, bool), String> {
    let project = Path::new(&policy.project);
    let exclude_media = policy.raw.get("exclude_media").and_then(JsonValue::as_bool) == Some(true);
    let scoped_names = match policy.raw.get("scoped_inputs") {
        Some(value) => Some(
            value
                .as_array()
                .ok_or("Invalid scoped input policy")?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .ok_or("Invalid scoped input policy".into())
                })
                .collect::<Result<Vec<String>, String>>()?,
        ),
        None => None,
    };
    if exclude_media && scoped_names.is_some() {
        return Err("--exclude-media conflicts with --scoped".into());
    }
    let mut build = match policy.raw.get("include_build_files") {
        Some(value) => value
            .as_array()
            .ok_or("Invalid exact build input policy")?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or("Invalid exact build input policy".into())
            })
            .collect::<Result<Vec<String>, String>>()?,
        None => Vec::new(),
    };
    build.sort();
    build.dedup();
    let buildset: BTreeSet<_> = build.iter().cloned().collect();
    for name in &build {
        validate_project_path(name, true)?;
        if !name
            .rsplit_once('/')
            .is_some_and(|(parent, _)| parent.split('/').any(|s| s.eq_ignore_ascii_case("build")))
        {
            return Err("--include-build-file requires an exact path below build/".into());
        }
    }

    let mut names = Vec::new();
    if let Some(input_names) = &scoped_names {
        let mut seen = BTreeSet::new();
        for name in input_names {
            validate_project_path(name, buildset.contains(name))?;
            if !seen.insert(name.clone()) {
                continue;
            }
            let meta = fs::symlink_metadata(project.join(name))
                .map_err(|_| format!("Scoped input file is missing: {name}"))?;
            if meta.file_type().is_symlink() {
                return Err(format!("Scoped input is a symlink: {name}"));
            }
            if !meta.is_file() {
                return Err(format!("Scoped input is not a regular file: {name}"));
            }
            names.push(name.clone());
        }
        names.sort();
    } else {
        walk_project_files(project, "", &mut names, 0, exclude_media)?;
    }
    names.extend(build.iter().cloned());
    names.sort();
    names.dedup();
    if names.is_empty() {
        return Err("No selected project files".into());
    }
    if names.len() > SELECT_MAX_FILES {
        return Err(format!(
            "Repository snapshot file-count limit exceeded: at least {} selected files (limit: {}).",
            names.len(),
            SELECT_MAX_FILES
        ));
    }

    let root = crate::native_fs::Root::open(project)?;
    let mut files = BTreeMap::new();
    let mut folded = BTreeSet::new();
    let mut total = 0u64;
    for name in names {
        let meta = fs::symlink_metadata(project.join(&name))
            .map_err(|_| format!("cannot inspect scoped input '{name}'"))?;
        if meta.len() > SELECT_MAX_FILE {
            return Err(format!(
                "Repository snapshot per-file limit exceeded: {name:?} is {} bytes (limit: {} bytes).",
                meta.len(),
                SELECT_MAX_FILE
            ));
        }
        let fold = crate::contract::security_name_fold(&name);
        if !folded.insert(fold) {
            return Err("Case-colliding project paths".into());
        }
        let snapshot = root
            .read(&name, SELECT_MAX_FILE as usize)?
            .ok_or_else(|| format!("Selected file disappeared: {name}"))?;
        if snapshot.mode & 0o7000 != 0 {
            return Err(format!("Special mode on selected file: {name}"));
        }
        total = total.saturating_add(snapshot.bytes.len() as u64);
        if total > SELECT_MAX_TOTAL {
            return Err(format!(
                "Repository snapshot total-size limit exceeded: at least {total} bytes (limit: {} bytes).",
                SELECT_MAX_TOTAL
            ));
        }
        files.insert(name, snapshot.sha256);
    }
    Ok((files, scoped_names.is_some()))
}

fn validate_scope_path(path: &str, option: &str) -> Result<(), String> {
    validate_project_path(path, false)
        .map_err(|error| format!("Invalid {option} path {path:?}: {error}"))
}

fn parse_checks(checks: &[String]) -> Result<Vec<Vec<String>>, String> {
    checks
        .iter()
        .enumerate()
        .map(|(index, check)| {
            parse_check_command(check)
                .map_err(|error| format!("Invalid acceptance check {}: {error}", index + 1))
        })
        .collect()
}

fn validate_job_scope(
    policy: &Policy,
    files: &BTreeMap<String, String>,
    scoped: bool,
) -> Result<Vec<String>, String> {
    let project = Path::new(&policy.project);
    let mut writes = BTreeSet::new();
    for path in &policy.write {
        validate_scope_path(path, "--write")?;
        if !files.contains_key(path) {
            return Err(format!(
                "--write path {path:?} must already exist and be selected as an input; add it to the selected inputs or choose an existing selected file."
            ));
        }
        writes.insert(path.clone());
    }
    let mut creates = BTreeSet::new();
    let mut occupied: BTreeSet<String> = files
        .keys()
        .map(|name| crate::contract::security_name_fold(name))
        .collect();
    let input_dirs: BTreeSet<PathBuf> = if scoped {
        crate::candidate_delivery::input_directories(project, files.keys())
    } else {
        BTreeSet::new()
    };
    for path in &policy.create {
        validate_scope_path(path, "--create")?;
        let fold = crate::contract::security_name_fold(path);
        if occupied.contains(&fold) {
            return Err(format!("Create paths must be absent: {path}"));
        }
        let target = project.join(path);
        if fs::symlink_metadata(&target).is_ok() {
            return Err(format!("Create paths must be absent: {path}"));
        }
        let parent = target
            .parent()
            .ok_or_else(|| format!("Invalid create path: {path}"))?;
        let meta = fs::symlink_metadata(parent)
            .map_err(|_| format!("Create path parent must exist: {path}"))?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(format!(
                "Create path parent must be a real directory: {path}"
            ));
        }
        if scoped && !input_dirs.contains(parent) {
            return Err(format!(
                "Select an input under the create path parent directory: {path}"
            ));
        }
        occupied.insert(fold);
        creates.insert(path.clone());
    }
    if writes.is_empty() && creates.is_empty() || writes.len() + creates.len() > MAX_WRITABLE_PATHS
    {
        return Err(format!(
            "Declare 1-{MAX_WRITABLE_PATHS} distinct writable paths across --write and --create; received {}.",
            writes.len() + creates.len()
        ));
    }
    if writes.iter().any(|w| creates.contains(w)) {
        return Err("A path cannot be both --write and --create".into());
    }
    let mut writable: Vec<String> = writes.iter().chain(creates.iter()).cloned().collect();
    writable.sort();
    Ok(writable)
}

pub(super) fn preflight_job(policy: &Policy, task: &str) -> Result<(), String> {
    let installation = Path::new(&policy.installation);
    if available_space(installation)? < MIN_RUN_DISK_BYTES {
        return Err("At least 5 GiB must be available on the installation volume".into());
    }
    let (files, scoped) = select_policy_files(policy)?;
    let writable = validate_job_scope(policy, &files, scoped)?;
    let commands = parse_checks(&policy.checks)?;
    if policy.engine == "host" {
        for argv in &commands {
            crate::command::host_check_supported(argv)?;
        }
    }
    if let Some(pins) = policy.raw.get("check_inputs") {
        for (name, expected) in pins.as_object().ok_or("Invalid policy.check_inputs")? {
            let expected = expected.as_str().ok_or("Invalid policy.check_inputs")?;
            if writable.contains(name) || files.get(name) != Some(&expected.to_string()) {
                return Err(
                    "Pinned acceptance inputs have changed; review the project configuration"
                        .into(),
                );
            }
        }
    }
    let names: Vec<String> = files.keys().cloned().collect();
    let docs = admission::TaskSpec {
        files: &names,
        writable: &writable,
        commands: &commands,
        timeout: policy.check_timeout,
        requirement: task,
        requirement_source: "user",
        goal: &admission::inline_goal(task),
        context_bytes: policy
            .max_context_bytes
            .unwrap_or(crate::sealed::DEFAULT_CONTEXT_BUDGET),
    }
    .build()?;
    crate::envelope::seal(Path::new(&policy.project), &docs.draft, &docs.policy)
        .map_err(|e| format!("Contract rejected during preflight: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_check_error_identifies_check_number() {
        let error = parse_checks(&["cargo test".into(), "   ".into()]).unwrap_err();
        assert!(error.starts_with("Invalid acceptance check 2:"), "{error}");
    }

    #[test]
    fn invalid_scope_path_error_identifies_option_and_path() {
        let error = validate_scope_path("../outside", "--create").unwrap_err();
        assert!(error.contains("Invalid --create path \"../outside\""));
    }
}
