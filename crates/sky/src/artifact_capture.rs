// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::collections::BTreeMap;

use crate::checks;
use crate::file_state::{self, MAX_CAPTURE_PER_FILE, MAX_CAPTURE_TOTAL};
use crate::native_fs::FileSnapshot;
use crate::workspace::Prepared;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) path: String,
    pub(crate) before: Option<FileSnapshot>,
    pub(crate) after: Option<FileSnapshot>,
    pub(crate) artifact: Option<String>,
    pub(crate) artifact_snapshot: Option<FileSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Capture {
    pub(crate) revision: String,
    pub(crate) files: BTreeMap<String, Option<FileSnapshot>>,
    pub(crate) changes: Vec<Change>,
}

pub(crate) fn capture(prepared: &Prepared) -> Result<Capture, String> {
    capture_with_expected(prepared, None)
}

/// Capture with an already verified current revision. The captured tree's
/// computed revision is still compared against this value, so a mutation in
/// the capture window is detected.
pub(crate) fn capture_with_expected(
    prepared: &Prepared,
    expected_revision: Option<&str>,
) -> Result<Capture, String> {
    let revision = match expected_revision {
        Some(revision) => revision.to_string(),
        None => checks::workspace_revision(prepared)?,
    };

    // 2. The selected map is Prepared.state.originals; add Prepared.rules keys without duplicates.
    let mut all_paths: BTreeMap<String, ()> = BTreeMap::new();
    for p in prepared.state.originals.keys() {
        all_paths.insert(p.clone(), ());
    }
    for p in prepared.rules.keys() {
        all_paths.insert(p.clone(), ());
    }

    // 3. For each exact held workspace.read(path, file_state::MAX_CAPTURE_PER_FILE) capture full FileSnapshot or None;
    // all current present bytes combined <= file_state::MAX_CAPTURE_TOTAL using checked arithmetic.
    let mut captured_snaps: BTreeMap<String, Option<FileSnapshot>> = BTreeMap::new();
    let mut total_bytes: usize = 0;

    for path in all_paths.keys() {
        let snap_opt = prepared.workspace.read(path, MAX_CAPTURE_PER_FILE)?;
        if let Some(ref snap) = snap_opt {
            total_bytes = total_bytes
                .checked_add(snap.bytes.len())
                .ok_or_else(|| "total captured bytes overflowed usize limit".to_string())?;
            if total_bytes > MAX_CAPTURE_TOTAL {
                return Err(format!(
                    "total captured bytes {} exceeds limit {}",
                    total_bytes, MAX_CAPTURE_TOTAL
                ));
            }
        }
        captured_snaps.insert(path.clone(), snap_opt);
    }

    // 4. FileSnapshot already validates size/hash/ordinary no-links via rooted reader.
    // Existing selected files, even writable, must retain original mode;
    // readonly selected files also preserve original bytes/hash.
    // New present outputs mode only 0600 or 0644.
    // Raw applicable rule bytes/hash/mode must equal held Prepared.rules source capture (private-copy dev/inode differ, compare data/mode only).
    // Rule and readonly absence fails.
    // No special bits or metadata-only change accepted.
    let authority = prepared.authority();

    // Check rules
    for (rule_path, held_rule) in &prepared.rules {
        let snap_opt = captured_snaps
            .get(rule_path)
            .ok_or_else(|| format!("rule '{}' missing from capture map", rule_path))?;
        let snap = snap_opt
            .as_ref()
            .ok_or_else(|| format!("rule '{}' is absent in workspace", rule_path))?;

        if snap.mode != held_rule.mode {
            return Err(format!(
                "rule '{}' mode changed: expected {:o}, got {:o}",
                rule_path, held_rule.mode, snap.mode
            ));
        }
        if snap.sha256 != held_rule.sha256 || snap.bytes != held_rule.bytes {
            return Err(format!(
                "rule '{}' content changed compared to held rule capture",
                rule_path
            ));
        }
    }

    // Check selected files (from Prepared.state.originals)
    for (path, orig_opt) in &prepared.state.originals {
        let curr_opt = captured_snaps
            .get(path)
            .ok_or_else(|| format!("selected path '{}' missing from capture map", path))?;

        let is_writable = authority.draft.write_scope.iter().any(|ws| ws == path);

        match (orig_opt, curr_opt) {
            (Some(orig), Some(curr)) => {
                // Existing selected file present: must retain original mode
                if curr.mode != orig.mode {
                    return Err(format!(
                        "mode modified for existing file '{}': expected {:o}, got {:o}",
                        path, orig.mode, curr.mode
                    ));
                }

                // If readonly, also preserve original bytes/hash
                if !is_writable && (curr.sha256 != orig.sha256 || curr.bytes != orig.bytes) {
                    return Err(format!("readonly file '{}' content modified", path));
                }
            }
            (None, Some(curr)) => {
                // New present output: must be writable
                if !is_writable {
                    return Err(format!("non-writable path '{}' created", path));
                }
                // Mode only 0600 or 0644
                let perm = curr.mode & 0o7777;
                if perm != 0o600 && perm != 0o644 {
                    return Err(format!(
                        "new file '{}' has invalid mode {:o}; only 0600 or 0644 allowed",
                        path, perm
                    ));
                }
            }
            (Some(_orig), None) => {
                // Existing file deleted: must be writable; readonly absence fails
                if !is_writable {
                    return Err(format!("readonly file '{}' was deleted", path));
                }
            }
            (None, None) => {
                // Absent before and absent now.
            }
        }
    }

    // 5. Compute canonical current revision from selected path current hash map (NOT rule-only keys)
    // and authority.snapshot.project_rules, authority.digest, authority.operator_sha256 using file_state::compute_revision; require equal revision.
    let mut selected_hashes: BTreeMap<String, Option<String>> = BTreeMap::new();
    for path in prepared.state.originals.keys() {
        let snap_opt = captured_snaps
            .get(path)
            .ok_or_else(|| format!("path '{}' not captured", path))?;
        let hash_opt = snap_opt.as_ref().map(|s| s.sha256.clone());
        selected_hashes.insert(path.clone(), hash_opt);
    }

    let computed_rev = file_state::compute_revision(
        &selected_hashes,
        &authority.snapshot.project_rules,
        &authority.digest,
        &authority.operator_sha256,
    );

    if computed_rev != revision {
        return Err(format!(
            "computed revision '{}' does not match checks::workspace_revision '{}'",
            computed_rev, revision
        ));
    }

    // 6. Build path-sorted changes only when original sha Option differs from current sha Option; require exact draft.write_scope membership.
    // before = immutable full source original, after = full current private workspace snapshot.
    // Creates/replace/delete supported; no model supplied path/status/digest accepted.
    let mut changes: Vec<Change> = Vec::new();
    for (path, orig_opt) in &prepared.state.originals {
        let curr_opt = captured_snaps
            .get(path)
            .ok_or_else(|| format!("path '{}' not captured", path))?;

        let orig_sha = orig_opt.as_ref().map(|s| &s.sha256);
        let curr_sha = curr_opt.as_ref().map(|s| &s.sha256);

        if orig_sha != curr_sha {
            if !authority.draft.write_scope.iter().any(|ws| ws == path) {
                return Err(format!(
                    "change detected for path '{}' outside write_scope",
                    path
                ));
            }

            changes.push(Change {
                path: path.clone(),
                before: orig_opt.clone(),
                after: curr_opt.clone(),
                artifact: None,
                artifact_snapshot: None,
            });
        }
    }

    // 7. Repeat verification for EVERY captured selected/rule path and require complete snapshot equality
    // including bytes/hash/mode/dev/inode. Metadata-first: a hash-cache hit on the exact
    // (dev, ino, size, mtime, ctime) tuple proves the current content hashes to the cached
    // value (insertion is ctime-settlement gated); if that hash plus len/mode/dev/ino match the
    // held snapshot, the byte equality a full re-read would establish is already proven
    // transitively through the capture-time hash. Any mutation after insertion bumps ctime and
    // forces the full verified re-read below.
    for (path, held_snap) in &captured_snaps {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let meta = prepared.workspace.read_metadata(path)?;
            match (held_snap, meta) {
                (None, None) => continue,
                (Some(exp), Some((dev, ino, mode, size, mt, mtn, ct, ctn))) => {
                    if dev == exp.dev
                        && ino == exp.inode
                        && mode == exp.mode
                        && size == exp.bytes.len() as u64
                        && crate::revision::hash_cache_probe(
                            (dev, ino, size, mt, mtn, ct, ctn),
                            &exp.sha256,
                        )
                    {
                        continue;
                    }
                }
                _ => {
                    return Err(format!(
                        "snapshot stability verification failed for '{}': snapshot changed on rereading",
                        path
                    ));
                }
            }
        }
        let repeat_snap = prepared.workspace.read(path, MAX_CAPTURE_PER_FILE)?;
        if &repeat_snap != held_snap {
            return Err(format!(
                "snapshot stability verification failed for '{}': snapshot changed on rereading",
                path
            ));
        }
    }

    // Recheck the revision through the same complete before/after Prepared verification.
    let rechecked_rev = checks::workspace_revision(prepared)?;
    if rechecked_rev != revision {
        return Err(format!(
            "revision stability check failed: expected '{}', got '{}'",
            revision, rechecked_rev
        ));
    }

    // 9. Files map for capture: contains the captured snapshots.
    Ok(Capture {
        revision,
        files: captured_snaps,
        changes,
    })
}

#[cfg(all(test, target_os = "macos"))]
#[path = "capture_boundary_tests.rs"]
mod boundary_tests;
