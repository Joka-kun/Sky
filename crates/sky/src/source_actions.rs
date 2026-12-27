// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0
use crate::apply_plan::{Plan, Row};
use crate::cancel_marker::CancelMarker;
use crate::file_state::MAX_CAPTURE_PER_FILE;
use crate::native_fs::{FileSnapshot, Root};
use crate::workspace::Prepared;
#[derive(Debug)]
pub(crate) struct Outcome {
    status: String,
    rollback: String,
    error: Option<String>,
    applied_paths: Vec<String>,
    compensated_paths: Vec<String>,
    indeterminate_paths: Vec<String>,
}
impl Outcome {
    pub(crate) fn status(&self) -> &str {
        &self.status
    }
    pub(crate) fn rollback(&self) -> &str {
        &self.rollback
    }
    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub(crate) fn applied_paths(&self) -> &[String] {
        &self.applied_paths
    }
    pub(crate) fn compensated_paths(&self) -> &[String] {
        &self.compensated_paths
    }
    pub(crate) fn indeterminate_paths(&self) -> &[String] {
        &self.indeterminate_paths
    }
}
fn apply_row(
    source: &Root,
    row: &Row,
    _metadata: Option<&crate::source_metadata::SourceMetadata>,
) -> Result<Option<FileSnapshot>, String> {
    match (row.before(), row.after()) {
        (None, Some(after)) => {
            let snap = source.create(row.path(), &after.bytes, after.mode & 0o7777)?;
            Ok(Some(snap))
        }
        (Some(before), Some(after)) => {
            let snap = source.replace_captured(row.path(), before, &after.bytes)?;
            Ok(Some(snap))
        }
        (Some(before), None) => {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            source
                .remove_with_metadata(
                    row.path(),
                    before,
                    _metadata.ok_or("Missing source metadata for deletion")?,
                )
                .map_err(|error| error.message)?;
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            source.remove_captured(row.path(), before)?;
            Ok(None)
        }
        (None, None) => Err(format!(
            "row for '{}' has neither before nor after",
            row.path()
        )),
    }
}
enum AppliedAction {
    Created {
        path: String,
        after: FileSnapshot,
    },
    Replaced {
        path: String,
        before: FileSnapshot,
        after: FileSnapshot,
    },
    Deleted {
        path: String,
        before: FileSnapshot,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        attrs: crate::source_metadata::SourceMetadata,
    },
}
impl AppliedAction {
    fn path(&self) -> &str {
        match self {
            Self::Created { path, .. } => path,
            Self::Replaced { path, .. } => path,
            Self::Deleted { path, .. } => path,
        }
    }
}

pub(crate) struct ApplyWindow<'a> {
    pub(crate) cancel: &'a std::sync::atomic::AtomicBool,
    pub(crate) marker: Option<&'a CancelMarker>,
    pub(crate) deadline: crate::model_client::Deadline,
}

impl ApplyWindow<'_> {
    pub(crate) fn check(&self) -> Result<(), String> {
        if self.marker.is_some_and(CancelMarker::cancelled)
            || self.cancel.load(std::sync::atomic::Ordering::Acquire)
        {
            return Err("CANCELLED".into());
        }
        if std::time::Instant::now() >= self.deadline {
            return Err("DEADLINE_EXCEEDED".into());
        }
        Ok(())
    }
}

pub(crate) fn execute(
    producer: &mut Prepared,
    plan: &mut Plan,
    mut window: Option<ApplyWindow<'_>>,
) -> Result<Outcome, String> {
    if let Err(e) = plan.verify_current(producer) {
        return Ok(Outcome {
            status: "failed".to_string(),
            rollback: "not-needed".to_string(),
            error: Some(e),
            applied_paths: Vec::new(),
            compensated_paths: Vec::new(),
            indeterminate_paths: Vec::new(),
        });
    }
    let rows: Vec<Row> = plan.rows().to_vec();
    if rows.is_empty() {
        return Ok(Outcome {
            status: "applied".to_string(),
            rollback: "not-needed".to_string(),
            error: None,
            applied_paths: Vec::new(),
            compensated_paths: Vec::new(),
            indeterminate_paths: Vec::new(),
        });
    }
    let mut successful_actions: Vec<AppliedAction> = Vec::new();
    let mut applied_paths: Vec<String> = Vec::new();
    let mut deletion_metadata =
        std::collections::BTreeMap::<String, crate::source_metadata::SourceMetadata>::new();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    for row in &rows {
        if let (Some(before), None) = (row.before(), row.after()) {
            let source = &producer.state.source;
            match source
                .read_source_metadata(row.path(), before)
                .and_then(|metadata| {
                    source.check_delete_restore(row.path(), before.mode, &metadata)?;
                    Ok(metadata)
                }) {
                Ok(metadata) => {
                    deletion_metadata.insert(row.path().to_owned(), metadata);
                }
                Err(error) => {
                    return Ok(compensate_and_fail(
                        producer,
                        plan,
                        successful_actions,
                        None,
                        error,
                    ));
                }
            }
        }
    }
    for row in rows {
        if let Err(e) = plan.verify_current(producer) {
            return Ok(compensate_and_fail(
                producer,
                plan,
                successful_actions,
                None,
                e,
            ));
        }
        let delete_attrs = deletion_metadata.remove(row.path());
        // Source scans and deletion preflight can outlast approval. Stop only
        // before the first write. Later rows must finish or compensate together.
        if let Some(window) = window.take() {
            window.check()?;
        }
        producer.ready = false;
        let action_result = apply_row(&producer.state.source, &row, delete_attrs.as_ref());
        let own_snap = match action_result {
            Ok(snap) => snap,
            Err(e) => {
                return Ok(compensate_and_fail(
                    producer,
                    plan,
                    successful_actions,
                    Some(row),
                    e,
                ));
            }
        };
        let action = match (row.before(), &own_snap) {
            (None, Some(after)) => AppliedAction::Created {
                path: row.path().to_string(),
                after: after.clone(),
            },
            (Some(before), Some(after)) => AppliedAction::Replaced {
                path: row.path().to_string(),
                before: before.clone(),
                after: after.clone(),
            },
            (Some(before), None) => AppliedAction::Deleted {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                attrs: delete_attrs.expect("captured deletion attributes"),
                path: row.path().to_string(),
                before: before.clone(),
            },
            _ => unreachable!(),
        };
        successful_actions.push(action);
        applied_paths.push(row.path().to_string());
        if let Err(e) = plan.record(producer, row.path(), own_snap) {
            return Ok(compensate_and_fail(
                producer,
                plan,
                successful_actions,
                None,
                e,
            ));
        }
    }
    if let Err(e) = plan.verify_current(producer) {
        return Ok(compensate_and_fail(
            producer,
            plan,
            successful_actions,
            None,
            e,
        ));
    }
    Ok(Outcome {
        status: "applied".to_string(),
        rollback: "not-needed".to_string(),
        error: None,
        applied_paths,
        compensated_paths: Vec::new(),
        indeterminate_paths: Vec::new(),
    })
}
fn compensate_and_fail(
    producer: &Prepared,
    plan: &Plan,
    mut successful_actions: Vec<AppliedAction>,
    failed_row: Option<Row>,
    error_msg: String,
) -> Outcome {
    let applied_paths: Vec<String> = successful_actions
        .iter()
        .map(|action| action.path().to_string())
        .collect();
    let source = &producer.state.source;
    let mut compensated_paths = Vec::new();
    let mut indeterminate_paths = Vec::new();
    let mut has_failure = false;
    if let Some(ref row) = failed_row {
        let mut row_ok = false;
        if plan.verify_locations(producer).is_ok()
            && let Ok(current_snap) = source.read(row.path(), MAX_CAPTURE_PER_FILE)
            && &current_snap == row.before()
            && plan.verify_locations(producer).is_ok()
        {
            row_ok = true;
        }
        if !row_ok {
            indeterminate_paths.push(row.path().to_string());
            has_failure = true;
        }
    }
    let mut restored_expectations: Vec<(String, Option<FileSnapshot>)> = Vec::new();
    while let Some(act) = successful_actions.pop() {
        let path = act.path().to_string();
        if plan.verify_locations(producer).is_err() {
            indeterminate_paths.push(path);
            has_failure = true;
            continue;
        }
        let pre_undo_snap = match source.read(&path, MAX_CAPTURE_PER_FILE) {
            Ok(s) => s,
            Err(_) => {
                indeterminate_paths.push(path);
                has_failure = true;
                continue;
            }
        };
        match act {
            AppliedAction::Created { path, after } => {
                if pre_undo_snap != Some(after) {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                let remove_res = match pre_undo_snap {
                    Some(ref current_target) => source.remove_captured(&path, current_target),
                    None => Err("expected file to be present".to_string()),
                };
                if remove_res.is_err() {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                if plan.verify_locations(producer).is_err() {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                match source.read(&path, MAX_CAPTURE_PER_FILE) {
                    Ok(None) => {
                        compensated_paths.push(path.clone());
                        restored_expectations.push((path, None));
                    }
                    _ => {
                        indeterminate_paths.push(path);
                        has_failure = true;
                    }
                }
            }
            AppliedAction::Replaced {
                path,
                before,
                after,
            } => {
                if pre_undo_snap != Some(after) {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                let replace_res = match pre_undo_snap {
                    Some(ref current_target) => {
                        source.replace_captured(&path, current_target, &before.bytes)
                    }
                    None => Err("expected file to be present".to_string()),
                };
                let restored_snap = match replace_res {
                    Ok(s) => s,
                    Err(_) => {
                        indeterminate_paths.push(path);
                        has_failure = true;
                        continue;
                    }
                };
                if restored_snap.bytes != before.bytes
                    || restored_snap.sha256 != before.sha256
                    || (restored_snap.mode & 0o7777) != (before.mode & 0o7777)
                {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                if plan.verify_locations(producer).is_err() {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                compensated_paths.push(path.clone());
                restored_expectations.push((path, Some(restored_snap)));
            }
            AppliedAction::Deleted {
                path,
                before,
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                attrs,
            } => {
                if pre_undo_snap.is_some() {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let create_res = source.create_preserving_metadata(
                    &path,
                    &before.bytes,
                    before.mode & 0o7777,
                    &attrs,
                );
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                let create_res = source.create(&path, &before.bytes, before.mode & 0o7777);
                let restored_snap = match create_res {
                    Ok(s) => s,
                    Err(_) => {
                        indeterminate_paths.push(path);
                        has_failure = true;
                        continue;
                    }
                };
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if !source
                    .read_source_metadata(&path, &restored_snap)
                    .is_ok_and(|restored| attrs.matches_stage(&restored))
                {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                if restored_snap.bytes != before.bytes
                    || restored_snap.sha256 != before.sha256
                    || (restored_snap.mode & 0o7777) != (before.mode & 0o7777)
                {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                if plan.verify_locations(producer).is_err() {
                    indeterminate_paths.push(path);
                    has_failure = true;
                    continue;
                }
                compensated_paths.push(path.clone());
                restored_expectations.push((path, Some(restored_snap)));
            }
        }
    }
    if !has_failure {
        if plan.verify_locations(producer).is_err() {
            has_failure = true;
        } else {
            for (path, exp_snap) in &restored_expectations {
                match source.read(path, MAX_CAPTURE_PER_FILE) {
                    Ok(actual) => {
                        if &actual != exp_snap {
                            has_failure = true;
                            indeterminate_paths.push(path.clone());
                            break;
                        }
                    }
                    Err(_) => {
                        has_failure = true;
                        indeterminate_paths.push(path.clone());
                        break;
                    }
                }
            }
            if plan.verify_locations(producer).is_err() {
                has_failure = true;
            }
        }
    }
    let rollback = if has_failure {
        "indeterminate"
    } else if compensated_paths.is_empty() {
        "not-needed"
    } else {
        "owned-restored"
    };
    Outcome {
        status: "failed".to_string(),
        rollback: rollback.to_string(),
        error: Some(error_msg),
        applied_paths,
        compensated_paths,
        indeterminate_paths,
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use crate::{artifacts::Package, envelope, json, sealed};
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    fn check_publication(stop: Option<&str>, file_signal: bool) {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "sky-source-actions-{}-{nonce}-{}-{file_signal}",
            std::process::id(),
            stop.unwrap_or("control")
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let source = root.join("source");
        fs::DirBuilder::new().mode(0o700).create(&source).unwrap();
        fs::write(source.join("a.txt"), "keep me").unwrap();
        fs::write(source.join("b.txt"), "original").unwrap();
        let draft = sealed::parse_draft(
            r#"{
            "schema_version":2,"task_id":"apply-test","goal":"Update files.",
            "inputs":["a.txt","b.txt"],"scope":{"write":["a.txt","b.txt"]},
            "checks":["qa"],"commands":[],"context":{"summary":"Source apply test."},
            "requirements":[{"source":"user","text":"Update files.","checks":["qa"]}],
            "budgets":{"model_calls":8,"tool_calls":32,"seconds":120,"context_chars":128000}
        }"#,
        )
        .unwrap();
        let policy = sealed::parse_policy(r#"{
            "read":["a.txt","b.txt"],"write":["a.txt","b.txt"],
            "checks":[{"id":"qa","argv":["python3","-V"],"cwd":".","timeout":40}],
            "commands":[],"budgets":{"model_calls":8,"tool_calls":32,"seconds":120,"context_chars":128000}
        }"#).unwrap();
        let sealed = envelope::seal(&source, &draft, &policy).unwrap();
        let mut producer = Prepared::open(
            &source,
            &json::stringify(&sealed),
            &policy,
            &root.join("producer"),
        )
        .unwrap();
        fs::remove_file(producer.workspace().join("a.txt")).unwrap();
        fs::write(producer.workspace().join("b.txt"), "changed").unwrap();
        let cancel = AtomicBool::new(false);
        let package = Package::capture_native(&producer, &cancel).unwrap();
        let _guard = producer.state.source.lock_apply().unwrap();
        let mut plan = Plan::freeze(&producer, &package).unwrap();
        assert_eq!(plan.rows().len(), 2);
        plan.verify_current(&producer).unwrap();

        // Simulate interruption between outer approval and source publication.
        let state = Root::open(&root).unwrap();
        let initial = state.create("cancel", b"0", 0o600).unwrap();
        let marker = CancelMarker::new(state, initial.dev, initial.inode);
        let mut window = ApplyWindow {
            cancel: &cancel,
            marker: Some(&marker),
            deadline: crate::model_client::Deadline::Unlimited,
        };
        window.check().unwrap();
        match stop {
            Some("CANCELLED") if file_signal => {
                // Model the gap between a marker update and the observer's next poll.
                fs::write(root.join("cancel"), b"1").unwrap();
                assert!(!cancel.load(Ordering::Acquire));
            }
            Some("CANCELLED") => cancel.store(true, Ordering::Release),
            Some("DEADLINE_EXCEEDED") => window.deadline = Instant::now().into(),
            _ => {}
        }
        let result = execute(&mut producer, &mut plan, Some(window));
        let first = fs::read(source.join("a.txt")).ok();
        let second = fs::read(source.join("b.txt")).unwrap();
        let ready = producer.is_ready();
        fs::remove_dir_all(&root).unwrap();
        if let Some(reason) = stop {
            assert_eq!(
                first.as_deref(),
                Some(&b"keep me"[..]),
                "{reason}: {result:?}"
            );
            assert_eq!(second, b"original");
            assert!(ready);
            assert_eq!(result.unwrap_err(), reason);
        } else {
            assert_eq!(result.unwrap().status(), "applied");
            assert!(first.is_none());
            assert_eq!(second, b"changed");
            assert!(!ready);
        }
    }

    #[test]
    fn cancelled_before_native_publication() {
        check_publication(Some("CANCELLED"), false);
    }

    #[test]
    fn marker_before_next_native_observer_poll() {
        check_publication(Some("CANCELLED"), true);
    }

    #[test]
    fn expired_before_native_publication() {
        check_publication(Some("DEADLINE_EXCEEDED"), false);
    }

    #[test]
    fn uninterrupted_native_publication() {
        check_publication(None, false);
    }
}
