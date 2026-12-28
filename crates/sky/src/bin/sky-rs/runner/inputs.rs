// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::*;

pub(super) fn parse_check_timeout(opts: &Opts) -> Result<u64, String> {
    let timeout: u64 = opts
        .one("check-timeout")
        .unwrap_or("120")
        .parse()
        .map_err(|_| "--check-timeout must be an integer")?;
    if !(1..=120).contains(&timeout) {
        return Err("--check-timeout must be in 1..120".into());
    }
    Ok(timeout)
}

pub(crate) fn parse_max_context_bytes(opts: &Opts) -> Result<u64, String> {
    let max = sky::sealed::MAX_CONTEXT_BUDGET;
    let value: u64 = match opts.one("max-context-bytes") {
        None => sky::sealed::DEFAULT_CONTEXT_BUDGET,
        Some(raw) => raw
            .parse()
            .map_err(|_| "--max-context-bytes must be an integer")?,
    };
    if !(1..=max).contains(&value) {
        return Err(format!("--max-context-bytes must be in 1..{max}"));
    }
    Ok(value)
}

const FOCUSED_EDIT_GUIDANCE: &str = "Work efficiently: locate the faulty code, read only the lines needed for the minimal edit, and batch that edit with code_verify(complete:true) in the same turn. Do not inspect unrelated files. Keep reasoning brief.";

const SCOPED_BATCH_GUIDANCE: &str =
    "Batch the final edit or write with code_verify(complete:true) in the same turn.";

pub(super) fn append_edit_limits(goal: &mut String, limit: Option<usize>) {
    let Some(limit) = limit else {
        return;
    };
    goal.push_str(&format!(
        "\nChange at most {limit} file{} in write_scope; leave all other granted files unchanged.",
        if limit == 1 { "" } else { "s" }
    ));
    goal.push('\n');
    goal.push_str(FOCUSED_EDIT_GUIDANCE);
}

pub(super) fn append_scoped_batch_guidance(
    goal: &mut String,
    scoped: bool,
    writable_count: usize,
    limit: Option<usize>,
) {
    if scoped && limit.is_none() && (1..=2).contains(&writable_count) {
        goal.push('\n');
        goal.push_str(SCOPED_BATCH_GUIDANCE);
    }
}

pub(super) fn decode_task_stdin(bytes: &[u8]) -> Result<String, String> {
    if bytes.len() > 4000 {
        return Err("Task input exceeds 4000 UTF-8 bytes".into());
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| "Task input must be valid UTF-8".into())
}

fn parse_acceptance_check(check: &str) -> Result<Vec<String>, String> {
    let argv = selection::parse_command(check)?;
    if argv == ["git", "diff", "--check"] {
        return Err(
            "git diff --check requires a Git index, which Sky excludes from the check snapshot. \
             Check candidate files directly with a linter or test command."
                .into(),
        );
    }
    Ok(argv)
}

/// Expand only input-selection options from the exact policy admitted by the parent.
pub(crate) fn expand_mcp_inputs(opts: &mut Opts) -> Result<(), String> {
    let (path, sha) = match (
        opts.one("mcp-input-policy"),
        opts.one("mcp-input-policy-sha256"),
    ) {
        (None, None) => return Ok(()),
        (Some(path), Some(sha)) => (path, sha),
        _ => return Err("Missing MCP input policy or digest".into()),
    };
    let bytes = sky::contract::read_control_file(Path::new(path))?;
    if sky::sha256::hex(bytes.as_bytes()) != sha {
        return Err("MCP input policy digest mismatch".into());
    }
    let raw = util::parse_json(&bytes)?;
    raw.as_object().ok_or("Invalid MCP input policy")?;
    for (field, flag) in [
        ("scoped_inputs", "read"),
        ("include_build_files", "include-build-file"),
    ] {
        if let Some(value) = raw.get(field) {
            let names = value
                .as_array()
                .ok_or("Invalid MCP input list")?
                .iter()
                .map(|row| {
                    row.as_str()
                        .map(str::to_owned)
                        .ok_or("Invalid MCP input path")
                })
                .collect::<Result<Vec<_>, _>>()?;
            opts.values.insert(flag.into(), names);
            if field == "scoped_inputs" {
                opts.flags.insert("scoped".into());
            }
        }
    }
    if let Some(pins) = raw.get("check_inputs") {
        opts.values.insert(
            "pinned-check-inputs".into(),
            vec![sky::json::stringify(pins)],
        );
    }
    if raw.get("exclude_media").and_then(JsonValue::as_bool) == Some(true) {
        opts.flags.insert("exclude-media".into());
    }
    Ok(())
}

fn parse_pinned(text: &str, build_files: &[String]) -> Result<BTreeMap<String, String>, String> {
    let value = util::parse_json(text)?;
    let fields = value
        .as_object()
        .ok_or("Invalid pinned acceptance inputs")?;
    let mut pinned = BTreeMap::new();
    for (name, hash) in fields {
        selection::validate_input(name, build_files.contains(name))?;
        pinned.insert(
            name.clone(),
            hash.as_str()
                .ok_or("Invalid pinned acceptance inputs")?
                .to_string(),
        );
    }
    Ok(pinned)
}

fn scoped_names(
    opts: &Opts,
    reads: &[String],
    writes: &[String],
    task_file: Option<&str>,
    pinned: &BTreeMap<String, String>,
    scoped: bool,
) -> Result<Option<Vec<String>>, String> {
    let manifest = opts.one("scoped-input-manifest");
    if !scoped {
        if !reads.is_empty() || manifest.is_some() {
            return Err("--read requires --scoped".into());
        }
        return Ok(None);
    }
    let mut names: Vec<String> = reads.to_vec();
    if let Some(path) = manifest {
        let value = util::read_json(Path::new(path), 1_048_576)?;
        let rows = value.as_array().ok_or("Invalid scoped input manifest")?;
        for row in rows {
            names.push(
                row.as_str()
                    .ok_or("Invalid scoped input manifest")?
                    .to_string(),
            );
        }
    }
    if let Some(name) = task_file {
        names.push(name.to_string());
    }
    names.extend(writes.iter().cloned());
    names.extend(pinned.keys().cloned());
    names.sort();
    names.dedup();
    Ok(Some(names))
}

impl Plan {
    pub(super) fn prepare(base: &Path, opts: &Opts) -> Result<Self, String> {
        let timeout = parse_check_timeout(opts)?;
        let max_context_bytes = parse_max_context_bytes(opts)?;
        let max_changed_files = match opts.one("max-changed-files") {
            None => None,
            Some(raw) => Some(
                raw.parse::<usize>()
                    .ok()
                    .filter(|limit| (1..=64).contains(limit))
                    .ok_or("--max-changed-files must be between 1 and 64")?,
            ),
        };
        let project = PathBuf::from(opts.one("project").ok_or("--project is required")?);
        let project =
            fs::canonicalize(&project).map_err(|e| format!("--project does not resolve: {e}"))?;
        let base = fs::canonicalize(base).map_err(|e| format!("--base does not resolve: {e}"))?;
        if project == base || project.starts_with(&base) || base.starts_with(&project) {
            return Err("Project and installation must be disjoint".into());
        }
        let base_config = config::load(&base)?;
        let free_space = util::available_space(&base)?;
        if free_space < sky::admission::MIN_RUN_DISK_BYTES {
            return Err(format!(
                "Sky needs at least 5 GiB free on its installation volume ({:.2} GiB available at {})",
                free_space as f64 / 1024_f64.powi(3),
                base.display()
            ));
        }
        let config = match (opts.one("model"), opts.one("reasoning-effort")) {
            (model, Some(level)) if base_config.provider_name == "antigravity" => {
                let id = crate::antigravity::variant(model.unwrap_or(&base_config.model), level)?;
                base_config.with_model(&id)?
            }
            (_, Some(_)) => {
                return Err("run --reasoning-effort requires --provider antigravity".into());
            }
            (Some(model), None) => base_config.with_model(model)?,
            (None, None) => base_config,
        };
        let engine = engine::for_provider(&base, opts.one("engine"), &config.provider_name)?;
        let (oci_profile, check_image) = if matches!(engine, Engine::Docker | Engine::Podman) {
            let profile = engine::resolve_oci_profile(&base, &project)?;
            let image_id = engine::profile_image_id(&profile);
            (profile, image_id)
        } else {
            (base.join("runtime/engine.json"), None)
        };

        if config.provider_name == "antigravity"
            && (!opts.flag("scoped")
                || opts.flag("apply")
                || opts.flag("stdio")
                || opts.one("parent-feedback-control").is_some()
                || (engine == Engine::Host && !cfg!(windows)))
        {
            return Err(
                "Antigravity requires --scoped, isolated checks and candidate-only delivery".into(),
            );
        }
        let task_file = opts.one("task-file");
        let task_stdin = if opts.flag("task-stdin") {
            use std::io::Read;
            if task_file.is_some() || opts.one("task").is_some() || opts.flag("stdio") {
                return Err("Conflicting task input modes".into());
            }
            let mut bytes = Vec::new();
            std::io::stdin()
                .take(4001)
                .read_to_end(&mut bytes)
                .map_err(|_| "Cannot read task input")?;
            Some(decode_task_stdin(&bytes)?)
        } else {
            None
        };
        let task = task_stdin
            .as_deref()
            .or_else(|| opts.one("task"))
            .map(|text| text.strip_prefix('\u{feff}').unwrap_or(text));
        if task.is_some() == task_file.is_some() {
            return Err("Use exactly one of --task or --task-file".into());
        }
        if opts.flag("stdio") && (config.chatgpt || config.base_url.starts_with("https://")) {
            return Err("Provider installations use their own authenticated transport".into());
        }

        let writes = opts.all("write");
        let creates = opts.all("create");
        let checks = opts.all("check");
        if checks.is_empty() {
            return Err("--check is required".into());
        }
        sky::admission::validate_check_count(checks.len())?;
        let build_files = opts.all("include-build-file");
        let pinned = parse_pinned(
            opts.one("pinned-check-inputs").unwrap_or("{}"),
            &build_files,
        )?;
        let scoped = opts.flag("scoped");
        let mut reads = opts.all("read");
        let private = opts.all("check-input");
        if !private.is_empty() && config.provider_name != "antigravity" {
            return Err("run --check-input requires --provider antigravity".into());
        }
        let check_only: BTreeSet<_> = pinned
            .keys()
            .cloned()
            .chain(private.iter().cloned())
            .collect();
        reads.extend(private);
        let input_names = scoped_names(opts, &reads, &writes, task_file, &pinned, scoped)?;
        let mut selection = selection::select_for_task(
            &project,
            input_names.as_deref(),
            &writes,
            opts.flag("exclude-media"),
            &build_files,
        )?;
        selection.track_work_inputs = opts.one("workspace-report").is_some();
        let scope = selection::validate_scope(&project, &selection, &writes, &creates, scoped)?;

        let commands: Vec<Vec<String>> = checks
            .iter()
            .enumerate()
            .map(|(index, check)| {
                parse_acceptance_check(check)
                    .map_err(|error| sky::admission::check_error(index, error))
            })
            .collect::<Result<_, _>>()?;
        if engine == Engine::Host {
            // Windows can check a candidate without running any user command.
            if config.provider_name == "antigravity"
                && (commands.is_empty()
                    || commands
                        .iter()
                        .any(|args| !sky::builtin_check::supported(args)))
            {
                return Err("Antigravity host checks require sky-file-check".into());
            }
            for argv in &commands {
                host_check_supported(argv)?;
            }
        }

        let (mut goal, task_text) = match task_file {
            Some(name) => {
                let text = contract::task_file_text(name, &selection, &scope.writable)?;
                let mut goal = format!(
                    "Implement the supplied task specification from {} within the sealed writable scope. {}",
                    s(name),
                    contract::VERIFY_CANDIDATE
                );
                if let Some(report) = opts.one("workspace-report") {
                    goal.push_str(&format!(
                        " Deliver the answer as UTF-8 Markdown at {report}."
                    ));
                }
                (goal, text)
            }
            None => {
                let task = task.unwrap();
                selection::validate_task(task)?;
                (contract::inline_goal(task), task)
            }
        };
        append_edit_limits(&mut goal, max_changed_files);
        append_scoped_batch_guidance(&mut goal, scoped, scope.writable.len(), max_changed_files);
        if config.provider_name == "antigravity"
            && check_only
                .iter()
                .any(|name| scope.writable.contains(name) || task_file == Some(name.as_str()))
        {
            return Err("Check-only inputs cannot be writable or used as the task".into());
        }
        let baselines = selection.baselines();
        for (name, expected) in &pinned {
            if scope.writable.contains(name) || baselines.get(name) != Some(expected) {
                return Err("Pinned acceptance inputs changed before snapshot".into());
            }
        }

        let task_text = task_text.to_owned();
        // A snapshot can include check-only inputs and a task file. Neither
        // is a source grant for an optional provider prefix.
        let prefix_read = if scoped && config.api_key_env != "SKY_PREFIX_READ" {
            std::env::var("SKY_PREFIX_READ").ok().filter(|path| {
                selection.files.contains_key(path)
                    && !check_only.contains(path)
                    && Some(path.as_str()) != task_file
            })
        } else {
            None
        };
        Ok(Self {
            base,
            project,
            engine,
            oci_profile,
            check_image,
            config,
            commands,
            selection,
            scope,
            baselines,
            check_only,
            prefix_read,
            task_text,
            goal,
            timeout,
            max_context_bytes,
            max_changed_files,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::parse_acceptance_check;

    #[test]
    fn repository_diff_check_reports_missing_index() {
        let error = parse_acceptance_check("git diff '--check'").unwrap_err();
        assert!(error.contains("Sky excludes from the check snapshot"));
        assert!(error.contains("linter"));
        assert!(!error.contains("--no-index"));
        assert!(parse_acceptance_check("git diff --no-index --check -- before after").is_ok());
        assert!(parse_acceptance_check("python3 -m py_compile app.py").is_ok());
    }
}
