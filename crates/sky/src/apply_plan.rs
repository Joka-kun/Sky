// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::artifacts::Package;
use crate::contract::validate_path_syntax;
use crate::file_state::MAX_CAPTURE_PER_FILE;
use crate::native_fs::{FileSnapshot, Root};
use crate::workspace::Prepared;

pub(crate) const UNSUPPORTED_APPLY_PARENT: &str = "UNSUPPORTED_APPLY_PARENT";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    path: String,
    before: Option<FileSnapshot>,
    after: Option<FileSnapshot>,
}

impl Row {
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn before(&self) -> &Option<FileSnapshot> {
        &self.before
    }

    pub(crate) fn after(&self) -> &Option<FileSnapshot> {
        &self.after
    }
}

#[derive(Debug)]
struct ParentPin {
    root: Root,
}

pub(crate) struct Plan {
    revision: String,
    rows: Vec<Row>,
    source_root_path: PathBuf,
    source_root_dev: u64,
    source_root_inode: u64,
    expected_selected: BTreeMap<String, Option<FileSnapshot>>,
    expected_rules: BTreeMap<String, FileSnapshot>,
    parents: Vec<ParentPin>,
}

impl Plan {
    pub(crate) fn revision(&self) -> &str {
        &self.revision
    }

    pub(crate) fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub(crate) fn freeze(producer: &Prepared, package: &Package) -> Result<Self, String> {
        // freeze first current Package.verify(producer)
        package.verify(producer)?;

        let source = &producer.state.source;
        let source_root_path = source.path.clone();
        let source_root_dev = source.dev;
        let source_root_inode = source.inode;

        // Clone all ORIGINAL selected Source snapshots and full original Source rules
        let mut expected_selected: BTreeMap<String, Option<FileSnapshot>> = BTreeMap::new();
        for (path, snap) in &producer.state.originals {
            expected_selected.insert(path.clone(), snap.clone());
        }

        let mut expected_rules: BTreeMap<String, FileSnapshot> = BTreeMap::new();
        for (path, snap) in &producer.rules {
            expected_rules.insert(path.clone(), snap.clone());
        }

        let approved_revision = package.revision().to_string();

        // Freeze sorted unique package change rows with before exactly producer.state.originals[path];
        // after bytes/hash/mode or absence from verified held package changes.
        // Copy approved data into plan so later package mutation cannot change applied bytes.
        let mut rows: Vec<Row> = Vec::new();
        let mut seen_paths: BTreeSet<String> = BTreeSet::new();

        for ch in &package.changes {
            validate_path_syntax(&ch.path, false)?;
            if !seen_paths.insert(ch.path.clone()) {
                return Err(format!("duplicate change path '{}' in package", ch.path));
            }

            let before = match producer.state.originals.get(&ch.path) {
                Some(snap_opt) => snap_opt.clone(),
                None => {
                    return Err(format!(
                        "change path '{}' not present in producer originals",
                        ch.path
                    ));
                }
            };

            // Copy approved after FileSnapshot
            let after = ch.after.as_ref().map(|snap| FileSnapshot {
                bytes: snap.bytes.clone(),
                sha256: snap.sha256.clone(),
                mode: snap.mode,
                dev: snap.dev,
                inode: snap.inode,
            });

            rows.push(Row {
                path: ch.path.clone(),
                before,
                after,
            });
        }

        rows.sort_by(|a, b| a.path.cmp(&b.path));

        // Pin ALL ordinary currently existing source parent directories needed by
        // selected/rule/change paths, recursively including each relative ancestor,
        // via held native Root::open descriptors, max1024 unique parents.
        // For a missing change parent, return literal UNSUPPORTED_APPLY_PARENT before any Source effects.
        // Existing symlink/special/non-directory parents fail closed; never create dirs/fallback.
        let mut all_ancestor_rel_paths: BTreeSet<String> = BTreeSet::new();
        let mut change_ancestor_rel_paths: BTreeSet<String> = BTreeSet::new();

        // Collect ancestors from selected paths
        for path in expected_selected.keys() {
            add_ancestors(path, &mut all_ancestor_rel_paths);
        }
        // Collect ancestors from rules
        for path in expected_rules.keys() {
            add_ancestors(path, &mut all_ancestor_rel_paths);
        }
        // Collect ancestors from change rows
        for row in &rows {
            add_ancestors(&row.path, &mut all_ancestor_rel_paths);
            add_ancestors(&row.path, &mut change_ancestor_rel_paths);
        }

        if all_ancestor_rel_paths.len() > 1024 {
            return Err("parent directories count exceeds limit 1024".to_string());
        }

        // Check change parents existence first: for missing change parent, return UNSUPPORTED_APPLY_PARENT
        for rel in &change_ancestor_rel_paths {
            let abs_path = source.path.join(rel);
            match std::fs::symlink_metadata(&abs_path) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(format!("change parent '{}' is a symlink", rel));
                    }
                    if !meta.is_dir() {
                        return Err(format!("change parent '{}' is not a directory", rel));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(UNSUPPORTED_APPLY_PARENT.to_string());
                }
                Err(e) => {
                    return Err(format!("failed to stat change parent '{}': {}", rel, e));
                }
            }
        }

        // Open and pin ordinary currently existing parent directories
        let mut parents: Vec<ParentPin> = Vec::new();
        for rel in &all_ancestor_rel_paths {
            let abs_path = source.path.join(rel);
            match std::fs::symlink_metadata(&abs_path) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(format!("parent '{}' is a symlink", rel));
                    }
                    if !meta.is_dir() {
                        return Err(format!("parent '{}' is not a directory", rel));
                    }
                    let pin_root = Root::open(&abs_path)?;
                    pin_root.verify_visible_root()?;
                    parents.push(ParentPin { root: pin_root });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Non-change parent can be missing (e.g. selected absent file in absent dir)
                    continue;
                }
                Err(e) => {
                    return Err(format!("failed to stat parent '{}': {}", rel, e));
                }
            }
        }

        // Verify visible root and visible parents
        source.verify_visible_root()?;
        for pin in &parents {
            pin.root.verify_visible_root()?;
        }

        let plan = Plan {
            revision: approved_revision,
            rows,
            source_root_path,
            source_root_dev,
            source_root_inode,
            expected_selected,
            expected_rules,
            parents,
        };

        // Check package/source proof again before returning; no effects.
        package.verify(producer)?;
        plan.verify_current(producer)?;

        Ok(plan)
    }

    pub(crate) fn verify_locations(&self, producer: &Prepared) -> Result<(), String> {
        let source = &producer.state.source;
        // Verify source root binding
        if source.path != self.source_root_path {
            return Err("source root path mismatch".to_string());
        }
        if source.dev != self.source_root_dev || source.inode != self.source_root_inode {
            return Err("source root dev/inode mismatch".to_string());
        }
        source.verify_visible_root()?;

        // Verify all held parent roots visibility and identity
        for pin in &self.parents {
            pin.root.verify_visible_root()?;
        }

        Ok(())
    }

    pub(crate) fn verify_current(&self, producer: &Prepared) -> Result<(), String> {
        self.verify_locations(producer)?;

        let source = &producer.state.source;

        // Read and verify expected selected map
        for (path, expected_snap) in &self.expected_selected {
            let actual = source.read(path, MAX_CAPTURE_PER_FILE)?;
            if &actual != expected_snap {
                return Err(format!(
                    "expected selected snapshot mismatch for '{}'",
                    path
                ));
            }
        }

        // Read and verify expected rules map
        for (path, expected_snap) in &self.expected_rules {
            let actual = source.read(path, MAX_CAPTURE_PER_FILE)?;
            match actual {
                Some(ref s) if s == expected_snap => {}
                _ => {
                    return Err(format!("expected rule snapshot mismatch for '{}'", path));
                }
            }
        }

        // Final visible root and parent check
        self.verify_locations(producer)?;

        Ok(())
    }

    pub(crate) fn record(
        &mut self,
        producer: &Prepared,
        path: &str,
        new: Option<FileSnapshot>,
    ) -> Result<(), String> {
        // Unknown paths rejected
        let row = self
            .rows
            .iter()
            .find(|r| r.path == path)
            .ok_or_else(|| format!("path '{}' not found in approved rows", path))?;

        // Validate provided `new` matches approved after bytes/hash/mode/absence
        match (&row.after, &new) {
            (None, None) => {}
            (Some(exp_after), Some(provided)) => {
                if exp_after.bytes != provided.bytes
                    || exp_after.sha256 != provided.sha256
                    || (exp_after.mode & 0o7777) != (provided.mode & 0o7777)
                {
                    return Err(format!(
                        "provided new snapshot does not match approved after for '{}'",
                        path
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "mismatch between approved after and provided new existence for '{}'",
                    path
                ));
            }
        }

        self.verify_locations(producer)?;

        let source = &producer.state.source;

        // Require all OTHER expected selected/rule snapshots unchanged
        for (sel_path, expected_snap) in &self.expected_selected {
            if sel_path == path {
                continue;
            }
            let actual = source.read(sel_path, MAX_CAPTURE_PER_FILE)?;
            if &actual != expected_snap {
                return Err(format!(
                    "concurrent or unexpected drift on selected path '{}'",
                    sel_path
                ));
            }
        }

        for (rule_path, expected_snap) in &self.expected_rules {
            if rule_path == path {
                continue;
            }
            let actual = source.read(rule_path, MAX_CAPTURE_PER_FILE)?;
            match actual {
                Some(ref s) if s == expected_snap => {}
                _ => {
                    return Err(format!(
                        "concurrent or unexpected drift on rule path '{}'",
                        rule_path
                    ));
                }
            }
        }

        // Reread actual target and require full equality to provided own after snapshot/absence
        let actual_target = source.read(path, MAX_CAPTURE_PER_FILE)?;
        if actual_target != new {
            return Err(format!(
                "reread target '{}' snapshot does not match provided new snapshot",
                path
            ));
        }

        // Verify visible root and visible parents again
        self.verify_locations(producer)?;

        // Update expected entry in expected_selected
        self.expected_selected.insert(path.to_string(), new);

        Ok(())
    }
}

fn add_ancestors(relative_path: &str, set: &mut BTreeSet<String>) {
    let segments: Vec<&str> = relative_path.split('/').collect();
    if segments.len() <= 1 {
        return;
    }
    let mut current = String::new();
    for segment in &segments[..segments.len() - 1] {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(segment);
        set.insert(current.clone());
    }
}
