// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Public project selection and writable-scope admission.
//!
//! Admission rules live in sky::admission. This adapter captures actual file snapshots.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use sky::native_fs::{FileSnapshot, Root};

use sky::admission::{self, excluded_component, is_media_file};
pub use sky::admission::{MAX_TASK_CHARS, parse_command, validate_input};
pub use sky::candidate_delivery::{MAX_FILE, MAX_FILES, MAX_TOTAL};

/// Launcher-local Unicode casefold completion for the security projection.
/// contract.rs already lowercases and handles the expansion characters used by
/// older callers. Python's str.casefold additionally folds the Greek sigma
/// class and several simple compatibility aliases; keep those aliases here
/// when comparing launcher paths.
fn launcher_security_name_fold(name: &str) -> String {
    sky::contract::security_name_fold(name)
        .chars()
        .map(|ch| match ch {
            'µ' => 'μ',
            'ς' => 'σ',
            'ϐ' => 'β',
            'ϑ' => 'θ',
            'ϕ' => 'φ',
            'ϖ' => 'π',
            'ϰ' => 'κ',
            'ϱ' => 'ρ',
            'ϵ' => 'ε',
            other => other,
        })
        .collect()
}

pub struct Selection {
    pub files: BTreeMap<String, FileSnapshot>,
    scoped: bool,
    pub(super) track_work_inputs: bool,
    exclude_media: bool,
    build: Vec<String>,
}

type SourceFingerprint = (String, u32, u64, u64);

impl Selection {
    pub(super) fn source_text(&self, name: &str) -> Result<&str, String> {
        let file = self.files.get(name).ok_or("Missing source file")?;
        std::str::from_utf8(&file.bytes).map_err(|_| "Expected UTF-8 source".into())
    }

    pub(super) fn unique_match(&self, names: &[String], literal: &str) -> Result<String, String> {
        let mut target = None;
        for name in names {
            let text = self.source_text(name)?;
            if text.contains(literal) && target.replace(name).is_some() {
                return Err("Multiple files match edit_contains; use a more specific literal or exact paths".into());
            }
        }
        target
            .cloned()
            .ok_or_else(|| "No file matches edit_contains; pass exact paths".into())
    }

    pub fn verify_source(&self, project: &Path, root: &Root) -> Result<(), String> {
        if let Some(reason) = self.source_change(project, root, &[])? {
            return Err(format!("{reason}; refusing apply"));
        }
        Ok(())
    }

    /// A mismatch is observed drift. A read or traversal failure leaves drift unknown.
    pub fn source_change(
        &self,
        project: &Path,
        root: &Root,
        creates: &[String],
    ) -> Result<Option<String>, String> {
        if !self.tree_names_match(project, &[], &[])? {
            return Ok(Some("Selected source paths changed during run".into()));
        }
        for (name, before) in &self.files {
            let current = root.read(name, MAX_FILE as usize)?;
            if !current.is_some_and(|file| file.sha256 == before.sha256 && file.mode == before.mode)
            {
                return Ok(Some(format!("Source changed during run: {name}")));
            }
        }
        for name in creates {
            if root.read(name, MAX_FILE as usize)?.is_some() {
                return Ok(Some(format!(
                    "Create destination appeared during run: {name}"
                )));
            }
        }
        Ok(None)
    }

    /// Late whole-source validation after an apply write loop. Existing files
    /// must retain their baseline mode; intentionally written files must have
    /// the candidate bytes, while read-only and unscoped files are unchanged.
    ///
    /// BUG 5 fix: a single pass over the tree can be bypassed by a mutation that
    /// lands after a file was checked but while the scan of the remaining tree is
    /// still in progress — the file is never revisited, so the corruption is
    /// adopted into the "verified" success. Run the pass twice back-to-back and
    /// require both passes to agree with the expected baseline AND with each
    /// other, so a mutation that persists (the realistic case) is caught on the
    /// second pass.
    ///
    /// Residual: the two passes are still not atomic with the live tree. A
    /// mutation that is applied and reverted entirely inside one pass's per-file
    /// gap, or timed to fall in the matching position of both passes, can still
    /// slip through. That window is irreducible without freezing the source tree.
    pub fn verify_applied_source(
        &self,
        project: &Path,
        root: &Root,
        writable: &[String],
        creates: &[String],
        candidates: &BTreeMap<String, FileSnapshot>,
    ) -> Result<(), String> {
        let first = self.applied_source_pass(project, root, writable, creates, candidates)?;
        let second = self.applied_source_pass(project, root, writable, creates, candidates)?;
        if first != second {
            return Err("Source changed during late validation; refusing success".into());
        }
        Ok(())
    }

    /// One whole-source consistency pass. Returns a per-file fingerprint
    /// (content hash, mode, dev/inode) so two passes can be compared for stability.
    fn applied_source_pass(
        &self,
        project: &Path,
        root: &Root,
        writable: &[String],
        creates: &[String],
        candidates: &BTreeMap<String, FileSnapshot>,
    ) -> Result<BTreeMap<String, SourceFingerprint>, String> {
        let created: Vec<_> = creates
            .iter()
            .filter(|name| candidates.contains_key(*name))
            .cloned()
            .collect();
        let deleted: Vec<_> = writable
            .iter()
            .filter(|name| self.files.contains_key(*name) && !candidates.contains_key(*name))
            .cloned()
            .collect();
        if !self.tree_names_match(project, &created, &deleted)? {
            return Err("Selected source paths changed during apply; refusing success".into());
        }
        let mut observed = BTreeMap::new();
        for (name, before) in &self.files {
            if deleted.contains(name) {
                if root.read(name, MAX_FILE as usize)?.is_some() {
                    return Err(format!(
                        "Deleted source file reappeared during apply: {name}"
                    ));
                }
                continue;
            }
            let expected_sha = candidates
                .get(name)
                .map_or(&before.sha256, |candidate| &candidate.sha256);
            let current = root
                .read(name, MAX_FILE as usize)?
                .ok_or_else(|| format!("Source file disappeared during apply: {name}"))?;
            if &current.sha256 != expected_sha || current.mode != before.mode {
                return Err(format!(
                    "Source changed during apply; refusing success: {name}"
                ));
            }
            observed.insert(
                name.clone(),
                (
                    current.sha256.clone(),
                    current.mode,
                    current.dev,
                    current.inode,
                ),
            );
        }
        for name in creates {
            let Some(candidate) = candidates.get(name) else {
                if root.read(name, MAX_FILE as usize)?.is_some() {
                    return Err(format!(
                        "Unused create destination appeared during apply: {name}"
                    ));
                }
                continue;
            };
            let current = root
                .read(name, MAX_FILE as usize)?
                .ok_or_else(|| format!("Created file disappeared during apply: {name}"))?;
            if current.sha256 != candidate.sha256
                || current.mode != sky::candidate_delivery::NEW_OUTPUT_MODE
            {
                return Err(format!(
                    "Created file changed during apply; refusing success: {name}"
                ));
            }
            observed.insert(
                name.clone(),
                (
                    current.sha256.clone(),
                    current.mode,
                    current.dev,
                    current.inode,
                ),
            );
        }
        Ok(observed)
    }

    fn tree_names_match(
        &self,
        project: &Path,
        created: &[String],
        deleted: &[String],
    ) -> Result<bool, String> {
        // Work selects the entire Inputs tree, even when it was initially empty.
        // Ordinary scoped runs only promise to track explicitly selected names.
        if self.track_work_inputs {
            let mut names = super::work::input_names(project)?;
            names.sort();
            return Ok(names
                .iter()
                .eq(self.files.keys().filter(|name| name.starts_with("Inputs/"))));
        }
        if self.scoped {
            return Ok(true);
        }
        let mut names = Vec::new();
        walk_filtered(project, "", &mut names, 0, self.exclude_media)?;
        names.extend(
            self.build
                .iter()
                .filter(|name| !deleted.contains(*name))
                .cloned(),
        );
        names.sort();
        let mut expected: Vec<String> = self
            .files
            .keys()
            .filter(|name| !deleted.contains(*name))
            .cloned()
            .collect();
        expected.extend(
            created
                .iter()
                .filter(|name| !(self.exclude_media && is_media_file(name)))
                .cloned(),
        );
        expected.sort();
        expected.dedup();
        Ok(names == expected)
    }

    pub fn snapshot_scope(&self) -> &'static str {
        if self.scoped {
            "explicit"
        } else if self.exclude_media {
            "project-without-media"
        } else {
            "project"
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    pub fn baselines(&self) -> BTreeMap<String, String> {
        self.files
            .iter()
            .map(|(k, v)| (k.clone(), v.sha256.clone()))
            .collect()
    }
}

pub struct Scope {
    pub creates: Vec<String>,
    pub writable: Vec<String>,
}

/// Mirrors the portable `relative()` boundary in `general_project.py`.
pub fn validate_relative(name: &str) -> Result<(), String> {
    validate_input(name, false)
}

pub(super) fn walk(
    project: &Path,
    relative: &str,
    out: &mut Vec<String>,
    depth: usize,
) -> Result<(), String> {
    walk_filtered(project, relative, out, depth, false)
}

fn walk_filtered(
    project: &Path,
    relative: &str,
    out: &mut Vec<String>,
    depth: usize,
    media: bool,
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
        if excluded_component(&name) {
            continue;
        }
        let child_rel = if relative.is_empty() {
            name.clone()
        } else {
            format!("{relative}/{name}")
        };
        validate_relative(&child_rel)?;
        let meta = fs::symlink_metadata(dir.join(&name))
            .map_err(|e| format!("cannot inspect '{child_rel}': {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("Symlink path forbidden: {child_rel}"));
        }
        if meta.is_dir() {
            walk_filtered(project, &child_rel, out, depth + 1, media)?;
        } else if meta.is_file() {
            if media && is_media_file(&name) {
                continue;
            }
            out.push(child_rel);
            if out.len() > MAX_FILES {
                return Err("Repository snapshot file-count limit exceeded".into());
            }
        } else {
            return Err(format!(
                "Only ordinary project files are supported: {child_rel}"
            ));
        }
    }
    Ok(())
}

pub fn select(project: &Path, input_names: Option<&[String]>) -> Result<Selection, String> {
    select_with(project, input_names, false, &[])
}

pub fn select_with(
    project: &Path,
    input_names: Option<&[String]>,
    media: bool,
    build: &[String],
) -> Result<Selection, String> {
    select_for_task(project, input_names, &[], media, build)
}

pub fn select_for_task(
    project: &Path,
    input_names: Option<&[String]>,
    writes: &[String],
    media: bool,
    build: &[String],
) -> Result<Selection, String> {
    if media && input_names.is_some() {
        return Err("--exclude-media conflicts with --scoped".into());
    }
    let mut build = build.to_vec();
    build.sort();
    build.dedup();
    for name in &build {
        validate_input(name, true)?;
        if !name
            .rsplit_once('/')
            .is_some_and(|(parent, _)| parent.split('/').any(|s| s.eq_ignore_ascii_case("build")))
        {
            return Err("--include-build-file requires an exact path below build/".into());
        }
    }
    let project =
        fs::canonicalize(project).map_err(|e| format!("--project does not resolve: {e}"))?;
    if !project.is_dir() {
        return Err("--project must be a directory".into());
    }
    let mut names = Vec::new();
    match input_names {
        Some(names_in) => {
            let mut seen = BTreeSet::new();
            for name in names_in {
                // Scoped writes are selected as inputs before validate_scope runs.
                validate_input(name, build.contains(name)).map_err(|error| {
                    if writes.contains(name) {
                        format!("Invalid --write path {name:?}: {error}")
                    } else {
                        error
                    }
                })?;
                if !seen.insert(name.clone()) {
                    continue;
                }
                let meta = fs::symlink_metadata(project.join(name)).map_err(|_| {
                    if writes.contains(name) {
                        admission::missing_write_path(name)
                    } else {
                        format!("Scoped input file is missing: {name}")
                    }
                })?;
                if meta.file_type().is_symlink() {
                    return Err(format!("Scoped input is a symlink: {name}"));
                }
                if !meta.is_file() {
                    return Err(format!("Scoped input is not a regular file: {name}"));
                }
                names.push(name.clone());
            }
            names.sort();
        }
        None => walk_filtered(&project, "", &mut names, 0, media)?,
    }
    names.extend(build.iter().cloned());
    names.sort();
    names.dedup();
    if names.is_empty() {
        return Err("No selected project files".into());
    }
    if names.len() > MAX_FILES {
        return Err(format!(
            "Repository snapshot file-count limit exceeded: at least {} selected files (limit: {}).",
            names.len(),
            MAX_FILES
        ));
    }

    let root = Root::open(&project)?;
    let mut files = BTreeMap::new();
    let mut folded = BTreeSet::new();
    let mut total: u64 = 0;
    for name in names {
        let meta = fs::symlink_metadata(project.join(&name))
            .map_err(|_| format!("cannot inspect scoped input '{name}'"))?;
        if meta.len() > MAX_FILE {
            return Err(format!(
                "Repository snapshot per-file limit exceeded: {name:?} is {} bytes (limit: {} bytes).",
                meta.len(),
                MAX_FILE
            ));
        }
        let fold = launcher_security_name_fold(&name);
        if !folded.insert(fold) {
            return Err("Case-colliding project paths".into());
        }
        let snapshot = root
            .read(&name, MAX_FILE as usize)?
            .ok_or_else(|| format!("Selected file disappeared: {name}"))?;
        if snapshot.mode & 0o7000 != 0 {
            return Err(format!("Special mode on selected file: {name}"));
        }
        total = total.saturating_add(snapshot.bytes.len() as u64);
        if total > MAX_TOTAL {
            return Err(format!(
                "Repository snapshot total-size limit exceeded: at least {total} bytes (limit: {} bytes).",
                MAX_TOTAL
            ));
        }
        files.insert(name, snapshot);
    }
    Ok(Selection {
        files,
        scoped: input_names.is_some(),
        track_work_inputs: false,
        exclude_media: media,
        build,
    })
}

/// Validates `--write`/`--create` against the selected snapshot.
pub fn validate_scope(
    project: &Path,
    selection: &Selection,
    writes_in: &[String],
    creates_in: &[String],
    scoped: bool,
) -> Result<Scope, String> {
    let mut writes = BTreeSet::new();
    for path in writes_in {
        admission::validate_scope_path(path, "--write")?;
        if !selection.files.contains_key(path) {
            return Err(admission::missing_write_path(path));
        }
        writes.insert(path.clone());
    }
    let mut creates = BTreeSet::new();
    let mut occupied = BTreeSet::new();
    let mut input_dirs = BTreeSet::new();
    if !creates_in.is_empty() {
        occupied.extend(
            selection
                .files
                .keys()
                .map(|name| launcher_security_name_fold(name)),
        );
        if scoped {
            input_dirs =
                sky::candidate_delivery::input_directories(project, selection.files.keys());
        }
    }
    for path in creates_in {
        if !creates.insert(path.clone()) {
            continue;
        }
        admission::validate_scope_path(path, "--create")?;
        let fold = launcher_security_name_fold(path);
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
    }
    admission::validate_writable_count(writes.len() + creates.len())?;
    if writes.iter().any(|w| creates.contains(w)) {
        return Err("A path cannot be both --write and --create".into());
    }
    let writes: Vec<String> = writes.into_iter().collect();
    let creates: Vec<String> = creates.into_iter().collect();
    let mut writable: Vec<String> = writes.iter().chain(creates.iter()).cloned().collect();
    writable.sort();
    Ok(Scope { creates, writable })
}

/// Splits a check with POSIX shell quoting rules, matching `shlex.split`.
pub fn validate_task(task: &str) -> Result<(), String> {
    if !sky::admission::valid_task(task) {
        return Err(format!(
            "Task must contain 1-{MAX_TASK_CHARS} Unicode characters of nonblank text, without NUL"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_read_authorizes_creates_in_ancestors_only() {
        let temp = super::super::util::TempDir::new().unwrap();
        let project = temp.path();
        fs::create_dir_all(project.join("src/sub")).unwrap();
        fs::create_dir(project.join("other")).unwrap();
        fs::write(project.join("src/sub/data.txt"), b"hello").unwrap();
        let selection = select(project, Some(&["src/sub/data.txt".into()])).unwrap();
        for name in ["src/sub/new.txt", "src/out.txt", "out.txt"] {
            validate_scope(project, &selection, &[], &[name.into()], true).unwrap();
        }
        assert!(validate_scope(project, &selection, &[], &["other/out.txt".into()], true).is_err());
    }

    #[test]
    fn edit_only_scope_still_requires_selected_writes() {
        let temp = super::super::util::TempDir::new().unwrap();
        fs::write(temp.path().join("input.txt"), b"input").unwrap();
        let selection = select(temp.path(), Some(&["input.txt".into()])).unwrap();
        assert!(validate_scope(temp.path(), &selection, &["input.txt".into()], &[], true).is_ok());
        assert!(
            validate_scope(temp.path(), &selection, &["missing.txt".into()], &[], true).is_err()
        );
    }

    #[test]
    fn work_tracks_new_inputs_before_and_after_publication_only() {
        let temp = super::super::util::TempDir::new().unwrap();
        let project = temp.path();
        fs::create_dir_all(project.join("Inputs/nested")).unwrap();
        fs::write(project.join("TASK.md"), "sum").unwrap();
        let root = Root::open(project).unwrap();
        let mut selection = select(project, Some(&["TASK.md".into()])).unwrap();
        for path in ["Inputs/order.txt", "Inputs/nested/order.txt"] {
            fs::write(project.join(path), "4").unwrap();
            selection.track_work_inputs = false;
            selection.verify_source(project, &root).unwrap();
            selection.track_work_inputs = true;
            assert!(selection.verify_source(project, &root).is_err());
            assert!(
                selection
                    .verify_applied_source(project, &root, &[], &[], &BTreeMap::new())
                    .is_err()
            );
            fs::remove_file(project.join(path)).unwrap();
        }
        fs::write(project.join("Result-old.md"), "unrelated").unwrap();
        selection.verify_source(project, &root).unwrap();
        selection
            .verify_applied_source(project, &root, &[], &[], &BTreeMap::new())
            .unwrap();
    }

    #[test]
    fn filtered_tree_still_verifies_explicitly_created_media() {
        let temp = super::super::util::TempDir::new().unwrap();
        let project = temp.path();
        fs::write(project.join("input.txt"), b"input").unwrap();
        fs::write(project.join("unselected.png"), b"old media").unwrap();
        let selection = select_with(project, None, true, &[]).unwrap();
        let names = vec!["chart.PNG".into()];
        fs::write(project.join("chart.PNG"), b"verified").unwrap();
        super::super::util::set_mode(&project.join("chart.PNG"), 0o644).unwrap();
        let root = Root::open(project).unwrap();
        let candidate = root.read("chart.PNG", MAX_FILE as usize).unwrap().unwrap();
        let candidates = BTreeMap::from([("chart.PNG".into(), candidate)]);
        selection
            .verify_applied_source(project, &root, &names, &names, &candidates)
            .unwrap();
        fs::write(project.join("chart.PNG"), b"changed").unwrap();
        assert!(
            selection
                .verify_applied_source(project, &root, &names, &names, &candidates)
                .is_err()
        );
    }

    #[test]
    fn selection_metadata_records_scope_and_engine() {
        use super::super::engine::Engine;
        let temp = super::super::util::TempDir::new().unwrap();
        let project = temp.path();
        fs::write(project.join("data.txt"), b"input").unwrap();
        let names = ["data.txt".into()];
        for (explicit, filter, scope) in [
            (None, false, "project"),
            (None, true, "project-without-media"),
            (Some(names.as_slice()), false, "explicit"),
        ] {
            let selection = select_with(project, explicit, filter, &[]).unwrap();
            for (engine, dependencies) in [
                (Engine::Host, "local host toolchain"),
                (Engine::NativeMacos, "local macOS toolchain"),
                (Engine::Docker, "operator-pinned image; offline at runtime"),
                (Engine::Podman, "operator-pinned image; offline at runtime"),
            ] {
                let row = super::super::contract::selection_document(
                    project,
                    &[],
                    selection.snapshot_scope(),
                    &[],
                    engine,
                );
                assert_eq!(row.get("snapshot_scope").unwrap().as_str(), Some(scope));
                assert_eq!(
                    row.get("execution_engine").unwrap().as_str(),
                    Some(engine.name())
                );
                assert_eq!(
                    row.get("dependency_source").unwrap().as_str(),
                    Some(dependencies)
                );
            }
        }
    }

    #[test]
    fn relative_boundary_matches_public_rules() {
        assert!(validate_relative("answer.md").is_ok());
        assert!(validate_relative("src/main.rs").is_ok());
        assert!(validate_relative("../secret").is_err());
        assert!(validate_relative(".env").is_err());
        assert!(validate_relative("node_modules/x.js").is_err());
        assert!(validate_relative("C:evil.txt").is_err());
        assert!(validate_relative("trailing. ").is_err());
        assert!(validate_relative("trailing.").is_err());
        assert!(validate_relative("trailing ").is_err());
        assert!(validate_relative("CON").is_err());
        assert!(validate_relative("dir/lpt1.txt").is_err());
    }

    #[test]
    fn launcher_casefold_covers_sigma_and_compatibility_aliases() {
        assert_eq!(launcher_security_name_fold("Σςσ"), "σσσ");
        assert_eq!(launcher_security_name_fold("µ"), "μ");
        assert_eq!(launcher_security_name_fold("ϐ"), "β");
    }

    #[test]
    fn command_split_preserves_raw_argv() {
        let argv = parse_command(
            r#"python3 -I -B -c "from pathlib import Path; assert Path('answer.md').read_text().strip()=='OK'""#,
        )
        .unwrap();
        assert_eq!(&argv[..4], ["python3", "-I", "-B", "-c"]);
        assert!(argv[4].contains("answer.md"));
        assert_eq!(
            parse_command(r#"python3 -c "print('\n')""#).unwrap()[2],
            r"print('\n')"
        );
    }

    #[test]
    fn command_rejects_shell_metacharacter_basename() {
        assert!(parse_command("sh -c 'echo ok'").is_ok());
        assert!(parse_command("/bin/sh -c 'echo ok'").is_err());
        assert!(parse_command("'unterminated").is_err());
    }

    #[test]
    fn task_is_bounded() {
        assert!(validate_task("write OK").is_ok());
        assert!(validate_task("   ").is_err());
        assert!(validate_task(&"x".repeat(1001)).is_err());
    }
}
