mod reuse;

pub(super) use reuse::record_key;

use super::{Opts, runner, selection, unique_id, util};
use std::path::{Path, PathBuf};

fn workspace_path(requested: &Path) -> Result<PathBuf, String> {
    if requested == Path::new(".") {
        return std::env::current_dir().map_err(|e| e.to_string());
    }
    let parent = requested
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()
        .map_err(|e| e.to_string())?;
    Ok(parent.join(requested.file_name().ok_or("Invalid workspace")?))
}

pub fn run(base: &Path, opts: &Opts) -> Result<i32, String> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .ok_or("No home directory")?;
    let requested = opts
        .one("workspace")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("Sky"));
    let project = workspace_path(&requested)?;
    let base = base.canonicalize().map_err(|e| e.to_string())?;
    if project == home || project.starts_with(&base) || base.starts_with(&project) {
        return Err("Choose a dedicated workspace outside the installation".into());
    }
    let inputs = project.join("Inputs");
    for dir in [&project, &inputs] {
        if dir.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
            return Err("Workspace directories must not be links".into());
        }
    }
    if opts.flag("prepare") && opts.flag("reuse") {
        return Err("Choose one of --prepare and --reuse".into());
    }
    if opts.flag("prepare") {
        util::ensure_dir(&project, 0o700)?;
        util::ensure_dir(&inputs, 0o700)?;
        super::print_json(&util::obj(vec![
            ("workspace", util::s(project.display().to_string())),
            ("inputs", util::s(inputs.display().to_string())),
            (
                "task",
                util::s(project.join("TASK.md").display().to_string()),
            ),
        ]));
        return Ok(0);
    }
    if opts.flag("reuse") {
        return reuse::lookup(&base, &project, opts);
    }
    let mut run = Opts::default();
    if let Ok(stamp) = reuse::environment(&base, &project) {
        run.values.insert("work-environment".into(), vec![stamp]);
    }
    run.flags.insert("scoped".into());
    if !cfg!(windows) {
        run.flags.insert("apply".into());
    }
    let report = format!("Result-{}.md", unique_id());
    let check = format!("sky-file-check markdown {report}");
    for (key, value) in [
        ("project", project.to_str().ok_or("Non-Unicode workspace")?),
        ("task-file", "TASK.md"),
        ("create", &report),
        ("check", &check),
        ("check-timeout", "30"),
        ("workspace-report", &report),
    ] {
        run.values.insert(key.into(), vec![value.to_owned()]);
    }
    if let Some(engine) = opts.one("engine") {
        run.values.insert("engine".into(), vec![engine.to_owned()]);
    }
    if let Some(model) = opts.one("model") {
        run.values.insert("model".into(), vec![model.to_owned()]);
    }
    run.values.insert("read".into(), input_names(&project)?);
    runner::run(&base, &run).map(|(_, code)| code)
}

pub(super) fn input_names(project: &Path) -> Result<Vec<String>, String> {
    let inputs = project.join("Inputs");
    util::reject_symlink_components(&inputs)?;
    let mut names = Vec::new();
    selection::walk(&inputs, "", &mut names, 0)?;
    Ok(names
        .into_iter()
        .map(|name| format!("Inputs/{name}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_directory_is_a_valid_workspace_path() {
        let cwd = std::env::current_dir().unwrap();
        for name in [".", "./", "./."] {
            assert_eq!(workspace_path(Path::new(name)).unwrap(), cwd);
        }
        assert!(workspace_path(Path::new("")).is_err());
    }

    #[test]
    fn bare_and_dot_relative_workspaces_resolve_identically() {
        let expected = std::env::current_dir()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join("workspace");
        for name in ["workspace", "./workspace"] {
            assert_eq!(workspace_path(Path::new(name)).unwrap(), expected);
        }
    }
}
