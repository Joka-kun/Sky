// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::attach::{
    CANCELLED, INVALID_NATIVE_ATTACH, NATIVE_ATTACH_BOUNDS, check_argv_bounds, check_boot_uuid,
    check_capture_bounds, check_capture_metadata, check_context_bounds,
};
use super::cleanup::INVALID_NATIVE_SCOPE;
use super::creation::{
    NativeCreationAttempt, NativeCreationIntent, NativeCreationRequest, NativeCreationTaskCapture,
    native_creation_attempt_claim, native_creation_intent_write, native_creation_task_collect,
    validate_task_bounds,
};
use super::scope::compute_boundary_digest;
use super::{Capture, GuestRole, guest_probe};

use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "macos")]
use std::fs::File;
#[cfg(target_os = "macos")]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

/// Keep the v1 length prefixes and byte order shared by staging and receipt validation.
/// Hash borrowed file contents directly instead of building a second copy of the stage.
pub(super) fn selected_stage_digest<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a crate::native_fs::FileSnapshot)>,
) -> String {
    use std::fmt::Write;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    hash.update(b"SKY_SELECTED_STAGE_V1");
    for (path, file) in files {
        hash.update(&(path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
        hash.update(&(file.bytes.len() as u64).to_le_bytes());
        hash.update(&file.bytes);
        hash.update(&file.mode.to_le_bytes());
    }
    let mut result = String::with_capacity(64);
    for byte in hash.finish().as_ref() {
        write!(result, "{byte:02x}").expect("writing to a String cannot fail");
    }
    result
}

#[cfg(test)]
#[test]
fn selected_stage_digest_matches_v1_encoding() {
    let a = crate::native_fs::FileSnapshot {
        bytes: vec![0, 0xff, 42],
        sha256: String::new(),
        mode: 0o755,
        dev: 1,
        inode: 2,
    };
    let b = crate::native_fs::FileSnapshot {
        bytes: Vec::new(),
        sha256: String::new(),
        mode: 0o600,
        dev: 1,
        inode: 3,
    };
    let files = [("a/тест", &a), ("z", &b)];
    let mut legacy = b"SKY_SELECTED_STAGE_V1".to_vec();
    for (path, file) in files {
        legacy.extend_from_slice(&(path.len() as u64).to_le_bytes());
        legacy.extend_from_slice(path.as_bytes());
        legacy.extend_from_slice(&(file.bytes.len() as u64).to_le_bytes());
        legacy.extend_from_slice(&file.bytes);
        legacy.extend_from_slice(&file.mode.to_le_bytes());
    }
    assert_eq!(selected_stage_digest(files), crate::sha256::hex(&legacy));
    assert_ne!(
        selected_stage_digest(files),
        selected_stage_digest(files.into_iter().rev())
    );
}

pub(crate) struct NativeStageFile<'a> {
    pub(crate) path: &'a str,
    pub(crate) snapshot: &'a crate::native_fs::FileSnapshot,
}

pub(crate) struct NativeStageSnapshot<'a> {
    pub(super) source: &'a crate::native_fs::Root,
    shared: &'a crate::native_fs::Root,
    run_root: crate::native_fs::Root,
    work_root: crate::native_fs::Root,
    parent_roots: Vec<crate::native_fs::Root>,
    pub(super) selected_paths: Vec<String>,
    pub(super) original_snapshots: Vec<crate::native_fs::FileSnapshot>,
    pub(super) copied_snapshots: Vec<crate::native_fs::FileSnapshot>,
    boundary_digest: [u8; 32],
    pub(super) content_digest: String,
    identity: RootIdentity,
}

#[derive(Clone, Copy)]
struct RootIdentity {
    expected_uid: u32,
    expected_gid: u32,
    source_dev: u64,
    source_inode: u64,
    shared_dev: u64,
    shared_inode: u64,
}

const KIND_FILE: u8 = 1;
const KIND_PARENT: u8 = 2;

pub(super) fn validate_raw_lexical_path(p: &Path) -> Result<(), &'static str> {
    let raw = match p.as_os_str().to_str() {
        Some(s) => s,
        None => return Err(INVALID_NATIVE_SCOPE),
    };
    if raw.is_empty() || raw.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if raw.contains('\\') || raw.chars().any(|c| c.is_control()) {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if crate::private_state::validate_lexical_path(p).is_err() {
        return Err(INVALID_NATIVE_SCOPE);
    }
    Ok(())
}

pub(super) fn check_root_meta(
    root: &crate::native_fs::Root,
    expected_uid: u32,
    expected_gid: u32,
    must_be_0700: bool,
) -> Result<(), &'static str> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (root, expected_uid, expected_gid, must_be_0700);
        Err(super::attach::UNSUPPORTED_PLATFORM)
    }
    #[cfg(target_os = "macos")]
    {
        let cloned_fd = match root.fd.try_clone() {
            Ok(f) => f,
            Err(_) => return Err(INVALID_NATIVE_SCOPE),
        };
        let f = File::from(cloned_fd);
        let meta = match f.metadata() {
            Ok(m) => m,
            Err(_) => return Err(INVALID_NATIVE_SCOPE),
        };
        if !meta.is_dir() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if meta.dev() != root.dev || meta.ino() != root.inode {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if meta.uid() != expected_uid || meta.gid() != expected_gid {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if must_be_0700 {
            let perm = meta.permissions().mode();
            if (perm & 0o7777) != 0o700 {
                return Err(INVALID_NATIVE_SCOPE);
            }
        }
        Ok(())
    }
}

fn verify_all_held_roots(
    source: &crate::native_fs::Root,
    shared: &crate::native_fs::Root,
    run: Option<&crate::native_fs::Root>,
    work: Option<&crate::native_fs::Root>,
    parents: &[crate::native_fs::Root],
    identity: RootIdentity,
) -> Result<(), &'static str> {
    let RootIdentity {
        expected_uid,
        expected_gid,
        source_dev,
        source_inode,
        shared_dev,
        shared_inode,
    } = identity;
    if source.verify_visible_root().is_err() {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if source.dev != source_dev || source.inode != source_inode {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if shared.verify_visible_root().is_err() {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if shared.dev != shared_dev || shared.inode != shared_inode {
        return Err(INVALID_NATIVE_SCOPE);
    }
    check_root_meta(shared, expected_uid, expected_gid, true)?;

    let mut seen_dirs = BTreeSet::new();
    seen_dirs.insert((source.dev, source.inode));
    if !seen_dirs.insert((shared.dev, shared.inode)) {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if let Some(r) = run {
        if r.verify_visible_root().is_err() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        check_root_meta(r, expected_uid, expected_gid, true)?;
        if !seen_dirs.insert((r.dev, r.inode)) {
            return Err(INVALID_NATIVE_SCOPE);
        }
    }

    if let Some(w) = work {
        if w.verify_visible_root().is_err() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        check_root_meta(w, expected_uid, expected_gid, true)?;
        if !seen_dirs.insert((w.dev, w.inode)) {
            return Err(INVALID_NATIVE_SCOPE);
        }
    }

    for p in parents {
        if p.verify_visible_root().is_err() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        check_root_meta(p, expected_uid, expected_gid, true)?;
        if !seen_dirs.insert((p.dev, p.inode)) {
            return Err(INVALID_NATIVE_SCOPE);
        }
    }

    Ok(())
}

fn sync_root_dir(root: &crate::native_fs::Root) -> Result<(), &'static str> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = root;
        Err(super::attach::UNSUPPORTED_PLATFORM)
    }
    #[cfg(target_os = "macos")]
    {
        let cloned_fd = match root.fd.try_clone() {
            Ok(f) => f,
            Err(_) => return Err(INVALID_NATIVE_SCOPE),
        };
        let f = File::from(cloned_fd);
        if f.sync_all().is_err() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        Ok(())
    }
}

pub(crate) fn native_stage_prepare<'a>(
    source: &'a crate::native_fs::Root,
    shared: &'a crate::native_fs::Root,
    home: &Path,
    context: &crate::oci_roles::Context<'_>,
    argv: &[&str],
    files: &[NativeStageFile<'_>],
) -> Result<NativeStageSnapshot<'a>, &'static str> {
    validate_raw_lexical_path(home)?;
    validate_raw_lexical_path(&source.path)?;
    validate_raw_lexical_path(&shared.path)?;

    check_context_bounds(context)?;
    check_argv_bounds(argv)?;

    if context.timeout_seconds < 40 || context.timeout_seconds > 3600 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let shared_path_str = match shared.path.to_str() {
        Some(s) => s,
        None => return Err(INVALID_NATIVE_SCOPE),
    };
    if shared_path_str != context.host_stage {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if source.path == shared.path
        || source.path.starts_with(&shared.path)
        || shared.path.starts_with(&source.path)
    {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if source.dev == shared.dev && source.inode == shared.inode {
        return Err(INVALID_NATIVE_SCOPE);
    }

    crate::oci_roles::plan_with_budget(context, crate::oci_roles::Role::Create { argv })?;

    let boundary_digest = compute_boundary_digest(home, context, argv)?;

    let identity = RootIdentity {
        source_dev: source.dev,
        source_inode: source.inode,
        shared_dev: shared.dev,
        shared_inode: shared.inode,
        expected_uid: context.host_uid,
        expected_gid: context.host_gid,
    };

    verify_all_held_roots(source, shared, None, None, &[], identity)?;

    if files.is_empty() || files.len() > 1023 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let mut fold_map: BTreeMap<String, (String, u8)> = BTreeMap::new();
    let mut necessary_parents: BTreeSet<String> = BTreeSet::new();

    let mut prev_path: Option<&str> = None;
    let mut total_bytes: usize = 0;

    for entry in files {
        let p = entry.path;
        if let Some(prev) = prev_path
            && p <= prev
        {
            return Err(INVALID_NATIVE_SCOPE);
        }
        prev_path = Some(p);

        if p.is_empty() || p.len() > 1024 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        if crate::contract::validate_path_syntax(p, false).is_err() {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let snap = entry.snapshot;
        if snap.bytes.len() > crate::file_state::MAX_CAPTURE_PER_FILE {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        total_bytes = match total_bytes.checked_add(snap.bytes.len()) {
            Some(sum) => sum,
            None => return Err(NATIVE_ATTACH_BOUNDS),
        };
        if total_bytes > crate::file_state::MAX_CAPTURE_TOTAL {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        if snap.mode > 0o777 || (snap.mode & 0o400) == 0 {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if snap.sha256.len() != 64
            || !snap
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if snap.sha256 != crate::sha256::hex(&snap.bytes) {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let parts: Vec<&str> = p.split('/').collect();
        if parts.is_empty() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        for i in 1..parts.len() {
            let parent_path = parts[..i].join("/");
            necessary_parents.insert(parent_path);
        }
    }

    for parent in &necessary_parents {
        let folded_parent = crate::contract::security_name_fold(parent);
        if let Some((existing_orig, kind)) = fold_map.get(&folded_parent) {
            if *kind != KIND_PARENT || existing_orig != parent {
                return Err(INVALID_NATIVE_SCOPE);
            }
        } else {
            fold_map.insert(folded_parent, (parent.clone(), KIND_PARENT));
        }
    }

    for entry in files {
        let p = entry.path;
        let folded_file = crate::contract::security_name_fold(p);
        if fold_map.contains_key(&folded_file) {
            return Err(INVALID_NATIVE_SCOPE);
        }
        fold_map.insert(folded_file, (p.to_string(), KIND_FILE));
    }

    let total_tree_entries = match files
        .len()
        .checked_add(necessary_parents.len())
        .and_then(|sum| sum.checked_add(1))
    {
        Some(t) => t,
        None => return Err(NATIVE_ATTACH_BOUNDS),
    };
    if total_tree_entries > 1024 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let mut parent_list: Vec<String> = necessary_parents.into_iter().collect();
    parent_list.sort_by(|a, b| {
        let count_a = a.matches('/').count();
        let count_b = b.matches('/').count();
        count_a.cmp(&count_b).then_with(|| a.cmp(b))
    });

    for entry in files {
        let live_read = match source.read(entry.path, crate::file_state::MAX_CAPTURE_PER_FILE) {
            Ok(Some(r)) => r,
            _ => return Err(INVALID_NATIVE_SCOPE),
        };
        if &live_read != entry.snapshot {
            return Err(INVALID_NATIVE_SCOPE);
        }
    }

    let content_digest =
        selected_stage_digest(files.iter().map(|entry| (entry.path, entry.snapshot)));

    let selected_paths: Vec<String> = files.iter().map(|f| f.path.to_string()).collect();
    let original_snapshots: Vec<crate::native_fs::FileSnapshot> =
        files.iter().map(|f| (*f.snapshot).clone()).collect();
    let mut copied_snapshots: Vec<crate::native_fs::FileSnapshot> = Vec::with_capacity(files.len());
    let mut parent_roots: Vec<crate::native_fs::Root> = Vec::with_capacity(parent_list.len());

    let run_leaf = format!("run-{}", context.nonce);
    let run_path = shared.path.join(run_leaf);
    let work_path = run_path.join("work");

    verify_all_held_roots(source, shared, None, None, &parent_roots, identity)?;
    let run_root = match crate::private_state::create(source, &run_path) {
        Ok(r) => r,
        Err(_) => return Err(INVALID_NATIVE_SCOPE),
    };
    verify_all_held_roots(
        source,
        shared,
        Some(&run_root),
        None,
        &parent_roots,
        identity,
    )?;

    verify_all_held_roots(
        source,
        shared,
        Some(&run_root),
        None,
        &parent_roots,
        identity,
    )?;
    let work_root = match crate::private_state::create(source, &work_path) {
        Ok(w) => w,
        Err(_) => return Err(INVALID_NATIVE_SCOPE),
    };
    verify_all_held_roots(
        source,
        shared,
        Some(&run_root),
        Some(&work_root),
        &parent_roots,
        identity,
    )?;

    for parent_rel in &parent_list {
        let target_parent_path = work_root.path.join(parent_rel);
        verify_all_held_roots(
            source,
            shared,
            Some(&run_root),
            Some(&work_root),
            &parent_roots,
            identity,
        )?;
        let p_root = match crate::private_state::create(source, &target_parent_path) {
            Ok(p) => p,
            Err(_) => return Err(INVALID_NATIVE_SCOPE),
        };
        parent_roots.push(p_root);
        verify_all_held_roots(
            source,
            shared,
            Some(&run_root),
            Some(&work_root),
            &parent_roots,
            identity,
        )?;
    }

    for (entry, orig_snap) in files.iter().zip(&original_snapshots) {
        verify_all_held_roots(
            source,
            shared,
            Some(&run_root),
            Some(&work_root),
            &parent_roots,
            identity,
        )?;
        let copied =
            match crate::native_create::copy_selected(source, &work_root, entry.path, orig_snap) {
                Ok(c) => c,
                Err(_) => return Err(INVALID_NATIVE_SCOPE),
            };
        copied_snapshots.push(copied);
        verify_all_held_roots(
            source,
            shared,
            Some(&run_root),
            Some(&work_root),
            &parent_roots,
            identity,
        )?;
    }

    for p_root in &parent_roots {
        verify_all_held_roots(
            source,
            shared,
            Some(&run_root),
            Some(&work_root),
            &parent_roots,
            identity,
        )?;
        sync_root_dir(p_root)?;
        verify_all_held_roots(
            source,
            shared,
            Some(&run_root),
            Some(&work_root),
            &parent_roots,
            identity,
        )?;
    }

    verify_all_held_roots(
        source,
        shared,
        Some(&run_root),
        Some(&work_root),
        &parent_roots,
        identity,
    )?;
    sync_root_dir(&work_root)?;
    verify_all_held_roots(
        source,
        shared,
        Some(&run_root),
        Some(&work_root),
        &parent_roots,
        identity,
    )?;

    verify_all_held_roots(
        source,
        shared,
        Some(&run_root),
        Some(&work_root),
        &parent_roots,
        identity,
    )?;
    sync_root_dir(&run_root)?;
    verify_all_held_roots(
        source,
        shared,
        Some(&run_root),
        Some(&work_root),
        &parent_roots,
        identity,
    )?;

    for (entry, orig_snap) in files.iter().zip(&original_snapshots) {
        let live_read = match source.read(entry.path, crate::file_state::MAX_CAPTURE_PER_FILE) {
            Ok(Some(r)) => r,
            _ => return Err(INVALID_NATIVE_SCOPE),
        };
        if &live_read != orig_snap {
            return Err(INVALID_NATIVE_SCOPE);
        }
    }

    for (entry, copied_snap) in files.iter().zip(&copied_snapshots) {
        let work_read = match work_root.read(entry.path, crate::file_state::MAX_CAPTURE_PER_FILE) {
            Ok(Some(r)) => r,
            _ => return Err(INVALID_NATIVE_SCOPE),
        };
        if &work_read != copied_snap {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if copied_snap.bytes != entry.snapshot.bytes
            || copied_snap.sha256 != entry.snapshot.sha256
            || copied_snap.mode != entry.snapshot.mode
        {
            return Err(INVALID_NATIVE_SCOPE);
        }
    }

    let snapshot = NativeStageSnapshot {
        source,
        shared,
        run_root,
        work_root,
        parent_roots,
        selected_paths,
        original_snapshots,
        copied_snapshots,
        boundary_digest,
        content_digest,
        identity,
    };

    snapshot.verify_current(home, context, argv)?;

    Ok(snapshot)
}

impl NativeStageSnapshot<'_> {
    pub(crate) fn verify_current(
        &self,
        home: &Path,
        context: &crate::oci_roles::Context<'_>,
        argv: &[&str],
    ) -> Result<(), &'static str> {
        validate_raw_lexical_path(home)?;
        validate_raw_lexical_path(&self.source.path)?;
        validate_raw_lexical_path(&self.shared.path)?;

        check_context_bounds(context)?;
        check_argv_bounds(argv)?;

        if context.timeout_seconds < 40 || context.timeout_seconds > 3600 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let shared_path_str = match self.shared.path.to_str() {
            Some(s) => s,
            None => return Err(INVALID_NATIVE_SCOPE),
        };
        if shared_path_str != context.host_stage {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if self.source.path == self.shared.path
            || self.source.path.starts_with(&self.shared.path)
            || self.shared.path.starts_with(&self.source.path)
        {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if self.source.dev == self.shared.dev && self.source.inode == self.shared.inode {
            return Err(INVALID_NATIVE_SCOPE);
        }

        crate::oci_roles::plan_with_budget(context, crate::oci_roles::Role::Create { argv })?;

        let current_boundary = compute_boundary_digest(home, context, argv)?;
        if current_boundary != self.boundary_digest {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if context.host_uid != self.identity.expected_uid
            || context.host_gid != self.identity.expected_gid
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        verify_all_held_roots(
            self.source,
            self.shared,
            Some(&self.run_root),
            Some(&self.work_root),
            &self.parent_roots,
            self.identity,
        )?;

        let expected_run_path = self.shared.path.join(format!("run-{}", context.nonce));
        if self.run_root.path != expected_run_path {
            return Err(INVALID_NATIVE_SCOPE);
        }
        let expected_work_path = self.run_root.path.join("work");
        if self.work_root.path != expected_work_path {
            return Err(INVALID_NATIVE_SCOPE);
        }

        for (path, orig_snap) in self.selected_paths.iter().zip(&self.original_snapshots) {
            let live = match self
                .source
                .read(path, crate::file_state::MAX_CAPTURE_PER_FILE)
            {
                Ok(Some(r)) => r,
                _ => return Err(INVALID_NATIVE_SCOPE),
            };
            if &live != orig_snap {
                return Err(INVALID_NATIVE_SCOPE);
            }
        }

        for (path, copied_snap) in self.selected_paths.iter().zip(&self.copied_snapshots) {
            let work_read = match self
                .work_root
                .read(path, crate::file_state::MAX_CAPTURE_PER_FILE)
            {
                Ok(Some(r)) => r,
                _ => return Err(INVALID_NATIVE_SCOPE),
            };
            if &work_read != copied_snap {
                return Err(INVALID_NATIVE_SCOPE);
            }
        }

        let mut work_files = BTreeSet::new();
        let mut work_dirs = BTreeSet::new();

        for path in &self.selected_paths {
            work_files.insert(path.clone());
            let parts: Vec<&str> = path.split('/').collect();
            for i in 1..parts.len() {
                work_dirs.insert(parts[..i].join("/"));
            }
        }

        if crate::private_tree::verify(&self.work_root, &work_files, &work_dirs).is_err() {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let mut run_files = BTreeSet::new();
        let mut run_dirs = BTreeSet::new();

        run_dirs.insert("work".to_string());
        for d in &work_dirs {
            run_dirs.insert(format!("work/{}", d));
        }
        for f in &work_files {
            run_files.insert(format!("work/{}", f));
        }

        if crate::private_tree::verify(&self.run_root, &run_files, &run_dirs).is_err() {
            return Err(INVALID_NATIVE_SCOPE);
        }

        Ok(())
    }
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub(crate) struct NativeStagedRunRequest<'root, 'input> {
    pub(crate) journal: &'root crate::native_fs::Root,
    pub(crate) home: &'input std::path::Path,
    pub(crate) context: &'input crate::oci_roles::Context<'input>,
    pub(crate) argv: &'input [&'input str],
    pub(crate) seccomp_digest: &'input str,
    pub(crate) attach_budget: std::time::Duration,
    pub(crate) cancel: &'input std::sync::atomic::AtomicBool,
}

pub(crate) struct NativeStagedRunCapture<'a> {
    pub(super) stage: NativeStageSnapshot<'a>,
    pub(super) journal: &'a crate::native_fs::Root,
    pub(super) stored: Option<crate::oci_vm::StoredSnapshot>,
    pub(super) connected: Option<crate::oci_vm::ConnectedSnapshot>,
    pub(super) host: Option<crate::oci_vm::HostSnapshot>,
    pub(super) boot: Option<Capture>,
    pub(super) intent: Option<NativeCreationIntent>,
    pub(super) pending_attempt: Option<NativeCreationAttempt>,
    pub(super) attempt_record: Option<crate::native_fs::FileSnapshot>,
    pub(super) task: Option<NativeCreationTaskCapture>,
    pub(super) error: Option<&'static str>,
}

impl<'a> NativeStagedRunCapture<'a> {
    pub(crate) fn boot(&self) -> Option<&Capture> {
        self.boot.as_ref()
    }
    pub(crate) fn task(&self) -> Option<&NativeCreationTaskCapture> {
        self.task.as_ref()
    }
    pub(crate) fn error(&self) -> Option<&'static str> {
        self.error
    }

    fn check_current(&self, request: &NativeStagedRunRequest<'_, '_>) -> Result<(), &'static str> {
        check_staged_run_currentness(
            &self.stage,
            self.journal,
            request.home,
            request.context,
            request.argv,
            VmSnapshots {
                stored: self.stored.as_ref(),
                connected: self.connected.as_ref(),
                host: self.host.as_ref(),
            },
        )
    }
}

pub(super) struct VmSnapshots<'a> {
    pub(super) stored: Option<&'a crate::oci_vm::StoredSnapshot>,
    pub(super) connected: Option<&'a crate::oci_vm::ConnectedSnapshot>,
    pub(super) host: Option<&'a crate::oci_vm::HostSnapshot>,
}

pub(super) fn check_staged_run_currentness(
    stage: &NativeStageSnapshot<'_>,
    journal: &crate::native_fs::Root,
    home: &std::path::Path,
    context: &crate::oci_roles::Context<'_>,
    argv: &[&str],
    VmSnapshots {
        stored,
        connected,
        host,
    }: VmSnapshots<'_>,
) -> Result<(), &'static str> {
    match stage.verify_current(home, context, argv) {
        Ok(()) => {}
        Err(e) => return Err(e),
    }
    match check_root_meta(journal, context.host_uid, context.host_gid, true) {
        Ok(()) => {}
        Err(e) => return Err(e),
    }
    if let Some(s) = stored {
        match s.verify_current() {
            Ok(()) => {}
            Err(e) => return Err(e),
        }
    }
    if let Some(c) = connected {
        match c.verify_current() {
            Ok(()) => {}
            Err(e) => return Err(e),
        }
    }
    if let Some(h) = host {
        match h.verify_current() {
            Ok(()) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(super) fn is_component_disjoint(a: &Path, b: &Path) -> bool {
    let mut a_comps = a.components();
    let mut b_comps = b.components();
    loop {
        match (a_comps.next(), b_comps.next()) {
            (Some(ca), Some(cb)) => {
                if ca != cb {
                    return true;
                }
            }
            (None, None) => return false,
            (None, Some(_)) => return false,
            (Some(_), None) => return false,
        }
    }
}

fn validate_run_start(
    stage: &NativeStageSnapshot<'_>,
    request: &NativeStagedRunRequest<'_, '_>,
) -> Result<(), &'static str> {
    check_context_bounds(request.context)?;
    check_argv_bounds(request.argv)?;
    validate_task_bounds(
        request.context.timeout_seconds,
        request.seccomp_digest,
        request.attach_budget,
    )?;
    validate_raw_lexical_path(request.home)?;
    validate_raw_lexical_path(&request.journal.path)?;
    validate_raw_lexical_path(&stage.source.path)?;
    validate_raw_lexical_path(&stage.shared.path)?;

    if request.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED);
    }

    stage.verify_current(request.home, request.context, request.argv)?;

    if !is_component_disjoint(&request.journal.path, &stage.source.path)
        || !is_component_disjoint(&request.journal.path, &stage.shared.path)
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if (request.journal.dev == stage.source.dev && request.journal.inode == stage.source.inode)
        || (request.journal.dev == stage.shared.dev && request.journal.inode == stage.shared.inode)
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    check_root_meta(
        request.journal,
        request.context.host_uid,
        request.context.host_gid,
        true,
    )?;

    let intent_file = format!("intent-{}.json", request.context.nonce);
    match request.journal.read(&intent_file, 65536) {
        Ok(Some(_)) | Err(_) => return Err(INVALID_NATIVE_SCOPE),
        Ok(None) => {}
    }

    let attempt_file = format!("attempt-{}.json", request.context.nonce);
    match request.journal.read(&attempt_file, 65536) {
        Ok(Some(_)) | Err(_) => return Err(INVALID_NATIVE_SCOPE),
        Ok(None) => {}
    }

    Ok(())
}

pub(crate) fn native_staged_run_collect<'root, 'input>(
    staged: NativeStageSnapshot<'root>,
    request: &NativeStagedRunRequest<'root, 'input>,
) -> NativeStagedRunCapture<'root> {
    let mut outer = NativeStagedRunCapture {
        stage: staged,
        journal: request.journal,
        stored: None,
        connected: None,
        host: None,
        boot: None,
        intent: None,
        pending_attempt: None,
        attempt_record: None,
        task: None,
        error: None,
    };

    if let Err(e) = validate_run_start(&outer.stage, request) {
        outer.error = Some(e);
        return outer;
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    let expected_stored = crate::oci_vm::Expected {
        host_stage: outer.stage.shared.path.to_str().unwrap_or(""),
        share_tag: request.context.share_tag,
        host_uid: request.context.host_uid,
    };
    match crate::oci_vm::read_stored_constraints(request.home, &expected_stored) {
        Ok(val) => {
            outer.stored = Some(val);
        }
        Err(e) => {
            outer.error = Some(e);
            return outer;
        }
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    let expected_connected = crate::oci_vm::Expected {
        host_stage: outer.stage.shared.path.to_str().unwrap_or(""),
        share_tag: request.context.share_tag,
        host_uid: request.context.host_uid,
    };
    match crate::oci_vm::read_connected_constraints(request.home, &expected_connected) {
        Ok(val) => {
            outer.connected = Some(val);
        }
        Err(e) => {
            outer.error = Some(e);
            return outer;
        }
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    let expected_host = crate::oci_vm::HostExpected {
        host_stage: &outer.stage.shared.path,
        share_tag: request.context.share_tag,
        host_uid: request.context.host_uid,
        host_gid: request.context.host_gid,
    };
    match crate::oci_vm::read_host_constraints(request.home, &expected_host) {
        Ok(val) => {
            outer.host = Some(val);
        }
        Err(e) => {
            outer.error = Some(e);
            return outer;
        }
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    match guest_probe(request.home, GuestRole::BootId, request.cancel) {
        Ok(val) => {
            outer.boot = Some(val);
        }
        Err(e) => {
            outer.error = Some(e);
            return outer;
        }
    }

    if let Some(ref b) = outer.boot {
        match check_capture_bounds(b) {
            Ok(()) => {}
            Err(e) => {
                outer.error = Some(e);
                return outer;
            }
        }
        match check_capture_metadata(b) {
            Ok(()) => {}
            Err(e) => {
                outer.error = Some(e);
                return outer;
            }
        }
        match check_boot_uuid(&b.stdout) {
            Ok(()) => {}
            Err(e) => {
                outer.error = Some(e);
                return outer;
            }
        }
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    let boot_ref = match outer.boot.as_ref() {
        Some(b) => b,
        None => {
            outer.error = Some(INVALID_NATIVE_ATTACH);
            return outer;
        }
    };

    match native_creation_intent_write(
        request.journal,
        outer.stage.source,
        request.home,
        request.context,
        request.argv,
        boot_ref,
    ) {
        Ok(val) => {
            outer.intent = Some(val);
        }
        Err(e) => {
            outer.error = Some(e);
            return outer;
        }
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    let intent_ref = match outer.intent.as_ref() {
        Some(i) => i,
        None => {
            outer.error = Some(INVALID_NATIVE_ATTACH);
            return outer;
        }
    };

    match native_creation_attempt_claim(
        super::creation::CreationRoots {
            journal: request.journal,
            source: outer.stage.source,
            home: request.home,
        },
        request.context,
        request.argv,
        boot_ref,
        intent_ref,
        request.cancel,
    ) {
        Ok(val) => {
            outer.pending_attempt = Some(val);
        }
        Err(e) => {
            outer.error = Some(e);
            return outer;
        }
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    let attempt_filename = match outer.pending_attempt.as_ref() {
        Some(a) => a.filename.clone(),
        None => {
            outer.error = Some(INVALID_NATIVE_ATTACH);
            return outer;
        }
    };

    match request.journal.read(&attempt_filename, 65536) {
        Ok(Some(val)) => {
            outer.attempt_record = Some(val);
        }
        Ok(None) => {
            outer.error = Some(INVALID_NATIVE_SCOPE);
            return outer;
        }
        Err(_) => {
            outer.error = Some(INVALID_NATIVE_SCOPE);
            return outer;
        }
    }

    match (&outer.pending_attempt, &outer.attempt_record) {
        (Some(att), Some(rec)) => {
            if att.record != *rec {
                outer.error = Some(INVALID_NATIVE_SCOPE);
                return outer;
            }
        }
        _ => {
            outer.error = Some(INVALID_NATIVE_SCOPE);
            return outer;
        }
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    let stored_ref = match outer.stored.as_ref() {
        Some(s) => s,
        None => {
            outer.error = Some(INVALID_NATIVE_ATTACH);
            return outer;
        }
    };
    let connected_ref = match outer.connected.as_ref() {
        Some(c) => c,
        None => {
            outer.error = Some(INVALID_NATIVE_ATTACH);
            return outer;
        }
    };
    let host_ref = match outer.host.as_ref() {
        Some(h) => h,
        None => {
            outer.error = Some(INVALID_NATIVE_ATTACH);
            return outer;
        }
    };

    let creation_req = NativeCreationRequest {
        journal: request.journal,
        source: outer.stage.source,
        home: request.home,
        context: request.context,
        argv: request.argv,
        boot: boot_ref,
        intent: intent_ref,
        stored: stored_ref,
        connected: connected_ref,
        host: host_ref,
        cancel: request.cancel,
    };

    let taken_attempt = match outer.pending_attempt.take() {
        Some(a) => a,
        None => {
            outer.error = Some(INVALID_NATIVE_ATTACH);
            return outer;
        }
    };

    match native_creation_task_collect(
        &creation_req,
        taken_attempt,
        request.seccomp_digest,
        request.attach_budget,
    ) {
        Ok(val) => {
            outer.task = Some(val);
        }
        Err(e) => {
            outer.error = Some(e);
            return outer;
        }
    }

    if let Err(e) = outer.check_current(request) {
        outer.error = Some(e);
        return outer;
    }

    if let Some(ref t) = outer.task {
        if let Some(e) = t.creation.error {
            outer.error = Some(e);
            return outer;
        }
        if let Some(e) = t.scope_error {
            outer.error = Some(e);
            return outer;
        }
        if let Some(e) = t.task_error {
            outer.error = Some(e);
            return outer;
        }
        if let Some(e) = t.safety_cleanup_error {
            outer.error = Some(e);
            return outer;
        }
    }

    outer
}
