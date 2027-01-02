//! Operator-facing verification that a built check image actually contains the
//! tools a project's acceptance commands need, before any worker model is called.
//!
//! `prepare-image` builds an image; nothing there knows about `policy.checks`,
//! because a policy belongs to a project and is created separately. A run then
//! discovers a missing tool only after the model has already burned its budget
//! (`CHECK_EXECUTABLE_MISSING`). This command closes that gap explicitly.
//!
//! It never runs the acceptance commands themselves. It resolves each declared
//! executable inside one restricted container, which is exactly what the runtime
//! preflight does, so a passing result here matches what a run will observe.

use super::{Opts, util};
use sky::command::CommandPaths;
use sky::container_engine::image_digest;
use sky::json::JsonValue;
use sky::sealed::PolicyRow;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Default per-command ceiling for the probe container.
const PROBE_TIMEOUT_SECONDS: u64 = 30;

fn success_hint() -> &'static str {
    "The image provides every declared check executable. Only top-level executables are resolved. For a compiler invoked by tests, add a separate --check 'c++ --version' probe."
}

fn missing_tool_hint(tool: &str) -> String {
    if tool == "rg" {
        "Add ripgrep to the check image. For simple searches, verify that grep is installed and provides equivalent coverage before changing the check.".to_owned()
    } else {
        format!(
            "Add '{tool}' to the check image, keep the required checks unchanged, and rerun verify-image with the original --check commands."
        )
    }
}

/// Builds policy rows from operator-supplied command strings.
fn rows_from_commands(commands: &[String]) -> Result<Vec<PolicyRow>, String> {
    if commands.is_empty() {
        return Err("Supply at least one --check command".into());
    }
    let mut rows = Vec::with_capacity(commands.len());
    for (index, command) in commands.iter().enumerate() {
        let argv = super::selection::parse_command(command)?;
        rows.push(PolicyRow {
            id: format!("check{}", index + 1),
            argv,
            cwd: ".".into(),
            timeout: PROBE_TIMEOUT_SECONDS,
        });
    }
    Ok(rows)
}

/// Resolves the engine marker for the image under test and rewrites it into a
/// temporary profile that pins `image`.
///
/// `missing_check_executable` reads `<profile>/image_id`, so the probe needs a
/// profile file pointing at the image we are verifying rather than at whatever
/// the installation currently has configured.
fn staged_profile(base: &Path, image: &str, scratch: &Path) -> Result<PathBuf, String> {
    let source = base.join("runtime/engine.json");
    let text = sky::contract::read_control_file(&source)?;
    let doc: JsonValue =
        sky::json::parse_control(&text).map_err(|_| "Invalid engine configuration")?;
    if !matches!(doc, JsonValue::Object(_)) {
        return Err("Invalid engine configuration".into());
    }

    // Accept either a full image id (`sha256:...`) or a reference, mirroring
    // `prepare-image`, so an operator can verify the image they just built by
    // tag without copying its digest by hand.
    if image.starts_with("sha256:") && image_digest(image).is_none() {
        return Err("Invalid --image digest".into());
    }
    let cli = sky::container_engine::Engine::load(&doc)?;
    let inspected = super::image::inspect(&cli, image)?;
    let observed = super::image::inspected_digest(&inspected)?;
    if image
        .strip_prefix("sha256:")
        .is_some_and(|requested| requested != observed)
    {
        return Err("Pinned image does not match the installed image".into());
    }
    let pinned = format!("sha256:{observed}");

    let mut next: Vec<(String, JsonValue)> = Vec::new();
    let mut replaced = false;
    if let JsonValue::Object(fields) = &doc {
        for (key, value) in fields.iter() {
            if key == "image_id" {
                next.push((key.clone(), JsonValue::String(pinned.clone())));
                replaced = true;
            } else if key == "image" {
                next.push((key.clone(), JsonValue::String(image.to_string())));
            } else {
                next.push((key.clone(), value.clone()));
            }
        }
    }
    if !replaced {
        next.push(("image_id".into(), JsonValue::String(pinned)));
    }

    let path = scratch.join("engine-verify.json");
    util::save_json(&path, &JsonValue::Object(next))?;
    Ok(path)
}

pub fn verify(base: &Path, opts: &Opts) -> Result<i32, String> {
    let image = opts.one("image").ok_or("Supply --image TAG or sha256:ID")?;
    let commands = opts.all("check");
    let rows = rows_from_commands(&commands)?;

    let scratch = base
        .join("runs")
        .join(format!("verify-{}", super::unique_id()));
    util::ensure_dir(&scratch, 0o700)?;
    let result = verify_inner(base, opts, image, &rows, &scratch);
    // The probe directory is disposable evidence; a failed verification keeps
    // nothing useful, and a passing one is summarised on stdout.
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn verify_inner(
    base: &Path,
    _opts: &Opts,
    image: &str,
    rows: &[PolicyRow],
    scratch: &Path,
) -> Result<i32, String> {
    // A profile is needed to resolve the container CLI and its endpoint.
    let profile = staged_profile(base, image, scratch)?;
    let workspace = scratch.join("work");
    util::ensure_dir(&workspace, 0o700)?;
    let paths = CommandPaths {
        workspace,
        scratch: scratch.to_path_buf(),
        extra_read: Vec::new(),
    };
    let cancel = AtomicBool::new(false);
    let deadline = sky::model_client::Deadline::At(
        std::time::Instant::now() + std::time::Duration::from_secs(PROBE_TIMEOUT_SECONDS * 4),
    );

    // `missing_check_executable` returns the first row whose argv[0] the image
    // does not provide, which is the same answer a real run would surface.
    let missing =
        sky::container_engine::missing_check_executable(rows, &paths, &cancel, deadline, &profile)?;

    let builtins: Vec<_> = rows
        .iter()
        .filter(|row| sky::builtin_check::supported(&row.argv))
        .collect();
    let mut report = JsonValue::Object(vec![
        ("ok".into(), JsonValue::Bool(missing.is_none())),
        ("image".into(), JsonValue::String(image.to_string())),
        (
            "checked".into(),
            JsonValue::Number((rows.len() - builtins.len()).to_string()),
        ),
    ]);

    if !builtins.is_empty() {
        util::set_field(
            &mut report,
            "built_in_checks",
            JsonValue::Array(
                builtins
                    .iter()
                    .map(|row| JsonValue::String(row.id.clone()))
                    .collect(),
            ),
        );
    }
    match missing {
        None => {
            util::set_field(
                &mut report,
                "executables",
                JsonValue::Array(
                    rows.iter()
                        .filter(|row| !sky::builtin_check::supported(&row.argv))
                        .map(|row| JsonValue::String(row.argv[0].clone()))
                        .collect(),
                ),
            );
            util::set_field(
                &mut report,
                "next_step",
                JsonValue::String(success_hint().into()),
            );
            super::print_json(&report);
            Ok(0)
        }
        Some(row) => {
            // Report every row that resolves to the same missing executable so a
            // multi-check policy is diagnosed in one pass.
            let tool = row.argv[0].clone();
            util::set_field(
                &mut report,
                "error",
                JsonValue::String(sky::checks::CHECK_EXECUTABLE_MISSING.into()),
            );
            util::set_field(
                &mut report,
                "error_code",
                JsonValue::String(sky::checks::CHECK_EXECUTABLE_MISSING.into()),
            );
            util::set_field(&mut report, "check_id", JsonValue::String(row.id.clone()));
            util::set_field(&mut report, "executable", JsonValue::String(tool.clone()));
            util::set_field(
                &mut report,
                "affected_checks",
                JsonValue::Array(
                    rows.iter()
                        .filter(|other| other.argv[0] == tool)
                        .map(|other| JsonValue::String(other.id.clone()))
                        .collect(),
                ),
            );
            let hint = missing_tool_hint(&tool);
            util::set_field(&mut report, "next_step", JsonValue::String(hint));
            super::print_json(&report);
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_policy_command_parsing_for_image_checks() {
        let row = rows_from_commands(&[r#"python -c "print(1)""#.into()]).unwrap();
        assert_eq!(row[0].argv, ["python3", "-c", "print(1)"]);
        for invalid in [
            "/usr/bin/python3 -V",
            "./gradlew test",
            "python3 'unfinished",
        ] {
            assert!(rows_from_commands(&[invalid.into()]).is_err());
        }
    }

    #[test]
    fn operator_hints_preserve_checks_and_explain_probe_scope() {
        let generic = missing_tool_hint("cmake");
        assert!(generic.contains("keep the required checks unchanged"));
        assert!(generic.contains("rerun verify-image"));
        assert!(!generic.contains("images/Dockerfile"));

        let rg = missing_tool_hint("rg");
        assert!(rg.contains("Add ripgrep"));
        assert!(rg.contains("before changing the check"));

        let success = success_hint();
        assert!(success.contains("Only top-level executables are resolved"));
        assert!(success.contains("separate --check 'c++ --version' probe"));
    }

    #[test]
    fn rejects_empty_commands() {
        assert!(rows_from_commands(&[]).is_err());
        assert!(rows_from_commands(&["".to_string()]).is_err());
        assert!(rows_from_commands(&["   ".to_string()]).is_err());
    }

    #[test]
    fn builds_one_row_per_command() {
        let rows = rows_from_commands(&["npm test".to_string(), "tsc --noEmit".to_string()])
            .expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "check1");
        assert_eq!(rows[1].argv, vec!["tsc", "--noEmit"]);
        assert_eq!(rows[0].timeout, PROBE_TIMEOUT_SECONDS);
    }
}
