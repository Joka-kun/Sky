// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::ffi::CString;
#[cfg(target_os = "macos")]
use std::ffi::c_char;
use std::ffi::c_int;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::contract::validate_path_syntax;
use crate::native_fs::{FileSnapshot, Root};
use crate::sha256;

#[cfg(target_os = "macos")]
const O_RDONLY: c_int = 0x0000;
#[cfg(target_os = "macos")]
const O_RDWR: c_int = 0x0002;
#[cfg(target_os = "macos")]
const O_NONBLOCK: c_int = 0x0004;
#[cfg(target_os = "macos")]
const O_CREAT: c_int = 0x0200;
#[cfg(target_os = "macos")]
const O_EXCL: c_int = 0x0800;
#[cfg(target_os = "macos")]
const O_NOFOLLOW: c_int = 0x0100;
#[cfg(target_os = "macos")]
const O_DIRECTORY: c_int = 0x0010_0000;
#[cfg(target_os = "macos")]
const O_CLOEXEC: c_int = 0x0100_0000;
#[cfg(target_os = "macos")]
const RENAME_SWAP2: c_int = 0x0000_0002;
#[cfg(target_os = "macos")]
const RENAME_EXCL4: c_int = 0x0000_0004;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn openat(dirfd: c_int, path: *const c_char, flags: c_int, ...) -> c_int;
    fn renameatx_np(
        fromfd: c_int,
        from: *const c_char,
        tofd: c_int,
        to: *const c_char,
        flags: c_int,
    ) -> c_int;
    fn unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int;
    fn fchmod(fd: c_int, mode: u16) -> c_int;
}

#[cfg(target_os = "linux")]
use crate::linux_posix::{
    O_CLOEXEC, O_CREAT, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_NONBLOCK, O_RDONLY, O_RDWR,
    RENAME_EXCL4, RENAME_SWAP2, fchmod, openat, renameatx_np, unlinkat,
};

const MAX_REPLACE_LIMIT: usize = 4_194_304;
static REPLACE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CapturedMeta {
    dev: u64,
    ino: u64,
    mode: u32,
    size: u64,
    nlink: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

impl CapturedMeta {
    fn from_file_meta(meta: &std::fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            mode: meta.mode(),
            size: meta.len(),
            nlink: meta.nlink(),
            mtime: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }
}

fn open_parent_dir(root: &Root, ancestors: &[&str]) -> Result<File, String> {
    let mut current_fd_holder: Option<File> = None;

    for seg in ancestors {
        let parent_raw: RawFd = match &current_fd_holder {
            Some(f) => f.as_raw_fd(),
            None => root.fd.as_raw_fd(),
        };

        let c_seg =
            CString::new(*seg).map_err(|_| format!("segment '{}' contains NUL byte", seg))?;

        let next_raw = unsafe {
            openat(
                parent_raw,
                c_seg.as_ptr(),
                O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
            )
        };

        if next_raw < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("failed to traverse ancestor '{}': {}", seg, err));
        }

        let next_owned = unsafe { OwnedFd::from_raw_fd(next_raw) };
        let next_file = File::from(next_owned);
        let meta = next_file
            .metadata()
            .map_err(|e| format!("failed to stat ancestor '{}': {}", seg, e))?;

        if !meta.is_dir() {
            return Err(format!("ancestor '{}' is not a directory", seg));
        }

        current_fd_holder = Some(next_file);
    }

    match current_fd_holder {
        Some(f) => Ok(f),
        None => {
            let cloned_fd = root
                .fd
                .try_clone()
                .map_err(|e| format!("failed to clone root fd: {}", e))?;
            Ok(File::from(cloned_fd))
        }
    }
}

fn validate_replace_arguments(
    path: &str,
    expected_sha256: &str,
    bytes: &[u8],
) -> Result<(), String> {
    if bytes.len() > MAX_REPLACE_LIMIT {
        return Err(format!(
            "bytes length {} exceeds maximum limit {}",
            bytes.len(),
            MAX_REPLACE_LIMIT
        ));
    }

    if expected_sha256.len() != 64
        || !expected_sha256
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    {
        return Err("expected_sha256 must be a 64-character lowercase hex string".to_string());
    }

    validate_path_syntax(path, true)?;

    let segments: Vec<&str> = path.split('/').collect();
    for seg in &segments {
        let seg_lower = seg.to_ascii_lowercase();
        if seg_lower == "agents.md" || seg_lower == "license" {
            return Err(format!("protected path segment '{}' is prohibited", seg));
        }
    }

    Ok(())
}

fn open_hidden_descriptor(parent_file: &File, name: &str) -> Result<File, String> {
    let c_name = CString::new(name).map_err(|_| format!("name '{}' contains NUL byte", name))?;
    let raw_fd = unsafe {
        openat(
            parent_file.as_raw_fd(),
            c_name.as_ptr(),
            O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
        )
    };
    if raw_fd < 0 {
        return Err(format!(
            "openat failed for '{}': {}",
            name,
            std::io::Error::last_os_error()
        ));
    }
    let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    Ok(File::from(owned))
}

fn read_and_verify_backup(
    parent_file: &File,
    backup_name: &str,
    expected_sha: &str,
    expected_meta: &CapturedMeta,
) -> Result<(), String> {
    let mut file = open_hidden_descriptor(parent_file, backup_name)?;
    let meta_before = file
        .metadata()
        .map_err(|e| format!("failed to stat backup before read: {}", e))?;

    if !meta_before.file_type().is_file() {
        return Err("backup is not a regular file".to_string());
    }
    if meta_before.nlink() != 1 {
        return Err(format!("backup nlink {} is not 1", meta_before.nlink()));
    }
    if meta_before.dev() != expected_meta.dev || meta_before.ino() != expected_meta.ino {
        return Err(format!(
            "backup identity mismatch before read: expected dev={}, ino={}; got dev={}, ino={}",
            expected_meta.dev,
            expected_meta.ino,
            meta_before.dev(),
            meta_before.ino()
        ));
    }
    if meta_before.mode() != expected_meta.mode {
        return Err(format!(
            "backup mode mismatch before read: expected {:o}, got {:o}",
            expected_meta.mode,
            meta_before.mode()
        ));
    }

    let mut buf = Vec::new();
    Read::by_ref(&mut file)
        .take((MAX_REPLACE_LIMIT + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read backup: {}", e))?;

    if buf.len() > MAX_REPLACE_LIMIT {
        return Err(format!(
            "backup file exceeds maximum read limit {}",
            MAX_REPLACE_LIMIT
        ));
    }

    let computed_hash = sha256::hex(&buf);
    if computed_hash != expected_sha {
        return Err(format!(
            "backup sha256 mismatch: expected {}, got {}",
            expected_sha, computed_hash
        ));
    }

    let meta_after = file
        .metadata()
        .map_err(|e| format!("failed to restat backup descriptor after read: {}", e))?;

    if meta_after.dev() != meta_before.dev()
        || meta_after.ino() != meta_before.ino()
        || meta_after.len() != meta_before.len()
        || meta_after.nlink() != 1
        || meta_after.mode() != meta_before.mode()
    {
        return Err("backup descriptor metadata drift detected during read".to_string());
    }

    let reopen_file = open_hidden_descriptor(parent_file, backup_name)?;
    let reopen_meta = reopen_file
        .metadata()
        .map_err(|e| format!("failed to stat reopened visible backup: {}", e))?;

    if !reopen_meta.file_type().is_file()
        || reopen_meta.nlink() != 1
        || reopen_meta.dev() != meta_before.dev()
        || reopen_meta.ino() != meta_before.ino()
        || reopen_meta.len() != meta_before.len()
        || reopen_meta.mode() != meta_before.mode()
        || reopen_meta.mtime() != meta_before.mtime()
        || reopen_meta.mtime_nsec() != meta_before.mtime_nsec()
        || reopen_meta.ctime() != meta_before.ctime()
        || reopen_meta.ctime_nsec() != meta_before.ctime_nsec()
    {
        return Err("visible backup path identity or timestamps changed after read".to_string());
    }

    Ok(())
}

fn cleanup_staged_file(
    parent_file: &File,
    name: &str,
    expected_dev: u64,
    expected_ino: u64,
) -> Result<(), String> {
    let c_name = CString::new(name).map_err(|_| format!("name '{}' contains NUL byte", name))?;
    let raw_fd = unsafe {
        openat(
            parent_file.as_raw_fd(),
            c_name.as_ptr(),
            O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
        )
    };

    if raw_fd >= 0 {
        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let file = File::from(owned);
        let meta = file
            .metadata()
            .map_err(|e| format!("cleanup stat failed for '{}': {}", name, e))?;

        if meta.dev() != expected_dev || meta.ino() != expected_ino {
            return Err(format!(
                "cleanup refused: identity conflict for recovery location '{}' (expected dev={}, ino={}; got dev={}, ino={})",
                name,
                expected_dev,
                expected_ino,
                meta.dev(),
                meta.ino()
            ));
        }

        let unlink_res = unsafe { unlinkat(parent_file.as_raw_fd(), c_name.as_ptr(), 0) };
        if unlink_res != 0 {
            return Err(format!(
                "cleanup unlinkat failed for '{}': {}",
                name,
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    } else {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(2) {
            Ok(())
        } else {
            Err(format!("cleanup openat failed for '{}': {}", name, err))
        }
    }
}

use crate::source_metadata::{PublishedFile, SourceMetadata};

pub use crate::native_mutation_error::{MutationError, MutationProgress};

/// Everything staged and captured during the pre-exchange phase of a replace,
/// needed to perform the atomic swap and to verify or reverse it afterwards.
struct ReplacePrepared {
    xattrs: crate::source_metadata::SourceMetadata,
    parent_file: File,
    c_temp: CString,
    c_leaf: CString,
    temp_name: String,
    orig_meta: CapturedMeta,
    new_dev: u64,
    new_ino: u64,
    stage_mode: u32,
    parent_dev: u64,
    parent_ino: u64,
}

/// Everything captured during the pre-capture phase of a remove, needed to
/// perform the atomic capture rename and to verify or reverse it afterwards.
struct RemovePrepared {
    parent_file: File,
    c_leaf: CString,
    c_capture: CString,
    capture_name: String,
    orig_meta: CapturedMeta,
    orig_file: File,
    parent_dev: u64,
    parent_ino: u64,
}

impl Root {
    /// Public atomic replace primitive.
    pub fn replace(
        &self,
        path: &str,
        expected_sha256: &str,
        bytes: &[u8],
    ) -> Result<FileSnapshot, String> {
        self.replace_bound(path, expected_sha256, bytes, None, None, None)
            .map(|published| published.snapshot)
            .map_err(MutationError::into_message)
    }

    /// Atomic replace with an expected permission-mode fence. The staged and
    /// published file receives exactly this mode; a metadata-only chmod of the
    /// target is therefore stale rather than being propagated.
    ///
    /// Unlike [`Root::replace`], this reports the structured [`MutationError`] so
    /// the verified-source apply loop can tell a clean no-op apart from a
    /// mutation that could not be reversed.
    pub fn replace_with_mode(
        &self,
        path: &str,
        expected_sha256: &str,
        expected_mode: u32,
        bytes: &[u8],
    ) -> Result<FileSnapshot, MutationError> {
        self.replace_bound(
            path,
            expected_sha256,
            bytes,
            None,
            Some(expected_mode),
            None,
        )
        .map(|published| published.snapshot)
    }

    pub(crate) fn replace_captured(
        &self,
        path: &str,
        expected: &FileSnapshot,
        bytes: &[u8],
    ) -> Result<FileSnapshot, String> {
        self.replace_bound(
            path,
            &expected.sha256,
            bytes,
            Some(expected),
            Some(expected.mode & 0o777),
            None,
        )
        .map(|published| published.snapshot)
        .map_err(MutationError::into_message)
    }

    pub fn replace_with_metadata(
        &self,
        path: &str,
        expected: &FileSnapshot,
        metadata: &SourceMetadata,
        bytes: &[u8],
    ) -> Result<PublishedFile, MutationError> {
        self.replace_bound(
            path,
            &expected.sha256,
            bytes,
            Some(expected),
            Some(expected.mode),
            Some(metadata),
        )
    }

    fn replace_bound(
        &self,
        path: &str,
        expected_sha256: &str,
        bytes: &[u8],
        expected_snapshot: Option<&FileSnapshot>,
        expected_mode: Option<u32>,
        expected_metadata: Option<&SourceMetadata>,
    ) -> Result<PublishedFile, MutationError> {
        // ===== Pre-exchange phase =====
        // Every failure before the atomic RENAME_SWAP below leaves the destination
        // byte-for-byte untouched, so all of these map to `NotExchanged`. The phase
        // is isolated in a closure returning plain `String` errors so the existing
        // validation and staging logic is preserved verbatim.
        let prepared = self
            .prepare_replace(
                path,
                expected_sha256,
                bytes,
                expected_snapshot,
                expected_mode,
                expected_metadata,
            )
            .map_err(MutationError::not_exchanged)?;

        let ReplacePrepared {
            xattrs,
            parent_file,
            c_temp,
            c_leaf,
            temp_name,
            orig_meta,
            new_dev,
            new_ino,
            stage_mode,
            parent_dev,
            parent_ino,
        } = prepared;

        let segments: Vec<&str> = path.split('/').collect();
        let (ancestors, _leaf) = segments.split_at(segments.len() - 1);

        // ===== Atomic exchange boundary =====
        let swap_res = unsafe {
            renameatx_np(
                parent_file.as_raw_fd(),
                c_temp.as_ptr(),
                parent_file.as_raw_fd(),
                c_leaf.as_ptr(),
                RENAME_SWAP2,
            )
        };
        if swap_res != 0 {
            // The atomic swap did not happen, so the destination is still untouched.
            let swap_err = format!(
                "renameatx_np swap failed: {}",
                std::io::Error::last_os_error()
            );
            let cleanup_res = cleanup_staged_file(&parent_file, &temp_name, new_dev, new_ino);
            return match cleanup_res {
                Ok(()) => Err(MutationError::not_exchanged(swap_err)),
                Err(clean_err) => Err(MutationError::not_exchanged(format!(
                    "{}; cleanup failed: {}",
                    swap_err, clean_err
                ))),
            };
        }

        // ===== Post-exchange phase =====
        // From here the candidate bytes are already published at the destination.
        self.finish_replace(
            path,
            expected_sha256,
            bytes,
            ancestors,
            &parent_file,
            &c_temp,
            &c_leaf,
            &temp_name,
            &orig_meta,
            &xattrs,
            new_dev,
            new_ino,
            stage_mode,
            parent_dev,
            parent_ino,
        )
    }

    /// Validate arguments, capture the target identity and stage the candidate
    /// bytes into the hidden temporary file. Returns everything needed to perform
    /// and verify the atomic swap. No mutation of the destination occurs here.
    fn prepare_replace(
        &self,
        path: &str,
        expected_sha256: &str,
        bytes: &[u8],
        expected_snapshot: Option<&FileSnapshot>,
        expected_mode: Option<u32>,
        expected_metadata: Option<&SourceMetadata>,
    ) -> Result<ReplacePrepared, String> {
        validate_replace_arguments(path, expected_sha256, bytes)?;
        if let Some(mode) = expected_mode
            && mode > 0o777
        {
            return Err(format!("expected mode {:o} exceeds octal 0777", mode));
        }

        self.verify_visible_root()?;

        let current_snap = self
            .read(path, MAX_REPLACE_LIMIT)?
            .ok_or_else(|| format!("target file '{}' does not exist", path))?;

        if current_snap.sha256 != expected_sha256 {
            return Err(format!(
                "expected sha256 mismatch: expected {}, got {}",
                expected_sha256, current_snap.sha256
            ));
        }
        if let Some(mode) = expected_mode
            && current_snap.mode != mode
        {
            return Err(format!(
                "expected mode mismatch for '{}': expected {:o}, got {:o}",
                path, mode, current_snap.mode
            ));
        }

        if let Some(expected) = expected_snapshot
            && &current_snap != expected
        {
            return Err("SOURCE_IDENTITY_CHANGED".to_string());
        }

        let segments: Vec<&str> = path.split('/').collect();
        let (ancestors, leaf_name) = segments.split_at(segments.len() - 1);
        let leaf_name = leaf_name[0];

        let parent_file = open_parent_dir(self, ancestors)?;
        let parent_meta = parent_file
            .metadata()
            .map_err(|e| format!("failed to stat parent directory: {}", e))?;
        let parent_dev = parent_meta.dev();
        let parent_ino = parent_meta.ino();

        let orig_file = open_hidden_descriptor(&parent_file, leaf_name)?;
        let orig_meta_raw = orig_file
            .metadata()
            .map_err(|e| format!("failed to stat target file: {}", e))?;

        if !orig_meta_raw.file_type().is_file() {
            return Err("target is not a regular file".to_string());
        }
        if orig_meta_raw.nlink() != 1 {
            return Err(format!(
                "target link count {} is not 1",
                orig_meta_raw.nlink()
            ));
        }
        if orig_meta_raw.dev() != current_snap.dev
            || orig_meta_raw.ino() != current_snap.inode
            || (orig_meta_raw.mode() & 0o7777) != current_snap.mode
        {
            return Err("target identity changed since read".to_string());
        }

        #[cfg(target_os = "macos")]
        let bsd_flags = std::os::macos::fs::MetadataExt::st_flags(&orig_meta_raw);
        #[cfg(target_os = "macos")]
        if bsd_flags & !0x8000 != 0 {
            return Err("Cannot safely preserve special BSD file flags".into());
        }
        let xattrs = crate::source_metadata::SourceMetadata::read(&orig_file)?;
        if expected_metadata.is_some_and(|expected| expected != &xattrs) {
            return Err("Source access metadata changed before replacement".into());
        }
        let orig_meta = CapturedMeta::from_file_meta(&orig_meta_raw);
        let stage_mode = expected_mode.unwrap_or(orig_meta.mode & 0o777);

        let pid = std::process::id();
        let ts = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let count = REPLACE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".sky_replace_tmp_{}_{}_{}", pid, ts, count);

        let c_temp = CString::new(temp_name.as_bytes())
            .map_err(|_| "temp name contains NUL byte".to_string())?;

        let flags = O_RDWR | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC;
        let initial_mode: c_int = 0o600;

        let raw_temp = unsafe {
            openat(
                parent_file.as_raw_fd(),
                c_temp.as_ptr(),
                flags,
                initial_mode,
            )
        };
        if raw_temp < 0 {
            return Err(format!(
                "failed to create temporary file: {}",
                std::io::Error::last_os_error()
            ));
        }

        let owned_temp = unsafe { OwnedFd::from_raw_fd(raw_temp) };
        let mut temp_file = File::from(owned_temp);

        let temp_meta = match temp_file.metadata() {
            Ok(m) => m,
            Err(e) => {
                return Err(format!(
                    "failed to stat temporary file before write (recovery file '{}'): {}",
                    temp_name, e
                ));
            }
        };
        let new_dev = temp_meta.dev();
        let new_ino = temp_meta.ino();

        let stage_res = (|| -> Result<(), String> {
            let chmod_res = unsafe { fchmod(temp_file.as_raw_fd(), stage_mode as _) };
            if chmod_res != 0 {
                return Err(format!(
                    "failed to fchmod temporary file: {}",
                    std::io::Error::last_os_error()
                ));
            }

            temp_file
                .write_all(bytes)
                .map_err(|e| format!("failed to write bytes to temp file: {}", e))?;
            xattrs.copy_to_stage(&temp_file)?;
            #[cfg(target_os = "macos")]
            if bsd_flags != 0 {
                unsafe extern "C" {
                    fn fchflags(fd: c_int, flags: u32) -> c_int;
                }
                if unsafe { fchflags(temp_file.as_raw_fd(), bsd_flags) } != 0
                    || std::os::macos::fs::MetadataExt::st_flags(
                        &temp_file.metadata().map_err(|e| e.to_string())?,
                    ) != bsd_flags
                {
                    return Err("Could not preserve BSD file flags".into());
                }
            }
            temp_file
                .sync_all()
                .map_err(|e| format!("failed to sync temp file: {}", e))?;

            Ok(())
        })();

        if let Err(stage_err) = stage_res {
            let cleanup_res = cleanup_staged_file(&parent_file, &temp_name, new_dev, new_ino);
            return match cleanup_res {
                Ok(()) => Err(stage_err),
                Err(clean_err) => Err(format!("{}; cleanup failed: {}", stage_err, clean_err)),
            };
        }

        let precheck_res = (|| -> Result<(), String> {
            self.verify_visible_root()?;

            let check_parent = open_parent_dir(self, ancestors)?;
            let check_pmeta = check_parent
                .metadata()
                .map_err(|e| format!("failed to stat rechecked parent directory: {}", e))?;
            if check_pmeta.dev() != parent_dev || check_pmeta.ino() != parent_ino {
                return Err("parent directory changed identity before swap".to_string());
            }

            let current_target_snap = self
                .read(path, MAX_REPLACE_LIMIT)?
                .ok_or_else(|| "target disappeared before swap".to_string())?;

            if crate::source_metadata::SourceMetadata::read(&orig_file)? != xattrs {
                return Err("Target extended attributes changed before swap".into());
            }
            if current_target_snap.sha256 != expected_sha256
                || current_target_snap.dev != orig_meta.dev
                || current_target_snap.inode != orig_meta.ino
                || (current_target_snap.mode & 0o777) != stage_mode
            {
                return Err("target content or identity changed before swap".to_string());
            }

            Ok(())
        })();

        if let Err(precheck_err) = precheck_res {
            let cleanup_res = cleanup_staged_file(&parent_file, &temp_name, new_dev, new_ino);
            return match cleanup_res {
                Ok(()) => Err(precheck_err),
                Err(clean_err) => Err(format!("{}; cleanup failed: {}", precheck_err, clean_err)),
            };
        }

        let c_leaf =
            CString::new(leaf_name).map_err(|_| "leaf name contains NUL byte".to_string())?;

        Ok(ReplacePrepared {
            xattrs,
            parent_file,
            c_temp,
            c_leaf,
            temp_name,
            orig_meta,
            new_dev,
            new_ino,
            stage_mode,
            parent_dev,
            parent_ino,
        })
    }

    /// Post-exchange phase of the atomic replace. The candidate bytes are already
    /// published at the destination; verify them, and on any failure reverse the
    /// exchange and classify how far the reversal got so callers can fail closed.
    #[allow(clippy::too_many_arguments)]
    fn finish_replace(
        &self,
        path: &str,
        expected_sha256: &str,
        bytes: &[u8],
        ancestors: &[&str],
        parent_file: &File,
        c_temp: &CString,
        c_leaf: &CString,
        temp_name: &str,
        orig_meta: &CapturedMeta,
        xattrs: &crate::source_metadata::SourceMetadata,
        new_dev: u64,
        new_ino: u64,
        stage_mode: u32,
        parent_dev: u64,
        parent_ino: u64,
    ) -> Result<PublishedFile, MutationError> {
        let post_swap_closure = (|| -> Result<PublishedFile, String> {
            read_and_verify_backup(parent_file, temp_name, expected_sha256, orig_meta)?;

            let post_snap = self
                .read(path, MAX_REPLACE_LIMIT)?
                .ok_or_else(|| "target disappeared after swap".to_string())?;

            if post_snap.bytes != bytes {
                return Err("target read bytes do not match written bytes after swap".to_string());
            }
            if post_snap.dev != new_dev || post_snap.inode != new_ino {
                return Err(format!(
                    "target identity drift after swap: expected dev={}, ino={}; got dev={}, ino={}",
                    new_dev, new_ino, post_snap.dev, post_snap.inode
                ));
            }
            if (post_snap.mode & 0o777) != stage_mode {
                return Err(format!(
                    "target mode drift after swap: expected {:o}, got {:o}",
                    stage_mode,
                    post_snap.mode & 0o777
                ));
            }

            self.verify_visible_root()?;
            let post_parent = open_parent_dir(self, ancestors)?;
            let post_pmeta = post_parent
                .metadata()
                .map_err(|e| format!("failed to stat rechecked parent after swap: {}", e))?;
            if post_pmeta.dev() != parent_dev || post_pmeta.ino() != parent_ino {
                return Err("parent directory changed identity after swap verification".to_string());
            }

            parent_file.sync_all().map_err(|e| {
                format!(
                    "failed to sync parent directory before backup removal: {}",
                    e
                )
            })?;

            let final_backup_file = open_hidden_descriptor(parent_file, temp_name)?;
            let final_backup_meta = final_backup_file
                .metadata()
                .map_err(|e| format!("failed to stat final backup before unlink: {}", e))?;

            if !final_backup_meta.file_type().is_file()
                || final_backup_meta.nlink() != 1
                || final_backup_meta.dev() != orig_meta.dev
                || final_backup_meta.ino() != orig_meta.ino
                || final_backup_meta.mode() != orig_meta.mode
                || final_backup_meta.len() != orig_meta.size
            {
                return Err("final backup identity conflict immediately before unlink".to_string());
            }

            let metadata = self.read_source_metadata(path, &post_snap)?;
            if SourceMetadata::read(&final_backup_file)? != *xattrs
                || !xattrs.matches_stage(&metadata)
            {
                return Err("File extended attributes changed during swap".into());
            }

            let unlink_res = unsafe { unlinkat(parent_file.as_raw_fd(), c_temp.as_ptr(), 0) };
            if unlink_res != 0 {
                return Err(format!(
                    "failed to unlink backup file '{}': {}",
                    temp_name,
                    std::io::Error::last_os_error()
                ));
            }

            Ok(PublishedFile {
                snapshot: post_snap,
                metadata,
            })
        })();

        match post_swap_closure {
            Ok(snap) => Ok(snap),
            Err(verify_err) => {
                let candidate_sha256 = sha256::hex(bytes);
                let target_still_exact = self
                    .read(path, MAX_REPLACE_LIMIT)
                    .ok()
                    .flatten()
                    .is_some_and(|snap| {
                        snap.sha256 == candidate_sha256
                            && snap.dev == new_dev
                            && snap.inode == new_ino
                            && (snap.mode & 0o777) == stage_mode
                            && self
                                .read_source_metadata(path, &snap)
                                .is_ok_and(|actual| xattrs.matches_stage(&actual))
                    });
                let backup_still_exact =
                    read_and_verify_backup(parent_file, temp_name, expected_sha256, orig_meta)
                        .is_ok()
                        && open_hidden_descriptor(parent_file, temp_name)
                            .and_then(|backup| SourceMetadata::read(&backup))
                            .is_ok_and(|actual| &actual == xattrs);
                let can_rollback = target_still_exact && backup_still_exact;

                if can_rollback {
                    let swap_back = unsafe {
                        renameatx_np(
                            parent_file.as_raw_fd(),
                            c_temp.as_ptr(),
                            parent_file.as_raw_fd(),
                            c_leaf.as_ptr(),
                            RENAME_SWAP2,
                        )
                    };
                    if swap_back != 0 {
                        return Err(MutationError::left_mutated(
                            format!(
                                "{}; rollback swap failed: {}; recovery temp preserved at '{}'",
                                verify_err,
                                std::io::Error::last_os_error(),
                                temp_name
                            ),
                            Some(temp_name.to_string()),
                        ));
                    }

                    // BUG 2 fix: the inverse exchange is not proof of restoration.
                    // A mode-only (or content) corruption landing in the inverse-swap
                    // window is adopted into the "restored" destination, so re-read the
                    // restored destination and require the original content hash,
                    // permission mode and dev/inode identity before trusting reversal.
                    // Anything less must fail closed as `LeftMutated` rather than be
                    // reported as a clean rollback.
                    let restored_exact = self
                        .read(path, MAX_REPLACE_LIMIT)
                        .ok()
                        .flatten()
                        .is_some_and(|snap| {
                            snap.sha256 == expected_sha256
                                && snap.dev == orig_meta.dev
                                && snap.inode == orig_meta.ino
                                && (snap.mode & 0o777) == (orig_meta.mode & 0o777)
                                && self
                                    .read_source_metadata(path, &snap)
                                    .is_ok_and(|actual| &actual == xattrs)
                        });
                    if !restored_exact {
                        return Err(MutationError::left_mutated(
                            format!(
                                "{}; rollback restore validation failed: restored destination does not match original content/mode/identity; recovery temp preserved at '{}'",
                                verify_err, temp_name
                            ),
                            Some(temp_name.to_string()),
                        ));
                    }

                    let clean_res = cleanup_staged_file(parent_file, temp_name, new_dev, new_ino);
                    match clean_res {
                        Ok(()) => Err(MutationError::reversed(verify_err)),
                        Err(clean_err) => Err(MutationError::reversed(format!(
                            "{}; rollback succeeded but temp cleanup failed: {}",
                            verify_err, clean_err
                        ))),
                    }
                } else {
                    Err(MutationError::left_mutated(
                        format!(
                            "{}; rollback skipped due to identity conflict; recovery location preserved at '{}'",
                            verify_err, temp_name
                        ),
                        Some(temp_name.to_string()),
                    ))
                }
            }
        }
    }

    /// Rehearse deletion recovery on the same filesystem and in the same ACL inheritance
    /// context. The anonymous descriptor is discarded before touching the source file.
    pub fn check_delete_restore(
        &self,
        path: &str,
        mode: u32,
        metadata: &crate::source_metadata::SourceMetadata,
    ) -> Result<(), String> {
        use rustix::fs::{AtFlags, Mode, OFlags, openat, unlinkat};
        validate_path_syntax(path, true)?;
        if mode > 0o777 || mode & 0o400 == 0 {
            return Err("File mode prevents verified restoration".into());
        }
        self.verify_visible_root()?;
        let parts: Vec<_> = path.split('/').collect();
        let parent = open_parent_dir(self, &parts[..parts.len() - 1])?;
        let count = REPLACE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!(".sky_restore_check_{}_{}", std::process::id(), count);
        let fd = openat(
            &parent,
            name.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|e| format!("Cannot stage deletion recovery check: {e}"))?;
        let file = File::from(fd);
        let own = file.metadata().map_err(|e| e.to_string())?;
        let visible = open_hidden_descriptor(&parent, &name)?
            .metadata()
            .map_err(|e| e.to_string())?;
        if own.dev() != visible.dev() || own.ino() != visible.ino() {
            return Err("Recovery probe identity changed".into());
        }
        unlinkat(&parent, name.as_str(), AtFlags::empty())
            .map_err(|e| format!("Cannot discard recovery probe: {e}"))?;
        rustix::fs::fchmod(&file, Mode::from_bits_truncate(mode as _))
            .map_err(|e| e.to_string())?;
        metadata.copy_to_stage(&file)?;
        if file.metadata().map_err(|e| e.to_string())?.mode() & 0o7777 != mode {
            return Err("Restored file would have a different mode".into());
        }
        Ok(())
    }

    /// Public atomic remove primitive.
    pub fn remove(&self, path: &str, expected_sha256: &str) -> Result<(), String> {
        self.remove_bound(path, expected_sha256, None, None, None)
            .map_err(MutationError::into_message)
    }

    /// Atomic remove with a permission-mode fence, used before rollback so a
    /// metadata-only destination change is treated as a conflict.
    ///
    /// Like [`Root::replace_with_mode`], this reports the structured
    /// [`MutationError`] so the apply loop can fail closed on a partial mutation.
    pub fn remove_with_mode(
        &self,
        path: &str,
        expected_sha256: &str,
        expected_mode: u32,
    ) -> Result<(), MutationError> {
        self.remove_bound(path, expected_sha256, None, Some(expected_mode), None)
    }

    pub(crate) fn remove_captured(
        &self,
        path: &str,
        expected: &FileSnapshot,
    ) -> Result<(), String> {
        self.remove_bound(
            path,
            &expected.sha256,
            Some(expected),
            Some(expected.mode & 0o777),
            None,
        )
        .map_err(MutationError::into_message)
    }

    pub fn remove_with_metadata(
        &self,
        path: &str,
        expected: &FileSnapshot,
        metadata: &crate::source_metadata::SourceMetadata,
    ) -> Result<(), MutationError> {
        self.remove_bound(
            path,
            &expected.sha256,
            Some(expected),
            Some(expected.mode),
            Some(metadata),
        )
    }

    fn remove_bound(
        &self,
        path: &str,
        expected_sha256: &str,
        expected_snapshot: Option<&FileSnapshot>,
        expected_mode: Option<u32>,
        expected_metadata: Option<&crate::source_metadata::SourceMetadata>,
    ) -> Result<(), MutationError> {
        // ===== Pre-capture phase =====
        // Every failure before the atomic capture rename below leaves the
        // destination present and untouched, so all of these map to `NotExchanged`.
        let prepared = self
            .prepare_remove(path, expected_sha256, expected_snapshot, expected_mode)
            .map_err(MutationError::not_exchanged)?;

        let RemovePrepared {
            parent_file,
            c_leaf,
            c_capture,
            capture_name,
            orig_meta,
            orig_file,
            parent_dev,
            parent_ino,
        } = prepared;

        let segments: Vec<&str> = path.split('/').collect();
        let (ancestors, _leaf) = segments.split_at(segments.len() - 1);

        // ===== Atomic capture boundary =====
        if let Some(expected) = expected_metadata {
            let current = crate::source_metadata::SourceMetadata::read(&orig_file)
                .map_err(MutationError::not_exchanged)?;
            if &current != expected {
                return Err(MutationError::not_exchanged(
                    "Source metadata changed before deletion".into(),
                ));
            }
        }
        let cap_res = unsafe {
            renameatx_np(
                parent_file.as_raw_fd(),
                c_leaf.as_ptr(),
                parent_file.as_raw_fd(),
                c_capture.as_ptr(),
                RENAME_EXCL4,
            )
        };
        if cap_res != 0 {
            // The capture rename is atomic; a failure means no mutation happened.
            return Err(MutationError::not_exchanged(format!(
                "renameatx_np capture failed: {}",
                std::io::Error::last_os_error()
            )));
        }

        // ===== Post-capture phase =====
        self.finish_remove(
            path,
            expected_sha256,
            ancestors,
            &parent_file,
            &c_leaf,
            &c_capture,
            &capture_name,
            &orig_meta,
            orig_file,
            expected_metadata,
            parent_dev,
            parent_ino,
        )
    }

    /// Validate arguments and capture the target identity for a remove. No
    /// mutation of the destination occurs here.
    fn prepare_remove(
        &self,
        path: &str,
        expected_sha256: &str,
        expected_snapshot: Option<&FileSnapshot>,
        expected_mode: Option<u32>,
    ) -> Result<RemovePrepared, String> {
        validate_replace_arguments(path, expected_sha256, &[])?;
        if let Some(mode) = expected_mode
            && mode > 0o777
        {
            return Err(format!("expected mode {:o} exceeds octal 0777", mode));
        }

        self.verify_visible_root()?;

        let current_snap = self
            .read(path, MAX_REPLACE_LIMIT)?
            .ok_or_else(|| format!("target file '{}' does not exist", path))?;

        if current_snap.sha256 != expected_sha256 {
            return Err(format!(
                "expected sha256 mismatch: expected {}, got {}",
                expected_sha256, current_snap.sha256
            ));
        }
        if let Some(mode) = expected_mode
            && current_snap.mode != mode
        {
            return Err(format!(
                "expected mode mismatch for '{}': expected {:o}, got {:o}",
                path, mode, current_snap.mode
            ));
        }

        if let Some(expected) = expected_snapshot
            && &current_snap != expected
        {
            return Err("SOURCE_IDENTITY_CHANGED".to_string());
        }

        let segments: Vec<&str> = path.split('/').collect();
        let (ancestors, leaf_name) = segments.split_at(segments.len() - 1);
        let leaf_name = leaf_name[0];

        let parent_file = open_parent_dir(self, ancestors)?;
        let parent_meta = parent_file
            .metadata()
            .map_err(|e| format!("failed to stat parent directory: {}", e))?;
        let parent_dev = parent_meta.dev();
        let parent_ino = parent_meta.ino();

        let orig_file = open_hidden_descriptor(&parent_file, leaf_name)?;
        let orig_meta_raw = orig_file
            .metadata()
            .map_err(|e| format!("failed to stat target file: {}", e))?;

        if !orig_meta_raw.file_type().is_file() {
            return Err("target is not a regular file".to_string());
        }
        if orig_meta_raw.nlink() != 1 {
            return Err(format!(
                "target link count {} is not 1",
                orig_meta_raw.nlink()
            ));
        }
        if orig_meta_raw.dev() != current_snap.dev
            || orig_meta_raw.ino() != current_snap.inode
            || (orig_meta_raw.mode() & 0o7777) != current_snap.mode
        {
            return Err("target identity changed since read".to_string());
        }

        #[cfg(target_os = "macos")]
        if std::os::macos::fs::MetadataExt::st_flags(&orig_meta_raw) != 0 {
            return Err("Cannot restore BSD file flags after deletion".into());
        }
        let orig_meta = CapturedMeta::from_file_meta(&orig_meta_raw);

        // Verify root and rewalk parent before capture
        self.verify_visible_root()?;
        let check_parent = open_parent_dir(self, ancestors)?;
        let check_pmeta = check_parent
            .metadata()
            .map_err(|e| format!("failed to stat rechecked parent directory: {}", e))?;
        if check_pmeta.dev() != parent_dev || check_pmeta.ino() != parent_ino {
            return Err("parent directory changed identity before capture".to_string());
        }

        let pid = std::process::id();
        let ts = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let count = REPLACE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let capture_name = format!(".sky_remove_tmp_{}_{}_{}", pid, ts, count);

        let c_leaf =
            CString::new(leaf_name).map_err(|_| "leaf name contains NUL byte".to_string())?;
        let c_capture = CString::new(capture_name.as_bytes())
            .map_err(|_| "capture name contains NUL byte".to_string())?;

        Ok(RemovePrepared {
            parent_file,
            c_leaf,
            c_capture,
            capture_name,
            orig_meta,
            orig_file,
            parent_dev,
            parent_ino,
        })
    }

    /// Post-capture phase of the atomic remove. The destination has already been
    /// renamed away into the hidden capture file; verify the absence, unlink the
    /// capture, and on any failure reverse the capture and classify how far the
    /// reversal got so callers can fail closed.
    #[allow(clippy::too_many_arguments)]
    fn finish_remove(
        &self,
        path: &str,
        expected_sha256: &str,
        ancestors: &[&str],
        parent_file: &File,
        c_leaf: &CString,
        c_capture: &CString,
        capture_name: &str,
        orig_meta: &CapturedMeta,
        orig_file: File,
        expected_metadata: Option<&crate::source_metadata::SourceMetadata>,
        parent_dev: u64,
        parent_ino: u64,
    ) -> Result<(), MutationError> {
        let orig_file_held = orig_file;

        let post_capture_closure = (|| -> Result<(), String> {
            read_and_verify_backup(parent_file, capture_name, expected_sha256, orig_meta)?;

            // Root.read(originalpath) must be None
            let absent_snap = self.read(path, MAX_REPLACE_LIMIT)?;
            if absent_snap.is_some() {
                return Err("original path still present after capture".to_string());
            }

            self.verify_visible_root()?;
            let post_parent = open_parent_dir(self, ancestors)?;
            let post_pmeta = post_parent
                .metadata()
                .map_err(|e| format!("failed to stat rechecked parent after capture: {}", e))?;
            if post_pmeta.dev() != parent_dev || post_pmeta.ino() != parent_ino {
                return Err(
                    "parent directory changed identity after capture verification".to_string(),
                );
            }

            // Sync parent directory while captured backup retained
            parent_file.sync_all().map_err(|e| {
                format!(
                    "failed to sync parent directory before backup removal: {}",
                    e
                )
            })?;

            // Final identity gate immediately before unlink: reopen VISIBLE capture name via same parent
            let final_backup_file = open_hidden_descriptor(parent_file, capture_name)?;
            let final_backup_meta = final_backup_file
                .metadata()
                .map_err(|e| format!("failed to stat final backup before unlink: {}", e))?;

            if !final_backup_meta.file_type().is_file()
                || final_backup_meta.nlink() != 1
                || final_backup_meta.dev() != orig_meta.dev
                || final_backup_meta.ino() != orig_meta.ino
                || final_backup_meta.mode() != orig_meta.mode
                || final_backup_meta.len() != orig_meta.size
            {
                return Err("final backup identity conflict immediately before unlink".to_string());
            }

            if let Some(expected) = expected_metadata
                && crate::source_metadata::SourceMetadata::read(&final_backup_file)? != *expected
            {
                return Err("Source metadata changed during deletion".into());
            }
            let unlink_res = unsafe { unlinkat(parent_file.as_raw_fd(), c_capture.as_ptr(), 0) };
            if unlink_res != 0 {
                return Err(format!(
                    "failed to unlink captured backup file '{}': {}",
                    capture_name,
                    std::io::Error::last_os_error()
                ));
            }

            drop(orig_file_held);
            Ok(())
        })();

        match post_capture_closure {
            Ok(()) => Ok(()),
            Err(verify_err) => {
                let backup_file_res = open_hidden_descriptor(parent_file, capture_name);
                let can_restore = match backup_file_res {
                    Ok(b_file) => match b_file.metadata() {
                        Ok(bm) => bm.dev() == orig_meta.dev && bm.ino() == orig_meta.ino,
                        Err(_) => false,
                    },
                    Err(_) => false,
                };

                if can_restore {
                    // Restoration using RENAME_EXCL to never overwrite external replacement
                    let restore_res = unsafe {
                        renameatx_np(
                            parent_file.as_raw_fd(),
                            c_capture.as_ptr(),
                            parent_file.as_raw_fd(),
                            c_leaf.as_ptr(),
                            RENAME_EXCL4,
                        )
                    };
                    if restore_res != 0 {
                        Err(MutationError::left_mutated(
                            format!(
                                "{}; restore failed: {}; recovery capture preserved at '{}'",
                                verify_err,
                                std::io::Error::last_os_error(),
                                capture_name
                            ),
                            Some(capture_name.to_string()),
                        ))
                    } else {
                        // BUG 2 fix: the restore rename is not proof of restoration.
                        // Re-read the restored destination and require the original
                        // content hash, permission mode and dev/inode identity before
                        // trusting the reversal; otherwise fail closed as `LeftMutated`.
                        let restored_exact = self
                            .read(path, MAX_REPLACE_LIMIT)
                            .ok()
                            .flatten()
                            .is_some_and(|snap| {
                                snap.sha256 == expected_sha256
                                    && snap.dev == orig_meta.dev
                                    && snap.inode == orig_meta.ino
                                    && (snap.mode & 0o777) == (orig_meta.mode & 0o777)
                            });
                        if !restored_exact {
                            Err(MutationError::left_mutated(
                                format!(
                                    "{}; restore validation failed: restored destination does not match original content/mode/identity; recovery capture preserved at '{}'",
                                    verify_err, capture_name
                                ),
                                Some(capture_name.to_string()),
                            ))
                        } else {
                            Err(MutationError::reversed(verify_err))
                        }
                    }
                } else {
                    Err(MutationError::left_mutated(
                        format!(
                            "{}; restore skipped due to identity conflict; recovery location preserved at '{}'",
                            verify_err, capture_name
                        ),
                        Some(capture_name.to_string()),
                    ))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn test_replace_success_stale_mode_empty_and_full() {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_replace_success_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();

        let sub = canonical_root.join("sub");
        fs::create_dir_all(&sub).unwrap();

        let root = Root::open(&canonical_root).unwrap();

        // 1. Create initial file
        let initial_bytes = b"hello initial file content";
        let initial_snap = root.create("sub/file.txt", initial_bytes, 0o640).unwrap();
        let initial_sha = initial_snap.sha256;
        let initial_ino = initial_snap.inode;

        // 2. Stale mismatch performs ZERO mutation
        let wrong_sha = "0000000000000000000000000000000000000000000000000000000000000000";
        let stale_res = root.replace("sub/file.txt", wrong_sha, b"should not be written");
        assert!(stale_res.is_err());
        let read_after_stale = root.read("sub/file.txt", 1024).unwrap().unwrap();
        assert_eq!(read_after_stale.bytes, initial_bytes);
        assert_eq!(read_after_stale.inode, initial_ino);

        // 3. Successful replace with mode preservation
        let new_bytes = b"updated content successfully";
        let replace_snap = root
            .replace("sub/file.txt", &initial_sha, new_bytes)
            .expect("atomic replace should succeed");
        assert_eq!(replace_snap.bytes, new_bytes);
        assert_eq!(replace_snap.mode & 0o777, 0o640);
        assert_ne!(replace_snap.inode, initial_ino);

        let read_after_replace = root.read("sub/file.txt", 1024).unwrap().unwrap();
        assert_eq!(read_after_replace.bytes, new_bytes);
        assert_eq!(read_after_replace.mode & 0o777, 0o640);
        assert_eq!(read_after_replace.inode, replace_snap.inode);

        // 4. Empty file replacement
        let empty_file_snap = root.create("sub/empty.bin", b"", 0o600).unwrap();
        let empty_sha = empty_file_snap.sha256;
        let replace_empty_snap = root
            .replace("sub/empty.bin", &empty_sha, b"now non empty")
            .unwrap();
        assert_eq!(replace_empty_snap.bytes, b"now non empty");
        assert_eq!(replace_empty_snap.mode & 0o777, 0o600);

        // 5. Replace to empty
        let non_empty_sha = replace_empty_snap.sha256;
        let back_to_empty = root.replace("sub/empty.bin", &non_empty_sha, b"").unwrap();
        assert_eq!(back_to_empty.bytes, b"");
        assert_eq!(back_to_empty.mode & 0o777, 0o600);

        // 6. Up to 4MiB file
        let full_4mb = vec![0x5a; MAX_REPLACE_LIMIT];
        let full_sha = sha256::hex(&full_4mb);
        let snap_4mb = root
            .replace("sub/empty.bin", &back_to_empty.sha256, &full_4mb)
            .unwrap();
        assert_eq!(snap_4mb.sha256, full_sha);
        assert_eq!(snap_4mb.bytes.len(), MAX_REPLACE_LIMIT);

        let _ = fs::remove_dir_all(&canonical_root);
    }

    #[test]
    fn test_replace_protected_paths_links_and_absent() {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_replace_security_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();

        let root = Root::open(&canonical_root).unwrap();

        let dummy_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

        // 1. Protected paths
        assert!(root.replace("AGENTS.md", dummy_sha, b"x").is_err());
        assert!(root.replace("agents.md", dummy_sha, b"x").is_err());
        assert!(root.replace("LICENSE", dummy_sha, b"x").is_err());
        assert!(root.replace("license", dummy_sha, b"x").is_err());

        // 2. Non-existent target
        assert!(root.replace("nonexistent.txt", dummy_sha, b"x").is_err());

        // 3. Hard links denied (nlink > 1)
        let link_snap = root.create("orig.txt", b"link test", 0o644).unwrap();
        let orig_path = canonical_root.join("orig.txt");
        let link_path = canonical_root.join("hardlink.txt");
        fs::hard_link(&orig_path, &link_path).unwrap();

        let replace_hardlink = root.replace("orig.txt", &link_snap.sha256, b"new");
        assert!(replace_hardlink.is_err());

        // 4. Over 4MiB bytes denied
        let over_limit = vec![0u8; MAX_REPLACE_LIMIT + 1];
        assert!(
            root.replace("orig.txt", &link_snap.sha256, &over_limit)
                .is_err()
        );

        // 5. Invalid expected_sha256 syntax
        assert!(
            root.replace("orig.txt", "not-a-valid-hash", b"new")
                .is_err()
        );
        assert!(
            root.replace(
                "orig.txt",
                "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855",
                b"new"
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&canonical_root);
    }

    #[test]
    fn test_remove_success_and_stale_hash() {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_remove_success_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();

        let sub = canonical_root.join("sub");
        fs::create_dir_all(&sub).unwrap();

        let root = Root::open(&canonical_root).unwrap();

        let initial_bytes = b"content to delete atomically";
        let snap = root.create("sub/file.bin", initial_bytes, 0o644).unwrap();

        // Stale hash -> zero mutation
        let wrong_sha = "0000000000000000000000000000000000000000000000000000000000000000";
        assert!(root.remove("sub/file.bin", wrong_sha).is_err());
        assert!(canonical_root.join("sub/file.bin").exists());

        // Successful remove
        assert!(root.remove("sub/file.bin", &snap.sha256).is_ok());
        assert!(!canonical_root.join("sub/file.bin").exists());
        assert!(root.read("sub/file.bin", 1024).unwrap().is_none());

        // Repeated remove fails
        assert!(root.remove("sub/file.bin", &snap.sha256).is_err());

        let _ = fs::remove_dir_all(&canonical_root);
    }

    #[test]
    fn test_remove_protected_links_and_absent() {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_remove_security_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();

        let root = Root::open(&canonical_root).unwrap();
        let dummy_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

        // Protected paths rejected
        assert!(root.remove("AGENTS.md", dummy_sha).is_err());
        assert!(root.remove("agents.md", dummy_sha).is_err());
        assert!(root.remove("LICENSE", dummy_sha).is_err());
        assert!(root.remove("license", dummy_sha).is_err());

        // Absent target rejected
        assert!(root.remove("nonexistent.txt", dummy_sha).is_err());

        // Hard link rejected
        let link_snap = root.create("file.txt", b"link data", 0o644).unwrap();
        let orig_path = canonical_root.join("file.txt");
        let link_path = canonical_root.join("hardlink.txt");
        fs::hard_link(&orig_path, &link_path).unwrap();
        assert!(root.remove("file.txt", &link_snap.sha256).is_err());
        assert!(orig_path.exists());

        let _ = fs::remove_dir_all(&canonical_root);
    }

    #[test]
    fn test_replace_and_remove_with_mode_reject_metadata_only_staleness() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_mode_fence_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();
        let root = Root::open(&canonical_root).unwrap();
        let snap = root.create("file.txt", b"original", 0o644).unwrap();
        let path = canonical_root.join("file.txt");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        let stale = root.replace_with_mode("file.txt", &snap.sha256, 0o644, b"changed");
        assert!(stale.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o777
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let replaced = root
            .replace_with_mode("file.txt", &snap.sha256, 0o644, b"changed")
            .unwrap();
        assert_eq!(replaced.bytes, b"changed");
        assert_eq!(replaced.mode, 0o644);

        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            root.remove_with_mode("file.txt", &replaced.sha256, 0o644)
                .is_err()
        );
        assert!(path.exists());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            root.remove_with_mode("file.txt", &replaced.sha256, 0o644)
                .is_ok()
        );
        assert!(!path.exists());

        let _ = fs::remove_dir_all(&canonical_root);
    }

    fn test_root(tag: &str) -> (std::path::PathBuf, Root) {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_progress_{tag}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();
        let root = Root::open(&canonical_root).unwrap();
        (canonical_root, root)
    }

    // BUG 1 regression: a failure before the atomic exchange must be classified
    // `NotExchanged` with no recovery file, so the apply loop can trust that the
    // destination is byte-for-byte untouched and never miscount it as a mutation.
    #[test]
    fn pre_exchange_failures_are_classified_not_exchanged() {
        let (dir, root) = test_root("preexchange");
        let snap = root.create("file.txt", b"original", 0o644).unwrap();
        let path = dir.join("file.txt");
        let zeros = "0".repeat(64);

        // Missing target.
        let err = root
            .replace_with_mode("missing.txt", &zeros, 0o644, b"x")
            .unwrap_err();
        assert_eq!(err.progress, MutationProgress::NotExchanged);
        assert!(!err.is_left_mutated());
        assert_eq!(err.recovery, None);

        // Content-hash mismatch (stale expectation).
        let err = root
            .replace_with_mode("file.txt", &zeros, 0o644, b"x")
            .unwrap_err();
        assert_eq!(err.progress, MutationProgress::NotExchanged);
        assert_eq!(err.recovery, None);

        // Mode mismatch is also a pre-exchange fence.
        let err = root
            .replace_with_mode("file.txt", &snap.sha256, 0o600, b"x")
            .unwrap_err();
        assert_eq!(err.progress, MutationProgress::NotExchanged);

        // remove_with_mode pre-capture failures classify the same way.
        let err = root
            .remove_with_mode("file.txt", &zeros, 0o644)
            .unwrap_err();
        assert_eq!(err.progress, MutationProgress::NotExchanged);
        let err = root
            .remove_with_mode("file.txt", &snap.sha256, 0o600)
            .unwrap_err();
        assert_eq!(err.progress, MutationProgress::NotExchanged);

        // Nothing was mutated: the destination keeps its original bytes and mode.
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(path.exists());

        // A successful operation returns Ok rather than a progress error.
        let ok = root.replace_with_mode("file.txt", &snap.sha256, 0o644, b"changed");
        assert!(ok.is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    // BUG 1/2 regression: when a concurrent metadata-only corruption lands in the
    // post-exchange window, the primitive must never report success while the
    // destination is corrupted — it either reverses verifiably (`Reversed`) or
    // reports `LeftMutated` with a recovery location. This loops because the exact
    // window is narrow; the fail-closed invariant is asserted on every iteration
    // regardless of whether the race is hit, so the test is not timing-flaky.
    #[test]
    fn post_exchange_corruption_is_never_adopted_silently() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

        for _ in 0..40 {
            let (dir, root) = test_root("postexchange");
            let snap = root.create("target.txt", b"original", 0o644).unwrap();
            let path = dir.join("target.txt");
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = Arc::clone(&stop);
            let path_thread = path.clone();
            // Continuously chmod the destination; in the post-exchange window this
            // either trips the post-swap validation or corrupts the inverse swap.
            let beater = std::thread::spawn(move || {
                while !stop_thread.load(AtomicOrdering::Relaxed) {
                    let _ = fs::set_permissions(&path_thread, fs::Permissions::from_mode(0o600));
                    let _ = fs::set_permissions(&path_thread, fs::Permissions::from_mode(0o644));
                }
            });

            let outcome = root.replace_with_mode("target.txt", &snap.sha256, 0o644, b"candidate");
            stop.store(true, AtomicOrdering::Relaxed);
            beater.join().unwrap();

            match outcome {
                Ok(snap_out) => {
                    // A clean success must really be clean: candidate bytes, correct mode.
                    assert_eq!(snap_out.bytes, b"candidate");
                    assert_eq!(fs::read(&path).unwrap(), b"candidate");
                    assert_eq!(
                        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                        0o644
                    );
                }
                Err(err) => {
                    // Any failure is classified. If the destination is corrupted it must
                    // be `LeftMutated` and reference a recovery location; if the primitive
                    // reversed verifiably the destination is original again.
                    if err.is_left_mutated() {
                        assert!(
                            err.recovery.is_some(),
                            "left-mutated must reference recovery temp"
                        );
                    }
                    // In all error cases the destination is never silently half-written:
                    // it is either original, or the error is `LeftMutated` (fail closed).
                    if !err.is_left_mutated() {
                        assert_eq!(fs::read(&path).unwrap(), b"original");
                        assert_eq!(
                            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                            0o644
                        );
                    }
                }
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
const LOCK_EX: c_int = 2;
#[cfg(any(target_os = "macos", target_os = "linux"))]
const LOCK_NB: c_int = 4;
#[cfg(any(target_os = "macos", target_os = "linux"))]
const LOCK_UN: c_int = 8;

#[cfg(any(target_os = "macos", target_os = "linux"))]
unsafe extern "C" {
    fn flock(fd: c_int, operation: c_int) -> c_int;
}

/// A non-blocking exclusive lease on an opened project directory.
#[derive(Debug)]
#[must_use = "hold the lock through publication and any rollback"]
pub struct ApplyLock {
    file: File,
}

impl Drop for ApplyLock {
    fn drop(&mut self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        unsafe {
            flock(self.file.as_raw_fd(), LOCK_UN);
        }
    }
}

impl Root {
    /// Serialize source publication across the CLI and approval-based applies.
    pub fn lock_apply(&self) -> Result<ApplyLock, String> {
        self.verify_visible_root()?;

        let dot = CString::new(".").map_err(|e| e.to_string())?;
        let raw_fd = unsafe {
            openat(
                self.fd.as_raw_fd(),
                dot.as_ptr(),
                O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
            )
        };
        if raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "failed to open root directory description: {}",
                err
            ));
        }

        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let file = File::from(owned);

        let meta = file
            .metadata()
            .map_err(|e| format!("failed to stat directory descriptor: {}", e))?;
        if !meta.is_dir() {
            return Err("target is not a directory".to_string());
        }
        if meta.dev() != self.dev || meta.ino() != self.inode {
            return Err(format!(
                "directory identity drift: expected dev={}, ino={}; got dev={}, ino={}",
                self.dev,
                self.inode,
                meta.dev(),
                meta.ino()
            ));
        }

        let res = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if res != 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("failed to acquire lock on directory: {}", err));
        }

        let lock = ApplyLock { file };

        self.verify_visible_root()?;

        let meta_after = lock
            .file
            .metadata()
            .map_err(|e| format!("failed to re-stat directory descriptor: {}", e))?;
        if !meta_after.is_dir() {
            return Err("target is not a directory after lock".to_string());
        }
        if meta_after.dev() != self.dev || meta_after.ino() != self.inode {
            return Err(format!(
                "directory identity drift after lock: expected dev={}, ino={}; got dev={}, ino={}",
                self.dev,
                self.inode,
                meta_after.dev(),
                meta_after.ino()
            ));
        }

        Ok(lock)
    }
}
