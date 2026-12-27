// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Verified-candidate receipt validation and apply/rollback.
//!
//! The model runtime writes `state/VERIFIED-CANDIDATE.json` only after a
//! complete `code_verify`. The launcher re-walks the candidate workspace,
//! checks every digest, then applies only the sealed writable paths.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::Instant;

use sky::candidate_delivery::NEW_OUTPUT_MODE;
pub use sky::candidate_delivery::{Receipt, load};
use sky::json::JsonValue;
use sky::native_fs::{FileSnapshot, Root};
use sky::native_mutation::MutationError;
use sky::source_metadata::{PublishedFile, SourceMetadata};

use super::selection::{MAX_FILE, Scope, Selection};
use super::util::{ensure_dir, n, obj, s, save_json, strings, write_new};

enum Written {
    Deleted {
        name: String,
    },
    Created {
        name: String,
        published: PublishedFile,
    },
    Replaced {
        name: String,
        published: PublishedFile,
    },
    Unverified {
        name: String,
    },
}

fn source_metadata(root: &Root, name: &str, snap: &FileSnapshot) -> Result<SourceMetadata, String> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return root.read_source_metadata(name, snap);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (root, name, snap);
        Ok(SourceMetadata::default())
    }
}

fn replace_bound(
    root: &Root,
    name: &str,
    expected: &FileSnapshot,
    metadata: &SourceMetadata,
    bytes: &[u8],
) -> Result<PublishedFile, MutationError> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return root.replace_with_metadata(name, expected, metadata, bytes);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = metadata;
        check_snapshot(root, name, expected)?;
        let snapshot = root
            .replace(name, &expected.sha256, bytes)
            .map_err(|error| MutationError::left_mutated(error, None))?;
        Ok(PublishedFile {
            snapshot,
            metadata: SourceMetadata::default(),
        })
    }
}

fn remove_bound(
    root: &Root,
    name: &str,
    expected: &FileSnapshot,
    metadata: &SourceMetadata,
) -> Result<(), MutationError> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    return root.remove_with_metadata(name, expected, metadata);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = metadata;
        check_snapshot(root, name, expected)?;
        root.remove(name, &expected.sha256)
            .map_err(|error| MutationError::left_mutated(error, None))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn check_snapshot(root: &Root, name: &str, expected: &FileSnapshot) -> Result<(), MutationError> {
    let current = root
        .read(name, MAX_FILE as usize)
        .map_err(MutationError::not_exchanged)?;
    if current.as_ref() != Some(expected) {
        return Err(MutationError::not_exchanged(format!(
            "Source file changed: {name}"
        )));
    }
    Ok(())
}

fn undo_write(
    root: &Root,
    item: &Written,
    original: Option<&FileSnapshot>,
    original_access: Option<&SourceMetadata>,
) -> Result<(), MutationError> {
    match item {
        Written::Created { name, published } => {
            remove_bound(root, name, &published.snapshot, &published.metadata)
        }
        Written::Replaced { name, published } => replace_bound(
            root,
            name,
            &published.snapshot,
            &published.metadata,
            &original.expect("replacement backup").bytes,
        )
        .map(|_| ()),
        Written::Deleted { name } => {
            let original = original.expect("deletion backup");
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let restored = root.create_preserving_metadata(
                name,
                &original.bytes,
                original.mode,
                original_access.expect("deletion access metadata"),
            );
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let restored = {
                let _ = original_access;
                root.create(name, &original.bytes, original.mode)
            };
            restored.map(|_| ()).map_err(MutationError::not_exchanged)
        }
        Written::Unverified { name } => Err(MutationError::not_exchanged(format!(
            "Published identity unavailable for '{name}'; original backup retained"
        ))),
    }
}

fn validate_candidate_workspace_mode(
    name: &str,
    candidate: &FileSnapshot,
    selection: &Selection,
    creates: &[String],
) -> Result<(), String> {
    if creates.iter().any(|create| create == name) {
        if candidate.mode != 0o600 && candidate.mode != 0o644 {
            return Err(format!(
                "New candidate file '{name}' has invalid mode {:o}; only 0600 or 0644 allowed",
                candidate.mode
            ));
        }
        return Ok(());
    }
    #[cfg(not(unix))]
    let _ = selection;
    #[cfg(unix)]
    if let Some(original) = selection.files.get(name) {
        // The launcher's public snapshot normalizes source files exactly like
        // beta/sky.py:snapshot_file: 0644 plus any executable bits. Artifact
        // capture forbids later metadata-only changes in the candidate copy.
        let expected = 0o644 | (original.mode & 0o111);
        if candidate.mode != expected {
            return Err(format!(
                "Candidate mode differs from verified workspace: {name}: expected {:o}, got {:o}",
                expected, candidate.mode
            ));
        }
    }
    Ok(())
}

impl Written {
    fn name(&self) -> String {
        match self {
            Self::Created { name, .. }
            | Self::Replaced { name, .. }
            | Self::Deleted { name }
            | Self::Unverified { name } => name.clone(),
        }
    }
}

fn plan_document(
    project: &Path,
    creates: &[String],
    selection: &Selection,
    writable: &[String],
    receipt: &Receipt,
) -> JsonValue {
    let paths = obj(writable
        .iter()
        .map(|name| {
            let before = selection.files.get(name).map(|v| v.sha256.clone());
            let entry = obj(vec![
                (
                    "before_sha256",
                    before.as_deref().map(s).unwrap_or(JsonValue::Null),
                ),
                (
                    "before_mode",
                    selection
                        .files
                        .get(name)
                        .map(|v| n((v.mode & 0o777) as u64))
                        .unwrap_or(JsonValue::Null),
                ),
                (
                    "candidate_sha256",
                    receipt
                        .files
                        .get(name)
                        .map(|v| s(v.clone()))
                        .unwrap_or(JsonValue::Null),
                ),
            ]);
            (name.as_str(), entry)
        })
        .collect());
    let created: Vec<_> = creates
        .iter()
        .filter(|name| receipt.files.contains_key(*name))
        .cloned()
        .collect();
    let deleted: Vec<_> = writable
        .iter()
        .filter(|name| selection.files.contains_key(*name) && !receipt.files.contains_key(*name))
        .cloned()
        .collect();
    obj(vec![
        ("source", s(project.display().to_string())),
        ("created", strings(&created)),
        ("deleted", strings(&deleted)),
        ("paths", paths),
    ])
}

/// Re-validate the candidate workspace at apply start (BUG 3 mitigation).
///
/// `runner` captures the candidate with `Receipt::capture` and only later calls
/// `apply`, so the mutable workspace can drift in between. Because `apply` writes
/// the in-memory captured bytes rather than re-reading the workspace, drift never
/// changes *what* gets written — but a workspace that no longer matches the
/// verified candidate means the integrity assumption "we are applying exactly
/// what was verified" is broken, so fail closed before any mutation.
///
/// This re-enumerates the exact tree and re-verifies every captured file's
/// content hash and metadata against the original capture. It narrows but cannot
/// eliminate the window: the workspace can still be mutated after this check and
/// before/during publication. That residual is irreducible without holding the
/// workspace immutable, which the launcher does not do.
fn revalidate_candidate_workspace(
    workspace: &Path,
    candidate_snaps: &BTreeMap<String, FileSnapshot>,
    receipt: &Receipt,
    writable: &[String],
) -> Result<(), String> {
    let fresh = receipt.capture(workspace, writable).map_err(|e| {
        format!("Candidate workspace changed since verification; refusing apply: {e}")
    })?;
    if &fresh != candidate_snaps {
        return Err("Candidate workspace file changed since verification; refusing apply".into());
    }
    Ok(())
}

pub struct ApplyWindow<'a> {
    pub cancel_path: Option<&'a Path>,
    pub deadline: Instant,
}

pub fn apply(
    project: &Path,
    run: &Path,
    candidate_snaps: &BTreeMap<String, FileSnapshot>,
    selection: &Selection,
    receipt: &Receipt,
    scope: &Scope,
    window: ApplyWindow<'_>,
) -> Result<(), String> {
    let Scope { writable, creates } = scope;
    let root = Root::open(project)?;
    // Share the approval engine's project lease through preflight,
    // publication, readback and any compensation on failure.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let _guard = root.lock_apply()?;

    // Python creates run/originals before any publication and keeps it as the
    // crash-recovery evidence area. Backup files themselves are owner-only.
    let originals = run.join("originals");
    ensure_dir(&originals, 0o700)?;

    // BUG 3: the candidate was captured earlier (see `runner::validate_verified`);
    // re-validate the exact workspace before any mutation.
    revalidate_candidate_workspace(
        &run.join("state/prepared/workspace"),
        candidate_snaps,
        receipt,
        writable,
    )?;

    let mut original_metadata = BTreeMap::new();
    // Preflight every destination before the first write.
    selection.verify_source(project, &root)?;
    for name in writable {
        let candidate = candidate_snaps.get(name);
        if receipt.files.get(name) != candidate.map(|file| &file.sha256) {
            return Err(format!("Candidate changed before application: {name}"));
        }
        if let Some(candidate) = candidate {
            validate_candidate_workspace_mode(name, candidate, selection, creates)?;
        }
        if creates.contains(name) {
            if fs::symlink_metadata(project.join(name)).is_ok() {
                return Err(format!("Create destination appeared before apply: {name}"));
            }
        } else {
            let original = &selection.files[name];
            if original.mode & 0o7000 != 0 {
                return Err(format!("Special mode on apply destination: {name}"));
            }
            let current = root
                .read(name, MAX_FILE as usize)?
                .ok_or_else(|| format!("Source file missing during apply preparation: {name}"))?;
            if current.sha256 != original.sha256 || current.mode != original.mode {
                return Err(format!(
                    "Source project changed during apply preparation: {name}"
                ));
            }
            let backup = originals.join(name);
            if let Some(parent) = backup.parent() {
                ensure_dir(parent, 0o700)?;
            }
            let attrs = source_metadata(&root, name, &current)?;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                if candidate.is_none() {
                    root.check_delete_restore(name, original.mode, &attrs)?;
                }
                let access_sidecar = run.join("original-access").join(name);
                ensure_dir(
                    access_sidecar
                        .parent()
                        .ok_or("Invalid access metadata backup path")?,
                    0o700,
                )?;
                let access = obj(vec![
                    ("uid", n(attrs.uid.into())),
                    ("gid", n(attrs.gid.into())),
                    #[cfg(target_os = "macos")]
                    (
                        "macos_acl_external_base64",
                        s(sky::b64::encode_standard(attrs.mac_acl.bytes())),
                    ),
                ]);
                save_json(&access_sidecar, &access)?;
            }
            if !attrs.attrs.0.is_empty() {
                // Inert sidecars also represent ACLs/system labels without granting
                // any permissions to the private crash-recovery copies.
                let sidecar = run.join("original-xattrs").join(name);
                ensure_dir(sidecar.parent().ok_or("Invalid xattr backup path")?, 0o700)?;
                let entries = attrs
                    .attrs
                    .0
                    .iter()
                    .map(|(key, value)| {
                        (
                            sky::b64::encode_standard(key),
                            s(sky::b64::encode_standard(value)),
                        )
                    })
                    .collect();
                save_json(&sidecar, &JsonValue::Object(entries))?;
            }
            original_metadata.insert(name.clone(), attrs);
            write_new(&backup, &current.bytes, 0o600)?;
        }
    }

    save_json(
        &run.join("APPLY-PLAN.json"),
        &plan_document(project, creates, selection, writable, receipt),
    )?;

    // Publish the recovery directory entries before the first source mutation.
    #[cfg(unix)]
    {
        let mut dirs = std::collections::BTreeSet::new();
        for name in original_metadata.keys() {
            for subdir in ["original-access", "original-xattrs", "originals"] {
                let file = run.join(subdir).join(name);
                if file.exists() {
                    dirs.extend(
                        file.ancestors()
                            .skip(1)
                            .take_while(|p| p.starts_with(run))
                            .map(Path::to_owned),
                    );
                }
            }
        }
        dirs.insert(run.to_owned());
        if let Some(parent) = run.parent() {
            dirs.insert(parent.to_owned());
        }
        for dir in dirs.iter().rev() {
            fs::File::open(dir)
                .and_then(|f| f.sync_all())
                .map_err(|e| format!("Cannot sync recovery directory {}: {e}", dir.display()))?;
        }
    }

    // Match beta/sky.py: immediately before publication, repeat a complete
    // content+mode comparison of the original selection. A later post-write
    // pass below closes the remaining multi-file publication window.
    selection.verify_source(project, &root)?;

    // Recovery backups and source validation can outlast the worker by a
    // significant interval. This is the last safe point to stop the whole
    // transaction. Once publication starts, finish it or compensate it.
    if run.join("cancel").exists() || window.cancel_path.is_some_and(Path::exists) {
        return Err("CANCELLED".into());
    }

    if Instant::now() >= window.deadline {
        return Err("DEADLINE_EXCEEDED".into());
    }

    let mut written: Vec<Written> = Vec::new();
    // Hidden in-place recovery temp names surfaced by the mutation primitives,
    // keyed by destination, so an operator can recover manually.
    let mut hidden_temps: BTreeMap<String, String> = BTreeMap::new();
    let result = (|| -> Result<(), String> {
        for name in writable {
            let Some(candidate) = candidate_snaps.get(name) else {
                if let Some(original) = selection.files.get(name) {
                    let removal = remove_bound(&root, name, original, &original_metadata[name]);
                    if removal.is_ok()
                        || removal.as_ref().is_err_and(|error| error.is_left_mutated())
                    {
                        written.push(Written::Deleted { name: name.clone() });
                    }
                    if let Err(error) = removal {
                        if let Some(recovery) = error.recovery {
                            hidden_temps.insert(name.clone(), recovery);
                        }
                        return Err(error.message);
                    }
                }
                continue;
            };
            if creates.contains(name) {
                // New standalone candidates already use the publication mode.
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let published = root.create_recorded(name, &candidate.bytes, NEW_OUTPUT_MODE)?;
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                let published = PublishedFile {
                    snapshot: root.create(name, &candidate.bytes, NEW_OUTPUT_MODE)?,
                    metadata: SourceMetadata::default(),
                };
                written.push(Written::Created {
                    name: name.clone(),
                    published,
                });
            } else {
                let original = &selection.files[name];
                if candidate.sha256 == original.sha256 {
                    continue;
                }
                match replace_bound(
                    &root,
                    name,
                    original,
                    &original_metadata[name],
                    &candidate.bytes,
                ) {
                    Ok(published) => {
                        written.push(Written::Replaced {
                            name: name.clone(),
                            published,
                        });
                    }
                    Err(err) => {
                        if err.is_left_mutated() {
                            if let Some(recovery) = &err.recovery {
                                hidden_temps.insert(name.clone(), recovery.clone());
                            }
                            written.push(Written::Unverified { name: name.clone() });
                        }
                        return Err(format!(
                            "{}; persistent original preserved at '{}'",
                            err.message,
                            originals.join(name).display()
                        ));
                    }
                }
            }
        }

        // Fresh readback of every applied path, including its permission bits.
        for name in writable {
            let Some(candidate) = candidate_snaps.get(name) else {
                continue;
            };
            let expected_mode = if creates.contains(name) {
                NEW_OUTPUT_MODE
            } else {
                selection.files[name].mode & 0o777
            };
            let current = root
                .read(name, MAX_FILE as usize)?
                .ok_or_else(|| format!("Applied file disappeared: {name}"))?;
            if current.sha256 != candidate.sha256 {
                return Err(format!("Applied file digest mismatch: {name}"));
            }
            if current.mode != expected_mode {
                return Err(format!("Applied file mode mismatch: {name}"));
            }
            if let Some(attrs) = original_metadata.get(name)
                && !attrs.matches_stage(&source_metadata(&root, name, &current)?)
            {
                return Err(format!("Applied file extended attributes mismatch: {name}"));
            }
        }

        // Late whole-source staleness gate before recording success: detect
        // read-only/input-tree changes and extra or missing unscoped files that
        // occurred while multiple destinations were being published.
        selection.verify_applied_source(project, &root, writable, creates, candidate_snaps)?;

        let names: Vec<String> = written.iter().map(Written::name).collect();
        save_json(
            &run.join("APPLY-STATUS.json"),
            &obj(vec![("status", s("applied")), ("written", strings(&names))]),
        )
    })();

    if let Err(error) = result {
        // Best-effort reversal of every written destination, in reverse order.
        // `written` also includes any destination the primitive left mutated, so
        // reversal is attempted for it too. These steps are best-effort: the
        // fail-closed verdict below is decided by verified final state, never by
        // the mere absence of an error here.
        let mut rollback_failures = Vec::new();
        for item in written.iter().rev() {
            let name = item.name();
            let rollback = undo_write(
                &root,
                item,
                selection.files.get(&name),
                original_metadata.get(&name),
            );
            if let Err(rollback_error) = rollback {
                rollback_failures.push(format!("{name}: {}", rollback_error.message));
                if let Some(recovery) = &rollback_error.recovery {
                    hidden_temps.insert(item.name(), recovery.clone());
                }
            }
        }

        // BUG 1 fail-closed gate: status `rolled_back` is reported ONLY when every
        // writable destination is verifiably back to its pre-apply state — replaced
        // files matching their original content hash and mode, created files absent.
        // Any post-exchange primitive error, any skipped/failed/partial rollback
        // step, or any reversal that cannot be proven shows up here as a conflict,
        // never as a false clean rollback. Each conflict references the persistent
        // backup under `run/originals` and any hidden `.sky_*` recovery temp so an
        // operator can recover manually.
        //
        // Residual: this verification is point-in-time. A concurrent mutation that
        // lands after it cannot be seen; that window is irreducible while the
        // project tree remains writable by other processes.
        let mut conflicts = rollback_failures;
        for name in writable {
            if creates.contains(name) {
                let absent = matches!(root.read(name, MAX_FILE as usize), Ok(None));
                if !absent {
                    let mut conflict = format!(
                        "{name}: created file still present after rollback; remove it manually"
                    );
                    if let Some(temp) = hidden_temps.get(name) {
                        conflict.push_str(&format!("; hidden recovery temp '{temp}'"));
                    }
                    conflicts.push(conflict);
                }
            } else {
                let original = &selection.files[name];
                let reversed = root
                    .read(name, MAX_FILE as usize)
                    .ok()
                    .flatten()
                    .is_some_and(|snap| {
                        snap.sha256 == original.sha256
                            && snap.mode == original.mode
                            && source_metadata(&root, name, &snap)
                                .ok()
                                .zip(original_metadata.get(name))
                                .is_some_and(|(restored, original)| {
                                    original.matches_stage(&restored)
                                })
                    });
                if !reversed {
                    let mut conflict = format!(
                        "{name}: original content, mode or extended attributes not restored; recover original from persistent backup '{}'",
                        originals.join(name).display()
                    );
                    if let Some(temp) = hidden_temps.get(name) {
                        conflict.push_str(&format!(" or hidden recovery temp '{temp}'"));
                    }
                    conflicts.push(conflict);
                }
            }
        }

        let status = if conflicts.is_empty() {
            "rolled_back"
        } else {
            "rollback_incomplete"
        };
        let names: Vec<String> = written.iter().map(Written::name).collect();
        let _ = save_json(
            &run.join("APPLY-STATUS.json"),
            &obj(vec![
                ("status", s(status)),
                ("written", strings(&names)),
                ("conflicts", strings(&conflicts)),
            ]),
        );
        if conflicts.is_empty() {
            return Err(format!("Apply failed; source changes rolled back: {error}"));
        }
        return Err(format!(
            "Apply rollback incomplete; inspect APPLY-STATUS.json and originals: {error}"
        ));
    }

    Ok(())
}

pub fn last_verification_revision(response: &JsonValue) -> Option<&str> {
    response
        .get("turns")?
        .as_array()?
        .last()?
        .get("tool_results")?
        .as_array()?
        .last()?
        .get("revision")?
        .as_str()
}

pub fn last_check_ids(response: &JsonValue) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    if let Some(checks) = response
        .get("turns")
        .and_then(JsonValue::as_array)
        .and_then(|turns| turns.last())
        .and_then(|turn| turn.get("tool_results"))
        .and_then(JsonValue::as_array)
        .and_then(|results| results.last())
        .and_then(|result| result.get("checks"))
        .and_then(JsonValue::as_array)
    {
        for check in checks {
            if let Some(id) = check.get("id").and_then(JsonValue::as_str)
                && check.get("passed") == Some(&JsonValue::Bool(true))
            {
                ids.insert(id.to_string());
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_reader_rejects_missing_file() {
        let dir = std::env::temp_dir().join(format!("sky-rs-receipt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(load(&dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verification_ids_are_read_from_last_result() {
        let response = sky::json::parse(
            r#"{"turns":[{"tool_results":[{"id":"v","ok":true,"checks":[{"id":"acceptance","passed":true}]}]}]}"#,
        )
        .unwrap();
        assert_eq!(
            last_check_ids(&response).into_iter().collect::<Vec<_>>(),
            ["acceptance"]
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn compensation_keeps_independent_saves_and_access_edits() {
        for created in [false, true] {
            for new_inode in [false, true] {
                let temp = crate::util::TempDir::new().unwrap();
                let project = fs::canonicalize(temp.path()).unwrap();
                let root = Root::open(&project).unwrap();
                let mut original = None;
                let name = "result".to_owned();
                let item = if created {
                    let published = root.create_recorded(&name, b"published", 0o644).unwrap();
                    Written::Created {
                        name: name.clone(),
                        published,
                    }
                } else {
                    let before = root.create_recorded(&name, b"original", 0o644).unwrap();
                    let published = replace_bound(
                        &root,
                        &name,
                        &before.snapshot,
                        &before.metadata,
                        b"published",
                    )
                    .unwrap();
                    original = Some(before.snapshot);
                    Written::Replaced {
                        name: name.clone(),
                        published,
                    }
                };
                if new_inode {
                    root.create("saved", b"published", 0o644).unwrap();
                    fs::rename(project.join("saved"), project.join(&name)).unwrap();
                } else {
                    rustix::fs::setxattr(
                        project.join(&name),
                        "user.sky_saved",
                        b"keep",
                        rustix::fs::XattrFlags::empty(),
                    )
                    .unwrap();
                }
                let saved = root.read(&name, 64).unwrap().unwrap();
                let access = root.read_source_metadata(&name, &saved).unwrap();
                assert!(undo_write(&root, &item, original.as_ref(), None).is_err());
                assert_eq!(root.read(&name, 64).unwrap().unwrap(), saved);
                assert_eq!(root.read_source_metadata(&name, &saved).unwrap(), access);
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn unreproducible_metadata_fails_before_deletion() {
        let temp = crate::util::TempDir::new().unwrap();
        let project = fs::canonicalize(temp.path()).unwrap();
        fs::write(project.join("source"), b"original").unwrap();
        let root = Root::open(&project).unwrap();
        let original = root.read("source", 64).unwrap().unwrap();
        let mut metadata = root.read_source_metadata("source", &original).unwrap();
        #[cfg(target_os = "macos")]
        let protected = b"com.apple.sky-test".to_vec();
        #[cfg(target_os = "linux")]
        let protected = b"security.sky-test".to_vec();
        metadata.attrs.0.insert(protected, vec![1]);
        assert!(
            root.check_delete_restore("source", original.mode, &metadata)
                .is_err()
        );
        assert_eq!(root.read("source", 64).unwrap(), Some(original));
        assert_eq!(fs::read_dir(&project).unwrap().count(), 1);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cancellation_before_publication_preserves_deleted_and_created_paths() {
        check_interrupted_apply(Stop::Internal);
        check_interrupted_apply(Stop::External);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn cli_apply_respects_the_project_transaction_lock() {
        check_interrupted_apply(Stop::Locked);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn expired_apply_does_not_start_a_source_transaction() {
        check_interrupted_apply(Stop::Deadline);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[derive(PartialEq)]
    enum Stop {
        Internal,
        External,
        Locked,
        Deadline,
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn check_interrupted_apply(reason: Stop) {
        let temp = crate::util::TempDir::new().unwrap();
        let project = temp.path().join("project");
        let run = temp.path().join("run");
        let state = run.join("state");
        let workspace = state.join("prepared/workspace");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(project.join("a.txt"), b"keep me").unwrap();
        let selection = crate::selection::select(&project, None).unwrap();
        crate::util::write_new(&workspace.join("b.txt"), b"new", 0o644).unwrap();
        let digest = sky::sha256::hex(b"new");
        fs::write(
            state.join("VERIFIED-CANDIDATE.json"),
            format!(r#"{{"revision":"r","files":{{"b.txt":"{digest}"}},"directories":[]}}"#),
        )
        .unwrap();
        let receipt = load(&state).unwrap();
        let scope = Scope {
            writable: vec!["a.txt".into(), "b.txt".into()],
            creates: vec!["b.txt".into()],
        };
        let candidates = receipt.capture(&workspace, &scope.writable).unwrap();
        // The plan only appears after backups, so the external marker
        // deterministically models cancellation during preparation.
        let plan = run.join("APPLY-PLAN.json");
        let _guard = if reason == Stop::Locked {
            Some(Root::open(&project).unwrap().lock_apply().unwrap())
        } else {
            None
        };
        if reason == Stop::Internal {
            fs::write(run.join("cancel"), b"1").unwrap();
        }
        let result = apply(
            &project,
            &run,
            &candidates,
            &selection,
            &receipt,
            &scope,
            ApplyWindow {
                cancel_path: (reason == Stop::External).then_some(plan.as_path()),
                deadline: if reason == Stop::Deadline {
                    Instant::now()
                } else {
                    Instant::now() + std::time::Duration::from_secs(60)
                },
            },
        );
        let error = result.unwrap_err();
        if reason == Stop::Locked {
            assert!(error.contains("failed to acquire lock"), "{error}");
            assert!(!plan.exists());
        } else {
            assert_eq!(
                error,
                if reason == Stop::Deadline {
                    "DEADLINE_EXCEEDED"
                } else {
                    "CANCELLED"
                }
            );
            assert!(plan.exists());
        }
        assert!(!run.join("APPLY-STATUS.json").exists());
        assert_eq!(fs::read(project.join("a.txt")).unwrap(), b"keep me");
        assert!(!project.join("b.txt").exists());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn apply_preserves_attributes_on_publication_and_rollback() {
        for force_rollback in [false, true] {
            for delete in [false, true] {
                check_apply_with_attributes(force_rollback, delete);
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn check_apply_with_attributes(force_rollback: bool, delete: bool) {
        use rustix::fs::{XattrFlags, setxattr};
        use std::os::unix::fs::PermissionsExt;

        let temp = crate::util::TempDir::new().unwrap();
        let base = temp.path();
        let project = base.join("project");
        let state = base.join("state");
        let run = base.join("run");
        // `apply` re-validates the candidate workspace at run/state/prepared/workspace
        // (matching the real launcher), so the test workspace must live there.
        let workspace = run.join("state/prepared/workspace");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&run).unwrap();
        let project = fs::canonicalize(&project).unwrap();

        fs::write(project.join("a.sh"), b"original a").unwrap();
        fs::write(project.join("b.txt"), b"original b").unwrap();
        fs::set_permissions(project.join("a.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(project.join("b.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        #[cfg(target_os = "macos")]
        let tag_name = "com.apple.metadata:_kMDItemUserTags";
        #[cfg(target_os = "linux")]
        let tag_name = "user.review_tag";
        let tag = b"review\0tag";
        setxattr(project.join("a.sh"), tag_name, tag, XattrFlags::empty()).unwrap();
        let source_file = fs::File::open(project.join("a.sh")).unwrap();
        use std::os::unix::fs::MetadataExt;
        // Test a distinct group when the runner has one available (unprivileged macOS included).
        let initial_gid = source_file.metadata().unwrap().gid();
        if let Some(group) = rustix::process::getgroups()
            .unwrap()
            .into_iter()
            .find(|group| group.as_raw() != initial_gid)
        {
            rustix::fs::fchown(&source_file, None, Some(group)).unwrap();
        }
        #[cfg(target_os = "macos")]
        {
            let user = std::process::Command::new("/usr/bin/id")
                .arg("-un")
                .output()
                .unwrap();
            let ace = format!(
                "user:{} allow readattr",
                std::str::from_utf8(&user.stdout).unwrap().trim()
            );
            assert!(
                std::process::Command::new("/bin/chmod")
                    .arg("+a")
                    .arg(ace)
                    .arg(project.join("a.sh"))
                    .status()
                    .unwrap()
                    .success()
            );
        }
        #[cfg(target_os = "linux")]
        {
            // Linux's version-2 access ACL, containing an explicit named-user ACE.
            let mut acl = 2u32.to_le_bytes().to_vec();
            for (tag, perm, id) in [
                (1u16, 7u16, u32::MAX),
                (2, 4, 65534),
                (4, 5, u32::MAX),
                (16, 5, u32::MAX),
                (32, 5, u32::MAX),
            ] {
                acl.extend(tag.to_le_bytes());
                acl.extend(perm.to_le_bytes());
                acl.extend(id.to_le_bytes());
            }
            rustix::fs::fsetxattr(
                &source_file,
                "system.posix_acl_access",
                acl.as_slice(),
                XattrFlags::empty(),
            )
            .unwrap();
        }
        let original_access = SourceMetadata::read(&source_file).unwrap();
        #[cfg(target_os = "macos")]
        assert!(!original_access.mac_acl.bytes().is_empty());
        drop(source_file);
        let selection = crate::selection::select_with(&project, None, false, &[]).unwrap();

        if !delete {
            fs::write(workspace.join("a.sh"), b"candidate a").unwrap();
            fs::set_permissions(workspace.join("a.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(workspace.join("b.txt"), b"candidate b").unwrap();
        fs::set_permissions(workspace.join("b.txt"), fs::Permissions::from_mode(0o644)).unwrap();
        let candidate_root = Root::open(&fs::canonicalize(&workspace).unwrap()).unwrap();
        let mut candidates = BTreeMap::new();
        for name in ["a.sh", "b.txt"] {
            if let Some(snapshot) = candidate_root.read(name, MAX_FILE as usize).unwrap() {
                candidates.insert(name.to_string(), snapshot);
            }
        }
        let mut rows = String::new();
        for (name, snap) in &candidates {
            rows.push_str(&format!("\"{name}\":\"{}\",", snap.sha256));
        }
        rows.pop();
        fs::write(
            state.join("VERIFIED-CANDIDATE.json"),
            format!("{{\"revision\":\"r\",\"files\":{{{rows}}},\"directories\":[]}}"),
        )
        .unwrap();
        let receipt = load(&state).unwrap();
        let writable = vec!["a.sh".to_string(), "b.txt".to_string()];

        // An existing status prevents the final create-new publication, after both writes.
        if force_rollback {
            fs::write(run.join("APPLY-STATUS.json"), b"occupied").unwrap();
        }
        let result = apply(
            &project,
            &run,
            &candidates,
            &selection,
            &receipt,
            &Scope {
                writable,
                creates: vec![],
            },
            ApplyWindow {
                cancel_path: None,
                deadline: Instant::now() + std::time::Duration::from_secs(60),
            },
        );
        if force_rollback {
            assert!(result.unwrap_err().contains("source changes rolled back"));
            assert_eq!(fs::read(project.join("a.sh")).unwrap(), b"original a");
            assert_eq!(fs::read(project.join("b.txt")).unwrap(), b"original b");
        } else {
            result.unwrap();
            if delete {
                assert!(!project.join("a.sh").exists());
            } else {
                assert_eq!(fs::read(project.join("a.sh")).unwrap(), b"candidate a");
            }
        }
        if !delete || force_rollback {
            let restored_file = fs::File::open(project.join("a.sh")).unwrap();
            let restored = SourceMetadata::read(&restored_file).unwrap();
            assert!(original_access.matches_stage(&restored));
            let attrs = restored.attrs;
            assert_eq!(attrs.0.get(tag_name.as_bytes()).unwrap(), tag);
            assert_eq!(
                fs::metadata(project.join("a.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }
        let access_backup =
            crate::util::read_json(&run.join("original-access/a.sh"), 100_000).unwrap();
        assert_eq!(
            access_backup.get("gid"),
            Some(&n(original_access.gid.into()))
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            access_backup.get("macos_acl_external_base64"),
            Some(&s(sky::b64::encode_standard(
                original_access.mac_acl.bytes()
            )))
        );
        let sidecar = crate::util::read_json(&run.join("original-xattrs/a.sh"), 16_384).unwrap();
        assert_eq!(
            sidecar
                .get(&sky::b64::encode_standard(tag_name.as_bytes()))
                .unwrap()
                .as_str(),
            Some(sky::b64::encode_standard(tag).as_str())
        );
        assert_eq!(
            fs::metadata(project.join("b.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        for name in ["a.sh", "b.txt"] {
            let backup = run.join("originals").join(name);
            assert_eq!(
                fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert!(backup.read_link().is_err());
        }
        assert_eq!(fs::read(run.join("originals/a.sh")).unwrap(), b"original a");
        assert!(run.join("originals").is_dir());
    }
}
