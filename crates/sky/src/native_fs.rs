// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

// Native rooted filesystem read backend.
//
// Provides descriptor-relative openat-based reads constrained to a pinned root directory.
// Enforces O_NOFOLLOW_ANY, parent directory chaining, O_NOFOLLOW leaf opening,
// bounded reads, hash computation, and strict before/after metadata + reopen stability checks.

use std::borrow::Cow;
use std::ffi::CString;
#[cfg(target_os = "macos")]
use std::ffi::c_char;
use std::ffi::c_int;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use crate::contract::validate_path_syntax;
use crate::sha256;

/// Device, inode, mode, size and the modification and change time pairs.
pub type FileMetadata = (u64, u64, u32, u64, i64, i64, i64, i64);

// macOS-specific open flags verified by controller
#[cfg(target_os = "macos")]
const O_RDONLY: c_int = 0x0000;
#[cfg(target_os = "macos")]
const O_NONBLOCK: c_int = 0x0004;
#[cfg(target_os = "macos")]
const O_NOFOLLOW: c_int = 0x0100;
#[cfg(target_os = "macos")]
const O_DIRECTORY: c_int = 0x0010_0000;
#[cfg(target_os = "macos")]
const O_CLOEXEC: c_int = 0x0100_0000;
#[cfg(target_os = "macos")]
const O_NOFOLLOW_ANY: c_int = 0x2000_0000;

#[cfg(target_os = "macos")]
const ENOENT: i32 = 2;

#[cfg(target_os = "linux")]
use crate::linux_posix::{
    ENOENT, O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, O_NONBLOCK, O_RDONLY, open, openat,
};

#[cfg(target_os = "macos")]
const ROOT_OPEN_FLAGS: c_int = O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC;
#[cfg(target_os = "linux")]
const ROOT_OPEN_FLAGS: c_int = O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC;

const MAX_READ_LIMIT: usize = 4_194_304;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub mode: u32,
    pub dev: u64,
    pub inode: u64,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl FileSnapshot {
    pub(crate) fn matches_settled_metadata(
        &self,
        (dev, ino, mode, size, mt, mtn, ct, ctn): FileMetadata,
    ) -> bool {
        dev == self.dev
            && ino == self.inode
            && mode == self.mode
            && size == self.bytes.len() as u64
            && crate::revision::hash_cache_probe((dev, ino, size, mt, mtn, ct, ctn), &self.sha256)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn metadata_parts(meta: &std::fs::Metadata) -> FileMetadata {
    (
        meta.dev(),
        meta.ino(),
        (meta.mode() & 0o777),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

#[derive(Debug)]
pub struct Root {
    pub(crate) path: PathBuf,
    pub(crate) fd: OwnedFd,
    pub(crate) dev: u64,
    pub(crate) inode: u64,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
    fn openat(fd: c_int, path: *const c_char, oflag: c_int, ...) -> c_int;
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Root {
    /// Opens and pins an ordinary root directory with an owned descriptor.
    pub fn open(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err(format!("root path '{}' must be absolute", path.display()));
        }

        let c_path = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| "root path contains NUL byte".to_string())?;

        // Root initial opening: O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC
        // SAFETY: c_path is a valid non-NUL CString pointer.
        let raw_fd = unsafe { open(c_path.as_ptr(), ROOT_OPEN_FLAGS) };
        if raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "failed to open root directory '{}': {}",
                path.display(),
                err
            ));
        }

        // SAFETY: raw_fd is a valid, freshly opened file descriptor, transferred into OwnedFd.
        let owned_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let file = File::from(owned_fd);
        let meta = file
            .metadata()
            .map_err(|e| format!("failed to read root metadata: {}", e))?;

        if !meta.is_dir() {
            return Err(format!("root path '{}' is not a directory", path.display()));
        }

        let dev = meta.dev();
        let inode = meta.ino();
        let fd = file.into();

        Ok(Root {
            path: path.to_path_buf(),
            fd,
            dev,
            inode,
        })
    }

    /// Re-checks visible root identity by reopening original visible root with
    /// O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC and comparing dev and ino.
    pub(crate) fn verify_visible_root(&self) -> Result<(), String> {
        let c_path = CString::new(self.path.as_os_str().as_encoded_bytes())
            .map_err(|_| "root path contains NUL byte".to_string())?;

        // SAFETY: c_path is a valid non-NUL CString pointer.
        let raw_fd = unsafe { open(c_path.as_ptr(), ROOT_OPEN_FLAGS) };
        if raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "root path '{}' cannot be reopened with NOFOLLOW_ANY: {}",
                self.path.display(),
                err
            ));
        }

        // SAFETY: raw_fd is valid and closed automatically when dropped.
        let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let file = File::from(owned);
        let meta = file
            .metadata()
            .map_err(|e| format!("failed to stat reopened root: {}", e))?;

        if !meta.is_dir() {
            return Err("reopened root is not a directory".to_string());
        }

        if meta.dev() != self.dev || meta.ino() != self.inode {
            return Err(format!(
                "root identity drift detected: expected dev={}, ino={}; got dev={}, ino={}",
                self.dev,
                self.inode,
                meta.dev(),
                meta.ino()
            ));
        }

        Ok(())
    }

    /// Reads a file relative to root. Returns None ONLY on definite absent leaf or missing ancestor.
    pub fn read(&self, relative: &str, max_bytes: usize) -> Result<Option<FileSnapshot>, String> {
        self.read_with_expected(relative, max_bytes, None)
            .map(|snapshot| snapshot.map(Cow::into_owned))
    }

    /// Reuses previously captured, digest-verified bytes only on a settled
    /// cache hit. Root, leaf-reopen, metadata stability and input-pin checks
    /// still run.
    pub(crate) fn read_with_expected<'a>(
        &self,
        relative: &str,
        max_bytes: usize,
        expected: Option<&'a FileSnapshot>,
    ) -> Result<Option<Cow<'a, FileSnapshot>>, String> {
        if max_bytes > MAX_READ_LIMIT {
            return Err(format!(
                "max_bytes {} exceeds maximum limit {}",
                max_bytes, MAX_READ_LIMIT
            ));
        }

        validate_path_syntax(relative, false)?;

        // Re-check visible root identity before operation
        self.verify_visible_root()?;

        let res = self.do_read_with_expected(relative, max_bytes, expected);

        // Independent source review correction: EVERY operation reopens original visible root
        // and compares dev/ino before and after, including all successful None exits.
        let root_recheck = self.verify_visible_root();

        match (res, root_recheck) {
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(e),
            (Ok(val), Ok(())) => {
                #[cfg(feature = "study-public-inputs")]
                if let Some(ref snapshot) = val {
                    crate::contract::verify_study_public_input(relative, &snapshot.sha256)?;
                }
                Ok(val)
            }
        }
    }

    /// Metadata-only variant of `read`: identical descriptor-relative traversal
    /// and leaf validation (regular file, nlink == 1, no special mode bits),
    /// but no content read or hashing. Sound for callers that need only the
    /// verified leaf identity: the O_NOFOLLOW open plus fstat on the owned
    /// descriptor proves the inspected inode is the opened object; the
    /// reopen/stability gates in `read` exist only to bind content hashes to
    /// metadata, which is meaningless when no content is consumed.
    pub fn read_metadata(&self, relative: &str) -> Result<Option<FileMetadata>, String> {
        validate_path_syntax(relative, false)?;
        self.verify_visible_root()?;
        let res = self
            .open_metadata_file(relative)
            .map(|opened| opened.map(|(_, meta)| metadata_parts(&meta)));
        let root_recheck = self.verify_visible_root();
        match (res, root_recheck) {
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(e),
            (Ok(val), Ok(())) => Ok(val),
        }
    }

    /// Bind the attribute capture to the same ordinary inode just read by the caller.
    pub fn read_xattrs(
        &self,
        relative: &str,
        snap: &FileSnapshot,
    ) -> Result<crate::file_xattrs::FileXattrs, String> {
        self.read_bound_metadata(relative, snap, crate::file_xattrs::FileXattrs::read)
    }

    pub fn read_source_metadata(
        &self,
        relative: &str,
        snap: &FileSnapshot,
    ) -> Result<crate::source_metadata::SourceMetadata, String> {
        self.read_bound_metadata(relative, snap, crate::source_metadata::SourceMetadata::read)
    }

    fn read_bound_metadata<T>(
        &self,
        relative: &str,
        snap: &FileSnapshot,
        read: impl FnOnce(&File) -> Result<T, String>,
    ) -> Result<T, String> {
        validate_path_syntax(relative, false)?;
        self.verify_visible_root()?;
        let (file, before) = self
            .open_metadata_file(relative)?
            .ok_or("File disappeared before extended attributes were read")?;
        if (before.dev(), before.ino(), before.mode() & 0o7777) != (snap.dev, snap.inode, snap.mode)
        {
            return Err("Source changed before extended attributes were read".into());
        }
        let attributes = read(&file)?;
        if self.read_metadata(relative)? != Some(metadata_parts(&before)) {
            return Err("Source changed while reading extended attributes".into());
        }
        Ok(attributes)
    }

    fn open_metadata_file(
        &self,
        relative: &str,
    ) -> Result<Option<(File, std::fs::Metadata)>, String> {
        let segments: Vec<&str> = relative.split('/').collect();
        if segments.is_empty() {
            return Err("empty relative path segments".to_string());
        }
        let (ancestors, leaf_name) = segments.split_at(segments.len() - 1);
        let leaf_name = leaf_name[0];
        let mut current_fd_holder: Option<File> = None;
        for seg in ancestors {
            let parent_raw: RawFd = match &current_fd_holder {
                Some(f) => f.as_raw_fd(),
                None => self.fd.as_raw_fd(),
            };
            let c_seg =
                CString::new(*seg).map_err(|_| format!("segment '{}' contains NUL byte", seg))?;
            // SAFETY: parent_raw is a live open descriptor. c_seg is valid non-NUL.
            let next_raw = unsafe {
                openat(
                    parent_raw,
                    c_seg.as_ptr(),
                    O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
                )
            };
            if next_raw < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ENOENT) {
                    return Ok(None);
                }
                return Err(format!(
                    "failed to traverse ancestor '{}' in '{}': {}",
                    seg, relative, err
                ));
            }
            // SAFETY: next_raw is a valid newly opened directory descriptor.
            let next_owned = unsafe { OwnedFd::from_raw_fd(next_raw) };
            // A successful O_DIRECTORY open already proves the descriptor type.
            current_fd_holder = Some(File::from(next_owned));
        }

        let parent_raw: RawFd = match &current_fd_holder {
            Some(f) => f.as_raw_fd(),
            None => self.fd.as_raw_fd(),
        };
        let c_leaf = CString::new(leaf_name)
            .map_err(|_| format!("leaf name '{}' contains NUL byte", leaf_name))?;
        // SAFETY: parent_raw is live open descriptor, c_leaf valid non-NUL.
        let leaf_raw = unsafe {
            openat(
                parent_raw,
                c_leaf.as_ptr(),
                O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
            )
        };
        if leaf_raw < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ENOENT) {
                return Ok(None);
            }
            return Err(format!(
                "failed to open leaf '{}' in '{}': {}",
                leaf_name, relative, err
            ));
        }
        // SAFETY: leaf_raw is a valid newly opened leaf descriptor.
        let leaf_owned = unsafe { OwnedFd::from_raw_fd(leaf_raw) };
        let leaf_file = File::from(leaf_owned);
        let meta = leaf_file
            .metadata()
            .map_err(|e| format!("failed to stat leaf '{}': {}", leaf_name, e))?;
        if !meta.is_file() {
            return Err(format!(
                "leaf '{}' is not a regular file (directory, FIFO, or special)",
                leaf_name
            ));
        }
        if meta.nlink() != 1 {
            return Err(format!(
                "leaf '{}' has nlink={}, expected 1",
                leaf_name,
                meta.nlink()
            ));
        }
        if (meta.mode() & 0o7000) != 0 {
            return Err(format!(
                "leaf '{}' has unsupported special mode bits: 0o{:o}",
                leaf_name,
                meta.mode()
            ));
        }
        Ok(Some((leaf_file, meta)))
    }

    fn do_read(&self, relative: &str, max_bytes: usize) -> Result<Option<FileSnapshot>, String> {
        self.do_read_with_expected(relative, max_bytes, None)
            .map(|snapshot| snapshot.map(Cow::into_owned))
    }

    fn do_read_with_expected<'a>(
        &self,
        relative: &str,
        max_bytes: usize,
        expected: Option<&'a FileSnapshot>,
    ) -> Result<Option<Cow<'a, FileSnapshot>>, String> {
        let segments: Vec<&str> = relative.split('/').collect();
        if segments.is_empty() {
            return Err("empty relative path segments".to_string());
        }

        let (ancestors, leaf_name) = segments.split_at(segments.len() - 1);
        let leaf_name = leaf_name[0];

        // Traverse ancestors using openat starting from self.fd
        let mut current_fd_holder: Option<File> = None;

        for seg in ancestors {
            let parent_raw: RawFd = match &current_fd_holder {
                Some(f) => f.as_raw_fd(),
                None => self.fd.as_raw_fd(),
            };

            let c_seg =
                CString::new(*seg).map_err(|_| format!("segment '{}' contains NUL byte", seg))?;

            // SAFETY: parent_raw is a live open descriptor. c_seg is valid non-NUL.
            let next_raw = unsafe {
                openat(
                    parent_raw,
                    c_seg.as_ptr(),
                    O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC,
                )
            };

            if next_raw < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(ENOENT) {
                    // Missing ordinary ancestor -> return None
                    return Ok(None);
                }
                return Err(format!(
                    "failed to traverse ancestor '{}' in '{}': {}",
                    seg, relative, err
                ));
            }

            // SAFETY: next_raw is a valid newly opened directory descriptor transferred to OwnedFd.
            let next_owned = unsafe { OwnedFd::from_raw_fd(next_raw) };
            current_fd_holder = Some(File::from(next_owned));
        }

        // We now have parent descriptor
        let parent_raw: RawFd = match &current_fd_holder {
            Some(f) => f.as_raw_fd(),
            None => self.fd.as_raw_fd(),
        };

        let c_leaf = CString::new(leaf_name)
            .map_err(|_| format!("leaf name '{}' contains NUL byte", leaf_name))?;

        // Open leaf: O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC
        // SAFETY: parent_raw is live open descriptor, c_leaf is valid non-NUL.
        let leaf_raw = unsafe {
            openat(
                parent_raw,
                c_leaf.as_ptr(),
                O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
            )
        };

        if leaf_raw < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ENOENT) {
                // Definite absent leaf -> return None
                return Ok(None);
            }
            return Err(format!(
                "failed to open leaf '{}' in '{}': {}",
                leaf_name, relative, err
            ));
        }

        // SAFETY: leaf_raw is a valid newly opened leaf descriptor.
        let leaf_owned = unsafe { OwnedFd::from_raw_fd(leaf_raw) };
        let mut leaf_file = File::from(leaf_owned);

        // Pre-read metadata verification
        let pre_meta = leaf_file
            .metadata()
            .map_err(|e| format!("failed to stat leaf '{}': {}", leaf_name, e))?;

        if !pre_meta.is_file() {
            return Err(format!(
                "leaf '{}' is not a regular file (directory, FIFO, or special)",
                leaf_name
            ));
        }

        if pre_meta.nlink() != 1 {
            return Err(format!(
                "leaf '{}' has nlink={}, expected 1",
                leaf_name,
                pre_meta.nlink()
            ));
        }

        if (pre_meta.mode() & 0o7000) != 0 {
            return Err(format!(
                "leaf '{}' has unsupported special mode bits: 0o{:o}",
                leaf_name,
                pre_meta.mode()
            ));
        }

        let pre_dev = pre_meta.dev();
        let pre_ino = pre_meta.ino();
        let pre_size = pre_meta.size();
        let pre_mtime = pre_meta.mtime();
        let pre_mtime_nsec = pre_meta.mtime_nsec();
        let pre_ctime = pre_meta.ctime();
        let pre_ctime_nsec = pre_meta.ctime_nsec();
        let mode = (pre_meta.mode() & 0o777) as u32;

        if pre_size > max_bytes as u64 {
            return Err(format!(
                "file size {} exceeds maximum requested bytes {}",
                pre_size, max_bytes
            ));
        }

        let cached = expected
            .filter(|expected| expected.matches_settled_metadata(metadata_parts(&pre_meta)));
        let snapshot = match cached {
            Some(expected) => Cow::Borrowed(expected),
            None => {
                // Bounded read: read up to max_bytes + 1.
                let mut buf = Vec::with_capacity(pre_size as usize + 1);
                (&mut leaf_file)
                    .take(max_bytes as u64 + 1)
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("failed to read leaf '{}': {}", leaf_name, e))?;
                if buf.len() > max_bytes {
                    return Err(format!(
                        "leaf '{}' content exceeds max_bytes limit {}",
                        leaf_name, max_bytes
                    ));
                }
                Cow::Owned(FileSnapshot {
                    sha256: sha256::hex(&buf),
                    bytes: buf,
                    mode,
                    dev: pre_dev,
                    inode: pre_ino,
                })
            }
        };

        // MANDATORY final leaf identity gate:
        // After bounded read and SHA computation, reopen leaf AGAIN via same still-owned parent fd
        // using O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC.
        // SAFETY: parent_raw is still valid because current_fd_holder / self.fd is alive.
        let reopen_leaf_raw = unsafe {
            openat(
                parent_raw,
                c_leaf.as_ptr(),
                O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC,
            )
        };

        if reopen_leaf_raw < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "mandatory leaf reopen check failed for '{}': {}",
                leaf_name, err
            ));
        }

        // SAFETY: reopen_leaf_raw is valid newly opened descriptor.
        let reopen_owned = unsafe { OwnedFd::from_raw_fd(reopen_leaf_raw) };
        let reopen_file = File::from(reopen_owned);
        let reopen_meta = reopen_file
            .metadata()
            .map_err(|e| format!("failed to stat reopened leaf '{}': {}", leaf_name, e))?;

        if !reopen_meta.is_file() || reopen_meta.nlink() != 1 {
            return Err(format!(
                "reopened leaf '{}' is not regular file with nlink==1",
                leaf_name
            ));
        }

        // Check original descriptor metadata stability
        let post_orig_meta = leaf_file
            .metadata()
            .map_err(|e| format!("failed to restat original leaf descriptor: {}", e))?;

        if post_orig_meta.dev() != pre_dev
            || post_orig_meta.ino() != pre_ino
            || post_orig_meta.mode() != pre_meta.mode()
            || post_orig_meta.size() != pre_size
            || post_orig_meta.mtime() != pre_mtime
            || post_orig_meta.mtime_nsec() != pre_mtime_nsec
            || post_orig_meta.ctime() != pre_ctime
            || post_orig_meta.ctime_nsec() != pre_ctime_nsec
        {
            return Err(format!(
                "leaf '{}' metadata drifted during read on original descriptor",
                leaf_name
            ));
        }

        // Compare reopened leaf metadata with original captured metadata
        if reopen_meta.dev() != pre_dev
            || reopen_meta.ino() != pre_ino
            || reopen_meta.mode() != pre_meta.mode()
            || reopen_meta.size() != pre_size
            || reopen_meta.mtime() != pre_mtime
            || reopen_meta.mtime_nsec() != pre_mtime_nsec
            || reopen_meta.ctime() != pre_ctime
            || reopen_meta.ctime_nsec() != pre_ctime_nsec
        {
            return Err(format!(
                "reopened leaf '{}' metadata does not match captured descriptor",
                leaf_name
            ));
        }

        Ok(Some(snapshot))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl Root {
    pub fn open(_path: &Path) -> Result<Self, String> {
        Err("native_fs is only supported on macOS".to_string())
    }

    pub fn read(&self, _relative: &str, _max_bytes: usize) -> Result<Option<FileSnapshot>, String> {
        Err("native_fs is only supported on macOS".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn test_native_read_basic_and_absent() {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_native_basic_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();

        let sub = canonical_root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let file_path = sub.join("hello.txt");
        let content = b"hello world\n";
        fs::write(&file_path, content).unwrap();

        let root = Root::open(&canonical_root).unwrap();

        // 1. Read existing file
        let snap = root.read("sub/hello.txt", 1024).unwrap().expect("snapshot");
        assert_eq!(snap.bytes, content);
        assert_eq!(snap.sha256, sha256::hex(content));
        assert!(snap.inode > 0);

        // 2. Read absent leaf
        let none_leaf = root.read("sub/missing.txt", 1024).unwrap();
        assert!(none_leaf.is_none());

        // 3. Read absent ancestor
        let none_anc = root.read("nonexistent/missing.txt", 1024).unwrap();
        assert!(none_anc.is_none());

        // 4. Exceed max_bytes
        let err_oversize = root.read("sub/hello.txt", 5);
        assert!(err_oversize.is_err());

        let _ = fs::remove_dir_all(&canonical_root);
    }

    #[test]
    fn test_native_read_symlink_and_ancestor_denial() {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_native_symlink_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();

        // Create file outside
        let outside_dir = std::env::temp_dir().join(format!(
            "sky_test_native_outside_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&outside_dir).unwrap();
        let canonical_outside = fs::canonicalize(&outside_dir).unwrap();
        let secret = canonical_outside.join("secret.txt");
        fs::write(&secret, b"sensitive data").unwrap();

        // Symlink leaf pointing outside
        let link_leaf = canonical_root.join("symleaf.txt");
        symlink(&secret, &link_leaf).unwrap();

        // Symlink ancestor pointing outside
        let link_dir = canonical_root.join("symdir");
        symlink(&canonical_outside, &link_dir).unwrap();

        let root = Root::open(&canonical_root).unwrap();

        // Leaf symlink must be rejected
        let res_leaf = root.read("symleaf.txt", 1024);
        assert!(res_leaf.is_err());

        // Ancestor symlink must be rejected
        let res_dir = root.read("symdir/secret.txt", 1024);
        assert!(res_dir.is_err());

        let _ = fs::remove_dir_all(&canonical_root);
        let _ = fs::remove_dir_all(&canonical_outside);
    }

    #[test]
    fn test_native_read_ancestor_alias_to_same_root_denied() {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_native_alias_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();

        // Create ancestor directory and file
        let anc = canonical_root.join("anc");
        fs::create_dir_all(&anc).unwrap();
        fs::write(anc.join("test.txt"), b"test").unwrap();

        let root = Root::open(&canonical_root).unwrap();

        // Move ordinary ancestor and create symlink with original ancestor name pointing to root itself
        let moved_anc = canonical_root.join("anc_moved");
        fs::rename(&anc, &moved_anc).unwrap();
        symlink(&canonical_root, &anc).unwrap();

        // Now "anc" is a symlink pointing to the same root inode!
        // Reading through "anc/test.txt" must fail because "anc" is a symlink (O_NOFOLLOW).
        let res = root.read("anc/test.txt", 1024);
        assert!(res.is_err());

        let _ = fs::remove_dir_all(&canonical_root);
    }

    #[test]
    fn test_native_read_hardlink_denied() {
        let temp_dir = std::env::temp_dir().join(format!(
            "sky_test_native_hardlink_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&temp_dir).unwrap();
        let canonical_root = fs::canonicalize(&temp_dir).unwrap();

        let orig = canonical_root.join("orig.txt");
        let hardlink = canonical_root.join("link.txt");
        fs::write(&orig, b"content").unwrap();
        fs::hard_link(&orig, &hardlink).unwrap();

        let root = Root::open(&canonical_root).unwrap();
        // nlink is 2, must be rejected
        let res = root.read("orig.txt", 1024);
        assert!(res.is_err());

        let _ = fs::remove_dir_all(&canonical_root);
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Root {
    pub fn read_oci_machine_config(&self) -> Result<Option<FileSnapshot>, String> {
        self.verify_visible_root()?;
        let res = self.do_read(
            ".config/containers/podman/machine/applehv/sky-m3b.json",
            16384,
        );
        let root_recheck = self.verify_visible_root();
        match (res, root_recheck) {
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(e),
            (Ok(val), Ok(())) => Ok(val),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl Root {
    pub fn read_oci_machine_config(&self) -> Result<Option<FileSnapshot>, String> {
        Err("native_fs is only supported on macOS".to_string())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Root {
    pub fn read_oci_connections(&self) -> Result<Option<FileSnapshot>, String> {
        self.verify_visible_root()?;
        let res = self.do_read(".config/containers/podman-connections.json", 16384);
        let root_recheck = self.verify_visible_root();
        match (res, root_recheck) {
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(e),
            (Ok(val), Ok(())) => Ok(val),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
impl Root {
    pub fn read_oci_connections(&self) -> Result<Option<FileSnapshot>, String> {
        Err("native_fs is only supported on macOS".to_string())
    }
}

pub const STAGE_BOUNDS: &str = "STAGE_BOUNDS";
pub const INVALID_STAGE: &str = "INVALID_STAGE";
pub const STAGE_FAILED: &str = "STAGE_FAILED";
pub const STALE_STAGE: &str = "STALE_STAGE";

pub struct StageExpected<'a> {
    pub host_stage: &'a std::path::Path,
    pub host_uid: u32,
    pub host_gid: u32,
}

pub struct StageSnapshot {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    retained_root: Root,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pinned_meta: StageMetadataPin,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Copy, Clone, PartialEq, Eq)]
struct StageMetadataPin {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

fn stage_validate_domain(expected: &StageExpected<'_>) -> Result<(), &'static str> {
    let raw_bytes = expected.host_stage.as_os_str().as_encoded_bytes();
    let len = raw_bytes.len();
    if len == 0 || len > 4096 {
        return Err(STAGE_BOUNDS);
    }

    if expected.host_uid == 0 || expected.host_uid > 2147483647 {
        return Err(INVALID_STAGE);
    }
    if expected.host_gid == 0 || expected.host_gid > 2147483647 {
        return Err(INVALID_STAGE);
    }

    let s = match std::str::from_utf8(raw_bytes) {
        Ok(v) => v,
        Err(_) => return Err(INVALID_STAGE),
    };

    if !s.starts_with('/') || s == "/" || s.ends_with('/') {
        return Err(INVALID_STAGE);
    }

    for c in s.chars() {
        if c.is_control() || c == '\\' {
            return Err(INVALID_STAGE);
        }
    }

    let remainder = &s[1..];
    for part in remainder.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(INVALID_STAGE);
        }
    }

    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn stage_fd_metadata(fd: &std::os::unix::io::OwnedFd) -> Result<StageMetadataPin, &'static str> {
    let dup_fd = match fd.try_clone() {
        Ok(f) => f,
        Err(_) => return Err(STAGE_FAILED),
    };
    let file = File::from(dup_fd);
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(_) => return Err(STAGE_FAILED),
    };

    let file_type = meta.file_type();
    if !file_type.is_dir() {
        return Err(STAGE_FAILED);
    }

    let dev = meta.dev();
    let ino = meta.ino();
    let nlink = meta.nlink();
    let mode = meta.mode();
    let uid = meta.uid();
    let gid = meta.gid();

    if dev == 0 || ino == 0 || nlink == 0 {
        return Err(STAGE_FAILED);
    }

    Ok(StageMetadataPin {
        dev,
        ino,
        mode,
        uid,
        gid,
        nlink,
        size: meta.size(),
        mtime: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
    })
}

pub fn read_stage_constraints(expected: &StageExpected<'_>) -> Result<StageSnapshot, &'static str> {
    stage_validate_domain(expected)?;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let retained_root = match Root::open(expected.host_stage) {
            Ok(r) => r,
            Err(_) => return Err(STAGE_FAILED),
        };

        if retained_root.verify_visible_root().is_err() {
            return Err(STAGE_FAILED);
        }

        let initial_meta = stage_fd_metadata(&retained_root.fd)?;

        if (initial_meta.mode & 0o7777) != 0o700 {
            return Err(STAGE_FAILED);
        }
        if initial_meta.uid != expected.host_uid || initial_meta.gid != expected.host_gid {
            return Err(STAGE_FAILED);
        }

        let check_retained = stage_fd_metadata(&retained_root.fd)?;
        if check_retained != initial_meta {
            return Err(STAGE_FAILED);
        }

        let reopened_root = match Root::open(expected.host_stage) {
            Ok(r) => r,
            Err(_) => return Err(STAGE_FAILED),
        };
        if reopened_root.verify_visible_root().is_err() {
            return Err(STAGE_FAILED);
        }
        let reopened_meta = stage_fd_metadata(&reopened_root.fd)?;
        if reopened_meta != initial_meta {
            return Err(STAGE_FAILED);
        }

        if retained_root.verify_visible_root().is_err() {
            return Err(STAGE_FAILED);
        }

        Ok(StageSnapshot {
            retained_root,
            pinned_meta: initial_meta,
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err(STAGE_FAILED)
    }
}

impl StageSnapshot {
    pub fn verify_current(&self) -> Result<(), &'static str> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            if self.retained_root.verify_visible_root().is_err() {
                return Err(STALE_STAGE);
            }

            let retained_meta = match stage_fd_metadata(&self.retained_root.fd) {
                Ok(m) => m,
                Err(_) => return Err(STALE_STAGE),
            };
            if retained_meta != self.pinned_meta {
                return Err(STALE_STAGE);
            }

            let reopened = match Root::open(&self.retained_root.path) {
                Ok(r) => r,
                Err(_) => return Err(STALE_STAGE),
            };
            if reopened.verify_visible_root().is_err() {
                return Err(STALE_STAGE);
            }
            let reopened_meta = match stage_fd_metadata(&reopened.fd) {
                Ok(m) => m,
                Err(_) => return Err(STALE_STAGE),
            };
            if reopened_meta != self.pinned_meta {
                return Err(STALE_STAGE);
            }

            if self.retained_root.verify_visible_root().is_err() {
                return Err(STALE_STAGE);
            }

            Ok(())
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(STALE_STAGE)
        }
    }

    pub fn execution_authority(&self) -> bool {
        false
    }
}

pub const IDENTITY_BOUNDS: &str = "IDENTITY_BOUNDS";
pub const INVALID_IDENTITY: &str = "INVALID_IDENTITY";
pub const IDENTITY_FAILED: &str = "IDENTITY_FAILED";
pub const STALE_IDENTITY: &str = "STALE_IDENTITY";

const IDENTITY_FIXED_SUFFIX: &str = ".local/share/containers/podman/machine/machine";

pub struct IdentityExpected<'a> {
    pub home: &'a std::path::Path,
    pub host_uid: u32,
    pub host_gid: u32,
}

#[derive(Copy, Clone, PartialEq, Eq)]
struct IdentityFilePin {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

// A home directory is shared with unrelated user activity. Its entry count,
// size and timestamps do not identify the Podman identity file. Continue to
// pin the directory object, ownership and permissions; pin the identity file
// itself with the full metadata check above.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Copy, Clone, PartialEq, Eq)]
struct IdentityHomePin {
    dev: u64,
    ino: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    #[cfg(not(feature = "study-identity-home-stability"))]
    directory_metadata: StageMetadataPin,
}

pub struct IdentitySnapshot {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    _home_root: Root,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    _file: std::fs::File,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    home_pin: IdentityHomePin,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    file_pin: IdentityFilePin,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    expected_uid: u32,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    expected_gid: u32,
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    _unused: (),
}

fn identity_validate_domain(expected: &IdentityExpected<'_>) -> Result<(), &'static str> {
    let enc = expected.home.as_os_str().as_encoded_bytes();
    let len = enc.len();
    if len == 0 || len > 4096 {
        return Err(IDENTITY_BOUNDS);
    }
    let combined = match len.checked_add(1 + IDENTITY_FIXED_SUFFIX.len()) {
        Some(c) => c,
        None => return Err(IDENTITY_BOUNDS),
    };
    if combined > 4096 {
        return Err(IDENTITY_BOUNDS);
    }

    if expected.host_uid < 1 || expected.host_uid > 2147483647 {
        return Err(INVALID_IDENTITY);
    }
    if expected.host_gid < 1 || expected.host_gid > 2147483647 {
        return Err(INVALID_IDENTITY);
    }

    let s = match std::str::from_utf8(enc) {
        Ok(v) => v,
        Err(_) => return Err(INVALID_IDENTITY),
    };

    if !s.starts_with('/') || s == "/" {
        return Err(INVALID_IDENTITY);
    }
    if s.ends_with('/') {
        return Err(INVALID_IDENTITY);
    }

    for c in s.chars() {
        if c == '\\' || c.is_control() {
            return Err(INVALID_IDENTITY);
        }
    }

    let rest = &s[1..];
    for part in rest.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(INVALID_IDENTITY);
        }
    }

    let stage_exp = StageExpected {
        host_stage: expected.home,
        host_uid: expected.host_uid,
        host_gid: expected.host_gid,
    };
    if stage_validate_domain(&stage_exp).is_err() {
        return Err(INVALID_IDENTITY);
    }

    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn identity_file_stat(
    file: &std::fs::File,
    expected_uid: u32,
    expected_gid: u32,
) -> Result<IdentityFilePin, ()> {
    use std::os::unix::fs::MetadataExt;
    let meta = match file.metadata() {
        Ok(m) => m,
        Err(_) => return Err(()),
    };

    if !meta.is_file() {
        return Err(());
    }

    let dev = meta.dev();
    let ino = meta.ino();
    let nlink = meta.nlink();
    let uid = meta.uid();
    let gid = meta.gid();
    let mode = meta.mode();
    let size = meta.len();

    if dev == 0 || ino == 0 || nlink != 1 {
        return Err(());
    }
    if uid != expected_uid || gid != expected_gid {
        return Err(());
    }
    if (mode & 0o7777) != 0o600 {
        return Err(());
    }
    if size == 0 || size > 16384 {
        return Err(());
    }

    Ok(IdentityFilePin {
        dev,
        ino,
        mode,
        uid,
        gid,
        nlink,
        size,
        mtime: meta.mtime(),
        mtime_nsec: meta.mtime_nsec(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
    })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn identity_open_file(path: &std::path::Path) -> Result<std::fs::File, ()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW_ANY | O_NONBLOCK | O_CLOEXEC)
            .open(path)
            .map_err(|_| ())
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_posix::open_nofollow(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC).map_err(|_| ())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn identity_check_home_pin(
    root: &Root,
    expected_uid: u32,
    expected_gid: u32,
    err_val: &'static str,
) -> Result<IdentityHomePin, &'static str> {
    let pin = stage_fd_metadata(&root.fd).map_err(|_| err_val)?;
    if (pin.mode & 0o170000) != 0o040000 {
        return Err(err_val);
    }
    if pin.uid != expected_uid || pin.gid != expected_gid {
        return Err(err_val);
    }
    let perm = pin.mode & 0o7777;
    if perm != 0o700 && perm != 0o750 {
        return Err(err_val);
    }
    if pin.dev == 0 || pin.ino == 0 || pin.nlink == 0 {
        return Err(err_val);
    }
    Ok(IdentityHomePin {
        dev: pin.dev,
        ino: pin.ino,
        mode: pin.mode,
        uid: pin.uid,
        gid: pin.gid,
        #[cfg(not(feature = "study-identity-home-stability"))]
        directory_metadata: pin,
    })
}

pub fn read_identity_constraints(
    expected: &IdentityExpected<'_>,
) -> Result<IdentitySnapshot, &'static str> {
    identity_validate_domain(expected)?;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let home_root = Root::open(expected.home).map_err(|_| IDENTITY_FAILED)?;
        home_root
            .verify_visible_root()
            .map_err(|_| IDENTITY_FAILED)?;

        let home_pin = identity_check_home_pin(
            &home_root,
            expected.host_uid,
            expected.host_gid,
            IDENTITY_FAILED,
        )?;

        let file_path = home_root.path.join(IDENTITY_FIXED_SUFFIX);
        let file = identity_open_file(&file_path).map_err(|_| IDENTITY_FAILED)?;
        let file_pin = identity_file_stat(&file, expected.host_uid, expected.host_gid)
            .map_err(|_| IDENTITY_FAILED)?;

        let recheck_home_pin = identity_check_home_pin(
            &home_root,
            expected.host_uid,
            expected.host_gid,
            IDENTITY_FAILED,
        )?;
        if recheck_home_pin != home_pin {
            return Err(IDENTITY_FAILED);
        }

        let fresh_home_root = Root::open(expected.home).map_err(|_| IDENTITY_FAILED)?;
        fresh_home_root
            .verify_visible_root()
            .map_err(|_| IDENTITY_FAILED)?;
        let fresh_home_pin = identity_check_home_pin(
            &fresh_home_root,
            expected.host_uid,
            expected.host_gid,
            IDENTITY_FAILED,
        )?;
        if fresh_home_pin != home_pin {
            return Err(IDENTITY_FAILED);
        }

        let held_file_pin = identity_file_stat(&file, expected.host_uid, expected.host_gid)
            .map_err(|_| IDENTITY_FAILED)?;
        if held_file_pin != file_pin {
            return Err(IDENTITY_FAILED);
        }

        let fresh_file = identity_open_file(&file_path).map_err(|_| IDENTITY_FAILED)?;
        let fresh_file_pin = identity_file_stat(&fresh_file, expected.host_uid, expected.host_gid)
            .map_err(|_| IDENTITY_FAILED)?;
        if fresh_file_pin != file_pin {
            return Err(IDENTITY_FAILED);
        }

        home_root
            .verify_visible_root()
            .map_err(|_| IDENTITY_FAILED)?;

        Ok(IdentitySnapshot {
            _home_root: home_root,
            _file: file,
            home_pin,
            file_pin,
            expected_uid: expected.host_uid,
            expected_gid: expected.host_gid,
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err(IDENTITY_FAILED)
    }
}

impl IdentitySnapshot {
    pub fn verify_current(&self) -> Result<(), &'static str> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            self._home_root
                .verify_visible_root()
                .map_err(|_| STALE_IDENTITY)?;

            let held_home_pin = identity_check_home_pin(
                &self._home_root,
                self.expected_uid,
                self.expected_gid,
                STALE_IDENTITY,
            )?;
            if held_home_pin != self.home_pin {
                return Err(STALE_IDENTITY);
            }

            let fresh_home_root = Root::open(&self._home_root.path).map_err(|_| STALE_IDENTITY)?;
            fresh_home_root
                .verify_visible_root()
                .map_err(|_| STALE_IDENTITY)?;
            let fresh_home_pin = identity_check_home_pin(
                &fresh_home_root,
                self.expected_uid,
                self.expected_gid,
                STALE_IDENTITY,
            )?;
            if fresh_home_pin != self.home_pin {
                return Err(STALE_IDENTITY);
            }

            let held_file_pin =
                identity_file_stat(&self._file, self.expected_uid, self.expected_gid)
                    .map_err(|_| STALE_IDENTITY)?;
            if held_file_pin != self.file_pin {
                return Err(STALE_IDENTITY);
            }

            let file_path = self._home_root.path.join(IDENTITY_FIXED_SUFFIX);
            let fresh_file = identity_open_file(&file_path).map_err(|_| STALE_IDENTITY)?;
            let fresh_file_pin =
                identity_file_stat(&fresh_file, self.expected_uid, self.expected_gid)
                    .map_err(|_| STALE_IDENTITY)?;
            if fresh_file_pin != self.file_pin {
                return Err(STALE_IDENTITY);
            }

            self._home_root
                .verify_visible_root()
                .map_err(|_| STALE_IDENTITY)?;
            Ok(())
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(STALE_IDENTITY)
        }
    }

    pub fn execution_authority(&self) -> bool {
        false
    }
}
