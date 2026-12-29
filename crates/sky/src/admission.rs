// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Shared rules for admitting a task before a worker is started.
//! Callers own discovery, snapshot I/O and any transport-specific restrictions.
mod command;
mod paths;
use crate::json::JsonValue;
use crate::sealed::{Budgets, Draft, DraftContext, Policy, PolicyRow, Requirement};
pub use command::parse_command;
pub use paths::{excluded_component, is_media_file, validate_input};
use std::path::Path;

pub const MAX_WRITABLE: usize = 64;
pub const MAX_CHECKS: usize = 16;
pub const MAX_TASK_CHARS: usize = 1000;

pub const MIN_RUN_DISK_BYTES: u64 = 5 * 1024 * 1024 * 1024;

pub fn validate_check_count(count: usize) -> Result<(), String> {
    if !(1..=MAX_CHECKS).contains(&count) {
        return Err(format!(
            "Declare 1-{MAX_CHECKS} acceptance checks; received {count}."
        ));
    }
    Ok(())
}

pub fn validate_writable_count(count: usize) -> Result<(), String> {
    if !(1..=MAX_WRITABLE).contains(&count) {
        return Err(format!(
            "Declare 1-{MAX_WRITABLE} distinct writable paths across --write and --create; received {count}."
        ));
    }
    Ok(())
}

pub fn check_error(index: usize, error: String) -> String {
    format!("Invalid acceptance check {}: {error}", index + 1)
}

pub fn validate_scope_path(path: &str, option: &str) -> Result<(), String> {
    validate_input(path, false).map_err(|error| format!("Invalid {option} path {path:?}: {error}"))
}

pub fn missing_write_path(path: &str) -> String {
    format!(
        "--write path {path:?} must already exist and be selected as an input; add it to the selected inputs or choose an existing selected file."
    )
}

pub fn available_space(path: &Path) -> Result<u64, String> {
    #[cfg(unix)]
    {
        let stats = rustix::fs::statfs(path).map_err(|_| "cannot measure volume".to_string())?;
        #[cfg(target_os = "macos")]
        let unit = stats.f_bsize as u64;
        #[cfg(not(target_os = "macos"))]
        let unit = stats.f_frsize as u64;
        Ok(stats.f_bavail.saturating_mul(unit))
    }
    #[cfg(windows)]
    {
        crate::winffi::available_space(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err("cannot measure volume on this platform".into())
    }
}

pub fn valid_task(task: &str) -> bool {
    !task.trim().is_empty() && task.chars().count() <= MAX_TASK_CHARS && !task.contains('\0')
}

pub const VERIFY_CANDIDATE: &str = "When the full candidate is ready, call code_verify with complete=true. \
It runs all declared checks. If a check fails, use its diagnostic to repair the candidate in this \
session and verify again.";

pub struct Documents {
    pub draft: Draft,
    pub policy: Policy,
    pub check_ids: Vec<String>,
}

pub fn budgets(context_chars: u64) -> Budgets {
    Budgets {
        model_calls: 32,
        tool_calls: 96,
        seconds: 600,
        context_chars,
    }
}

/// Both transports build the same operator policy and worker draft.
/// File-backed tasks may use a different model goal and requirement source.
pub struct TaskSpec<'a> {
    pub files: &'a [String],
    pub writable: &'a [String],
    pub commands: &'a [Vec<String>],
    pub timeout: u64,
    pub requirement: &'a str,
    pub requirement_source: &'a str,
    pub goal: &'a str,
    pub context_bytes: u64,
}

impl TaskSpec<'_> {
    pub fn build(self) -> Result<Documents, String> {
        let Self {
            files,
            writable,
            commands,
            timeout,
            requirement,
            requirement_source,
            goal,
            context_bytes: context_chars,
        } = self;
        if !(1..=crate::sealed::MAX_CONTEXT_BUDGET).contains(&context_chars) {
            return Err(format!(
                "--max-context-bytes must be in 1..{}",
                crate::sealed::MAX_CONTEXT_BUDGET
            ));
        }
        validate_check_count(commands.len())?;
        if !(1..=120).contains(&timeout) {
            return Err("--check-timeout must be between 1 and 120 seconds".into());
        }
        if requirement.trim().is_empty() || requirement.chars().count() > MAX_TASK_CHARS {
            return Err("Requirement must contain 1-1000 characters".into());
        }
        if goal.trim().is_empty() || goal.chars().count() > 4000 {
            return Err("Goal must contain 1-4000 characters".into());
        }

        let mut check_ids = Vec::with_capacity(commands.len());
        let mut command_ids = Vec::with_capacity(commands.len());
        let mut rows = Vec::with_capacity(commands.len());
        let mut command_rows = Vec::with_capacity(commands.len());
        for (index, argv) in commands.iter().enumerate() {
            let id = if commands.len() == 1 {
                "acceptance".to_owned()
            } else {
                format!("check{}", index + 1)
            };
            let run_id = format!("run_{id}");
            let row = |id: &str| PolicyRow {
                id: id.to_owned(),
                argv: argv.clone(),
                cwd: ".".to_owned(),
                timeout,
            };
            rows.push(row(&id));
            command_rows.push(row(&run_id));
            check_ids.push(id);
            command_ids.push(run_id);
        }
        let budget = budgets(context_chars);
        let draft = Draft {
            schema_version: 2,
            task_id: "beta-project".to_string(),
            goal: goal.to_string(),
            inputs: files.to_vec(),
            write_scope: writable.to_vec(),
            checks: check_ids.clone(),
            commands: command_ids,
            context: DraftContext {
                summary: "Read selected project files; do not preload source.".to_string(),
            },
            requirements: vec![Requirement {
                text: requirement.to_string(),
                source: requirement_source.to_string(),
                checks: check_ids.clone(),
            }],
            budgets: budget.clone(),
            raw_json: JsonValue::Null,
        };
        let policy = Policy {
            read: files.to_vec(),
            write: writable.to_vec(),
            checks: rows,
            commands: command_rows,
            budgets: budget,
            raw_json: JsonValue::Null,
        };
        Ok(Documents {
            draft,
            policy,
            check_ids,
        })
    }
}

pub fn inline_goal(task: &str) -> String {
    format!(
        "{task}\nRead selected files yourself. Only edit within the sealed writable scope. {VERIFY_CANDIDATE}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contract_pairs_commands_and_checks_in_input_order() {
        let commands = [
            parse_command("python -I -c 'print(1)'").unwrap(),
            parse_command("cargo test").unwrap(),
        ];
        let docs = TaskSpec {
            files: &[],
            writable: &[],
            commands: &commands,
            timeout: 42,
            requirement: "Check",
            requirement_source: "user",
            goal: &inline_goal("Check"),
            context_bytes: 2048,
        }
        .build()
        .unwrap();
        assert_eq!(docs.check_ids, ["check1", "check2"]);
        assert_eq!(docs.draft.budgets.context_chars, 2048);
        for (i, argv) in commands.iter().enumerate() {
            let check = &docs.policy.checks[i];
            let run = &docs.policy.commands[i];
            assert_eq!(run.id, format!("run_{}", check.id));
            assert_eq!(docs.draft.commands[i], run.id);
            assert_eq!(docs.draft.checks[i], check.id);
            assert_eq!(&check.argv, argv);
            assert_eq!(check.argv, run.argv);
            assert_eq!((check.timeout, run.timeout), (42, 42));
        }
    }

    #[test]
    fn invalid_check_count_reports_received_count_and_allowed_range() {
        let empty: Vec<Vec<String>> = Vec::new();
        let error = TaskSpec {
            files: &[],
            writable: &[],
            commands: &empty,
            timeout: 10,
            requirement: "Check",
            requirement_source: "user",
            goal: "Check",
            context_bytes: 1024,
        }
        .build()
        .err()
        .expect("invalid check count should be rejected");
        assert!(error.contains("1-16"));
        assert!(error.contains("received 0"));
    }

    #[test]
    fn build_exception_applies_to_directory_only() {
        assert!(validate_input("build/rules", true).is_ok());
        assert!(validate_input("build", true).is_err());
        assert!(validate_input("build/rules", false).is_err());
        assert!(validate_input("build/../rules", true).is_err());
    }
}
