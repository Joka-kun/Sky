// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::collections::{BTreeMap, HashSet};
use std::fs;
#[cfg(unix)]
use std::fs::File;
#[cfg(target_os = "macos")]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::Read;
use std::path::Path;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::collections::HashMap;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::sync::{Mutex, OnceLock};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::SystemTime;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::os::unix::fs::MetadataExt;
#[cfg(target_os = "macos")]
use std::os::unix::fs::OpenOptionsExt;

use crate::contract::security_name_fold;
use crate::sealed::{Draft, validate_draft_filesystem};

/// Complete the core projection for the full-casefold sigma/compatibility
/// class while contract.rs remains owned by another change. This helper never
/// rewrites paths; it is used only for collision comparison.
fn revision_security_name_fold(name: &str) -> String {
    security_name_fold(name)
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
use crate::sha256;

pub const MAX_SNAPSHOT_FILE_BYTES: u64 = 4_194_304; // 4 MiB
pub const MAX_SNAPSHOT_TOTAL_BYTES: u64 = 33_554_432; // 32 MiB
pub const MAX_RULE_FILE_BYTES: u64 = 22_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRule {
    pub source: String,
    pub sha256: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub baseline: BTreeMap<String, Option<String>>,
    pub project_rules: Vec<ProjectRule>,
}

#[derive(Debug)]
struct SecureRootDescriptor {
    #[cfg(target_os = "windows")]
    root: crate::native_fs::Root,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    _file: File,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    dev: u64,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    ino: u64,
}

impl SecureRootDescriptor {
    fn open(project: &Path) -> Result<Self, String> {
        #[cfg(target_os = "windows")]
        {
            return Ok(Self {
                root: crate::native_fs::Root::open(project)?,
            });
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            const O_DIRECTORY: i32 = if cfg!(target_os = "linux") {
                0o200000
            } else {
                0x0010_0000
            };
            const O_NONBLOCK: i32 = if cfg!(target_os = "linux") { 0o4000 } else { 4 };

            let file = secure_open(project, O_DIRECTORY | O_NONBLOCK).map_err(|e| {
                format!(
                    "cannot securely open project root directory '{}': {e}",
                    project.display()
                )
            })?;

            let meta = file.metadata().map_err(|e| {
                format!(
                    "cannot access project root directory metadata '{}': {e}",
                    project.display()
                )
            })?;

            if !meta.file_type().is_dir() {
                return Err(format!(
                    "project root '{}' is not a directory",
                    project.display()
                ));
            }

            let path_meta = fs::symlink_metadata(project).map_err(|e| {
                format!(
                    "cannot verify project root path identity '{}': {e}",
                    project.display()
                )
            })?;

            if !path_meta.file_type().is_dir() || path_meta.file_type().is_symlink() {
                return Err(format!(
                    "project root '{}' is a symlink or not a directory",
                    project.display()
                ));
            }

            if meta.dev() != path_meta.dev() || meta.ino() != path_meta.ino() {
                return Err(format!(
                    "project root '{}' descriptor and path identity mismatch",
                    project.display()
                ));
            }

            Ok(SecureRootDescriptor {
                _file: file,
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = project;
            Err("secure snapshot is only supported on macOS".to_string())
        }
    }

    fn verify_current(&self, project: &Path) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            self.root.verify_visible_root()?;
            let current = crate::native_fs::Root::open(project)?;
            if current.dev != self.root.dev || current.inode != self.root.inode {
                return Err("snapshot root drift".into());
            }
            return Ok(());
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let current = SecureRootDescriptor::open(project)?;
            if current.dev != self.dev || current.ino != self.ino {
                return Err(format!(
                    "project root '{}' identity changed during snapshot",
                    project.display()
                ));
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = project;
            Err("secure snapshot is only supported on macOS".to_string())
        }
    }
}

#[derive(Debug, Clone)]
struct FileMetaInfo {
    dev: u64,
    ino: u64,
    #[cfg(unix)]
    size: u64,
    #[cfg(unix)]
    mtime_sec: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime_sec: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl FileMetaInfo {
    /// Capture identity and change-detection metadata. The caller guarantees the
    /// metadata comes from fstat on the open descriptor (or an equivalent
    /// same-inode source), so the captured tuple always describes the exact file
    /// the scanner holds open rather than a re-stat of a racing path.
    fn from_metadata(meta: &fs::Metadata) -> Self {
        FileMetaInfo {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_sec: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }

    /// Full identity-and-state equality. If every field matches, the inode is the
    /// same object and no modification event can have happened in between: any
    /// write, truncate, chmod, chown, link or utimensat updates ctime, and ctime
    /// cannot be set backwards by userland.
    fn same_file_state(&self, other: &FileMetaInfo) -> bool {
        self.dev == other.dev
            && self.ino == other.ino
            && self.size == other.size
            && self.mtime_sec == other.mtime_sec
            && self.mtime_nsec == other.mtime_nsec
            && self.ctime_sec == other.ctime_sec
            && self.ctime_nsec == other.ctime_nsec
    }

    fn hash_cache_key(&self) -> HashCacheKey {
        (
            self.dev,
            self.ino,
            self.size,
            self.mtime_sec,
            self.mtime_nsec,
            self.ctime_sec,
            self.ctime_nsec,
        )
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
type VerifiedSnapshot = (
    BTreeMap<String, Option<String>>,
    Vec<ProjectRule>,
    Vec<(String, Vec<u8>)>,
);

/// Process-global content-hash cache key: (dev, ino, size, mtime sec+nsec,
/// ctime sec+nsec). The ctime nanoseconds are a mandatory part of the key:
/// mtime can be forged backwards by userland through utimensat, but ctime
/// cannot — every modification event sets ctime to the current time and no
/// userland API moves it backwards. A full key match therefore implies the
/// inode is the same object whose content is byte-identical to the cached read
/// (an attacker restoring identical content is harmless: same content hashes
/// the same).
///
/// ctime equality alone is NOT sufficient: modern kernels (multigrain
/// timestamps, Linux >= 6.6) stamp ctime with jiffies-granular coarse time —
/// measured ~4ms per step on Linux 6.12 tmpfs — so a modification plus an
/// mtime forgery executed inside one timer tick leaves (size, mtime, ctime)
/// numerically identical. The fast path is therefore sound only for ctimes
/// proven older than any possible tick overlap with the scan; see
/// ctime_settled(). Entries are only inserted into this cache when the proof
/// was settled at creation time, which makes every cached key permanently
/// collision-free against later userland modification.
#[cfg(any(target_os = "macos", target_os = "linux"))]
type HashCacheKey = (u64, u64, u64, i64, i64, i64, i64);

#[cfg(any(target_os = "macos", target_os = "linux"))]
static CONTENT_HASH_CACHE: OnceLock<Mutex<HashMap<HashCacheKey, (String, u64)>>> = OnceLock::new();

/// Hard bound on cache entries; simple clear-on-overflow keeps memory bounded
/// without eviction-order complexity. 65536 entries is far beyond any single
/// revision working set.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const CONTENT_HASH_CACHE_MAX_ENTRIES: usize = 65_536;

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn hash_cache_lookup(key: &HashCacheKey) -> Option<(String, u64)> {
    let cache = CONTENT_HASH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.get(key).cloned()
}

/// Borrowed equality probe for verifier callers that only check a cached
/// digest against an expected value: no String clone on hits.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn hash_cache_probe(key: HashCacheKey, expected_hash: &str) -> bool {
    let cache = CONTENT_HASH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .get(&key)
        .is_some_and(|(hash, len)| hash == expected_hash && *len == key.2)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn hash_cache_insert(key: &HashCacheKey, hash_hex: String, len: u64) {
    let cache = CONTENT_HASH_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.len() >= CONTENT_HASH_CACHE_MAX_ENTRIES && !guard.contains_key(key) {
        guard.clear();
    }
    guard.insert(*key, (hash_hex, len));
}

/// Conservative upper bound on one kernel timer tick for ctime granularity
/// purposes. Multigrain-timestamp kernels stamp ctime with jiffies-coarse time;
/// HZ ranges from 1000 (1ms) down to 100 (10ms) on essentially all real
/// systems. 50ms covers even pathological configurations with margin.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const CTIME_FASTPATH_MIN_AGE_NANOS: u128 = 50_000_000;

/// Decide whether a file's ctime is old enough, relative to a reference time
/// captured no later than the scan of the file, that no modification after the
/// scan can reproduce the same ctime value. Reasoning: any modification at or
/// after the reference time is stamped with at least the coarse floor of that
/// time; if ctime is strictly older than reference-minus-worst-tick, then it is
/// strictly older than the coarse floor of the reference time, so every later
/// modification produces a strictly greater ctime and the full metadata key can
/// never collide. Without this property a rewrite plus mtime forgery inside
/// one kernel timer tick is invisible to metadata comparison (measured on
/// Linux 6.12 tmpfs). Files failing the gate are simply read in full — correct
/// and cheap, since in real scans almost all files are far older than 50ms.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn ctime_settled(info: &FileMetaInfo, reference: SystemTime) -> bool {
    let now_nanos = match reference.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos(),
        Err(_) => return false,
    };
    if info.ctime_sec < 0 || info.ctime_nsec < 0 {
        return false;
    }
    let ctime_nanos = (info.ctime_sec as u128) * 1_000_000_000 + info.ctime_nsec as u128;
    ctime_nanos + CTIME_FASTPATH_MIN_AGE_NANOS < now_nanos
}

/// Test-only monotonic per-path counter of full content reads. Deltas — never
/// absolute values — are the measurement, so parallel tests sharing this
/// process cannot interfere: each test counts only paths inside its own tree
/// and nothing ever resets the counters.
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
static CONTENT_READ_COUNTS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
fn log_content_read(path: &Path) {
    let counts = CONTENT_READ_COUNTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = counts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard.entry(path.to_string_lossy().to_string()).or_insert(0) += 1;
}

fn open_and_read_regular_file(
    _root: &SecureRootDescriptor,
    path: &Path,
    path_display: &str,
    max_bytes: u64,
) -> Result<(Vec<u8>, FileMetaInfo), String> {
    #[cfg(target_os = "windows")]
    {
        let _ = path;
        let value = _root
            .root
            .read(path_display, max_bytes as usize)?
            .ok_or("snapshot leaf absent")?;
        return Ok((
            value.bytes,
            FileMetaInfo {
                dev: value.dev,
                ino: value.inode,
            },
        ));
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let (file, info) = secure_open_stat_regular_file(path, path_display, max_bytes)?;
        finish_verified_read(file, info, path, path_display, max_bytes)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (path, path_display, max_bytes);
        Err("secure file read is only supported on macOS".to_string())
    }
}

/// Open a regular file through the no-symlink secure open path and capture full
/// identity metadata from fstat on that same open descriptor. Enforces the
/// regular-file, single-link and per-file size invariants before the caller
/// decides whether content needs to be read at all, so the byte cap applies
/// even when a cache hit lets the scanner skip reading entirely.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn secure_open_stat_regular_file(
    path: &Path,
    path_display: &str,
    max_bytes: u64,
) -> Result<(File, FileMetaInfo), String> {
    const O_NONBLOCK: i32 = if cfg!(target_os = "linux") { 0o4000 } else { 4 };

    let file = secure_open(path, O_NONBLOCK)
        .map_err(|e| format!("cannot open file '{}': {e}", path_display))?;

    // std File::metadata() is fstat on the open descriptor on Unix: the captured
    // metadata describes the exact file the scanner holds open, never a re-stat
    // of a possibly swapped path.
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot access metadata for '{}': {e}", path_display))?;

    if !meta.file_type().is_file() {
        return Err(format!(
            "file '{}' is not a regular file (symlinks, directories and devices are denied)",
            path_display
        ));
    }

    if meta.nlink() != 1 {
        return Err(format!(
            "file '{}' has link count {} (hard links denied)",
            path_display,
            meta.nlink()
        ));
    }

    if meta.len() > max_bytes {
        return Err(format!(
            "file '{}' exceeds maximum allowed size of {} bytes",
            path_display, max_bytes
        ));
    }

    Ok((file, FileMetaInfo::from_metadata(&meta)))
}

/// Pin the open-descriptor metadata against the visible path identity. The
/// no-follow secure open already guarantees the descriptor was reached without
/// symlink traversal; this comparison additionally detects the path having been
/// swapped to a different inode around the open.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn verify_path_identity(
    info: &FileMetaInfo,
    path: &Path,
    path_display: &str,
) -> Result<(), String> {
    let path_meta = fs::symlink_metadata(path)
        .map_err(|e| format!("cannot verify file path '{}': {e}", path_display))?;

    if !path_meta.file_type().is_file()
        || path_meta.nlink() != 1
        || path_meta.dev() != info.dev
        || path_meta.ino() != info.ino
        || path_meta.len() != info.size
        || path_meta.mtime() != info.mtime_sec
        || path_meta.mtime_nsec() != info.mtime_nsec
        || path_meta.ctime() != info.ctime_sec
        || path_meta.ctime_nsec() != info.ctime_nsec
    {
        return Err(format!("file '{}' path identity changed", path_display));
    }
    Ok(())
}

/// Read file content from an already open, already fstat-validated descriptor
/// and prove the file did not change during the read: metadata before and after
/// the read must be identical, the link count must stay 1, the byte count must
/// match the size, and the visible path identity must match the descriptor.
/// The returned FileMetaInfo is therefore a proven-stable description of the
/// exact bytes returned alongside it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn finish_verified_read(
    mut file: File,
    info: FileMetaInfo,
    path: &Path,
    path_display: &str,
    max_bytes: u64,
) -> Result<(Vec<u8>, FileMetaInfo), String> {
    #[cfg(test)]
    log_content_read(path);

    let mut buf = Vec::new();
    file.by_ref()
        .take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("cannot read file '{}': {e}", path_display))?;

    if buf.len() > max_bytes as usize {
        return Err(format!(
            "file '{}' exceeds maximum allowed size of {} bytes",
            path_display, max_bytes
        ));
    }

    let meta_after = file.metadata().map_err(|e| {
        format!(
            "cannot access metadata after read for '{}': {e}",
            path_display
        )
    })?;

    let after = FileMetaInfo::from_metadata(&meta_after);

    if !info.same_file_state(&after)
        || meta_after.nlink() != 1
        || buf.len() as u64 != meta_after.len()
    {
        return Err(format!(
            "file '{}' metadata changed during read",
            path_display
        ));
    }

    verify_path_identity(&info, path, path_display)?;

    const O_NONBLOCK: i32 = if cfg!(target_os = "linux") { 0o4000 } else { 4 };
    let _ = secure_open(path, O_NONBLOCK)
        .map_err(|e| format!("cannot re-verify file path '{}': {e}", path_display))?;

    Ok((buf, info))
}

/// Baseline-file content read with the process-global hash cache. The size cap,
/// regular-file and link-count invariants are enforced from the open-descriptor
/// fstat before any cache decision, so oversized files error even on a hit.
/// On a hit the cached hash is provably the hash of the current content (see
/// HashCacheKey), and the fd-to-path identity is still pinned; on a miss the
/// read verification path is identical to the uncached secure read.
/// The returned bool reports whether the captured metadata proof is settled
/// enough for metadata-only verification (see ctime_settled); a cache hit is
/// always settled because insertion was gated on the same property.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_baseline_file_content(
    _root: &SecureRootDescriptor,
    full_path: &Path,
    path_str: &str,
) -> Result<(String, u64, FileMetaInfo, bool), String> {
    // Reference time for the ctime settlement gate: captured before the scan of
    // this file begins, which is conservatively earlier than the read itself.
    let reference = SystemTime::now();
    let (file, info) = secure_open_stat_regular_file(full_path, path_str, MAX_SNAPSHOT_FILE_BYTES)?;

    let key = info.hash_cache_key();
    if let Some((hash_hex, len)) = hash_cache_lookup(&key) {
        verify_path_identity(&info, full_path, path_str)?;
        return Ok((hash_hex, len, info, true));
    }

    let (bytes, info) =
        finish_verified_read(file, info, full_path, path_str, MAX_SNAPSHOT_FILE_BYTES)?;
    let len = bytes.len() as u64;
    let hash_hex = sha256::hex(&bytes);
    let settled = ctime_settled(&info, reference);
    if settled {
        hash_cache_insert(&key, hash_hex.clone(), len);
    }
    Ok((hash_hex, len, info, settled))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn read_baseline_file_content(
    root: &SecureRootDescriptor,
    full_path: &Path,
    path_str: &str,
) -> Result<(String, u64, FileMetaInfo, bool), String> {
    let (bytes, info) =
        open_and_read_regular_file(root, full_path, path_str, MAX_SNAPSHOT_FILE_BYTES)?;
    let len = bytes.len() as u64;
    let hash_hex = sha256::hex(&bytes);
    Ok((hash_hex, len, info, false))
}

/// Scan result for one selected path: path, and for present files the tuple
/// (hash, len, metadata, metadata-fastpath-eligible). The flag is only
/// meaningful on Unix; other platforms always report false.
type ScanEntry = (String, Option<(String, u64, FileMetaInfo, bool)>);

/// Per-file proof captured in the content-reading pass: the hash and length of
/// the verified content together with the proven-stable metadata of the exact
/// inode the bytes were read from, and whether that metadata is settled enough
/// to prove content identity without re-reading (see ctime_settled).
#[cfg(unix)]
struct PassFileProof {
    hash_hex: String,
    len: u64,
    info: FileMetaInfo,
    fastpath_ok: bool,
}

/// Result of one full content-reading snapshot pass, retaining the per-file
/// proofs a later metadata-only verification pass compares against.
struct SnapshotPass {
    baseline: BTreeMap<String, Option<String>>,
    project_rules: Vec<ProjectRule>,
    rule_bytes: Vec<(String, Vec<u8>)>,
    #[cfg(unix)]
    file_proofs: BTreeMap<String, PassFileProof>,
    #[cfg(unix)]
    rule_proofs: BTreeMap<String, (FileMetaInfo, bool)>,
}

/// Check case aliases among all selected paths (union of inputs and
/// write_scope) and return the sorted union together with the input set.
/// Pure function of the draft: both snapshot passes must select identically.
fn select_union_paths(draft: &Draft) -> Result<(Vec<String>, HashSet<&str>), String> {
    let mut selected_paths = HashSet::new();
    let mut case_check = HashSet::new();
    let mut inputs_set = HashSet::with_capacity(draft.inputs.len());
    for inp in &draft.inputs {
        let lower = revision_security_name_fold(inp);
        if !case_check.insert(lower) {
            return Err(format!(
                "case alias conflict detected for selected path '{}'",
                inp
            ));
        }
        inputs_set.insert(inp.as_str());
        selected_paths.insert(inp.clone());
    }
    for wr in &draft.write_scope {
        let lower = revision_security_name_fold(wr);
        if !selected_paths.contains(wr) {
            if !case_check.insert(lower) {
                return Err(format!(
                    "case alias conflict detected for selected write path '{}'",
                    wr
                ));
            }
            selected_paths.insert(wr.clone());
        }
    }

    let mut union_paths: Vec<String> = selected_paths.into_iter().collect();
    union_paths.sort();
    Ok((union_paths, inputs_set))
}

/// Apply a per-path scan operation over the union paths, parallelized on Unix
/// for large repositories. Result ordering is deterministic (union-path order)
/// regardless of worker completion order.
fn scan_selected_paths<F>(union_paths: &[String], scan_one: F) -> Result<Vec<ScanEntry>, String>
where
    F: Fn(&String) -> Result<ScanEntry, String> + Sync,
{
    let mut scanned: Vec<ScanEntry> = Vec::with_capacity(union_paths.len());

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let use_parallel = union_paths.len() >= 16;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let use_parallel = false;

    if use_parallel {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let chunk_size = union_paths.len().div_ceil(workers);
        let chunk_results: Result<Vec<Vec<ScanEntry>>, String> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in union_paths.chunks(chunk_size) {
                let scan_one = &scan_one;
                handles.push(scope.spawn(move || {
                    let mut out = Vec::with_capacity(chunk.len());
                    for path_str in chunk {
                        out.push(scan_one(path_str)?);
                    }
                    Ok::<_, String>(out)
                }));
            }
            let mut all = Vec::with_capacity(handles.len());
            let mut first_err: Option<String> = None;
            for handle in handles {
                match handle.join() {
                    Ok(Ok(part)) => all.push(part),
                    Ok(Err(e)) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                    Err(_) => {
                        if first_err.is_none() {
                            first_err = Some("snapshot worker panicked".to_string());
                        }
                    }
                }
            }
            if let Some(e) = first_err {
                Err(e)
            } else {
                Ok(all)
            }
        });
        for part in chunk_results? {
            scanned.extend(part);
        }
    } else {
        for path_str in union_paths {
            scanned.push(scan_one(path_str)?);
        }
    }
    Ok(scanned)
}

struct Baseline {
    files: BTreeMap<String, Option<String>>,
    seen_inodes: BTreeMap<(u64, u64), String>,
}

/// Both passes enforce inode uniqueness and the aggregate size limit.
/// Only the first Unix pass needs to retain metadata for later comparison.
fn assemble_baseline(
    scanned: Vec<ScanEntry>,
    #[cfg(unix)] mut proofs: Option<&mut BTreeMap<String, PassFileProof>>,
) -> Result<Baseline, String> {
    let mut baseline = BTreeMap::new();
    let mut seen_inodes: BTreeMap<(u64, u64), String> = BTreeMap::new();
    let mut total_selected_bytes: u64 = 0;

    for (path_str, entry) in scanned {
        match entry {
            Some((hash_hex, len, meta_info, fastpath_ok)) => {
                if let Some(other_path) = seen_inodes.get(&(meta_info.dev, meta_info.ino)) {
                    if other_path != &path_str {
                        return Err(format!(
                            "duplicate inode detected between '{}' and '{}' (hardlinks denied)",
                            other_path, path_str
                        ));
                    }
                } else {
                    seen_inodes.insert((meta_info.dev, meta_info.ino), path_str.clone());
                }

                total_selected_bytes = total_selected_bytes
                    .checked_add(len)
                    .ok_or_else(|| "total selected bytes overflow".to_string())?;
                if total_selected_bytes > MAX_SNAPSHOT_TOTAL_BYTES {
                    return Err(format!(
                        "total selected bytes {} exceeds maximum allowed {}",
                        total_selected_bytes, MAX_SNAPSHOT_TOTAL_BYTES
                    ));
                }

                #[cfg(not(unix))]
                let _ = fastpath_ok;
                #[cfg(unix)]
                if let Some(proofs) = &mut proofs {
                    proofs.insert(
                        path_str.clone(),
                        PassFileProof {
                            hash_hex: hash_hex.clone(),
                            len,
                            info: meta_info,
                            fastpath_ok,
                        },
                    );
                }
                baseline.insert(path_str, Some(hash_hex));
            }
            None => {
                baseline.insert(path_str, None);
            }
        }
    }
    Ok(Baseline {
        files: baseline,
        seen_inodes,
    })
}

/// Discover applicable rule files.
/// Rule ordering: exact root AGENTS.md first, then lexical nested ancestor AGENTS.md.
fn discover_rule_sources(project: &Path, union_paths: &[String]) -> Result<Vec<String>, String> {
    let mut applicable_rule_sources = Vec::new();
    let root_rule_rel = "AGENTS.md";
    let root_rule_path = project.join(root_rule_rel);
    match fs::symlink_metadata(&root_rule_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err("root AGENTS.md is a symlink".to_string());
            }
            if !meta.file_type().is_file() {
                return Err("root AGENTS.md is not a regular file".to_string());
            }
            applicable_rule_sources.push(root_rule_rel.to_string());
        }
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("cannot access root AGENTS.md: {e}"));
            }
        }
    }

    let mut nested_sources = BTreeMap::new();
    for path_str in union_paths {
        let segments: Vec<&str> = path_str.split('/').collect();
        if segments.len() > 1 {
            let mut prefix = String::new();
            for seg in &segments[..segments.len() - 1] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(seg);
                let rule_rel = format!("{}/AGENTS.md", prefix);
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    nested_sources.entry(rule_rel)
                {
                    let rule_rel = entry.key();
                    let full_rule_path = project.join(rule_rel);
                    match fs::symlink_metadata(&full_rule_path) {
                        Ok(meta) => {
                            if meta.file_type().is_symlink() {
                                return Err(format!("rule file '{}' is a symlink", rule_rel));
                            }
                            if !meta.file_type().is_file() {
                                return Err(format!(
                                    "rule file '{}' is not a regular file",
                                    rule_rel
                                ));
                            }
                            entry.insert(true);
                        }
                        Err(e) => {
                            if e.kind() != std::io::ErrorKind::NotFound {
                                return Err(format!("cannot access rule file '{}': {e}", rule_rel));
                            }
                        }
                    }
                }
            }
        }
    }

    let mut nested_keys: Vec<String> = nested_sources.into_keys().collect();
    nested_keys.sort();
    for k in nested_keys {
        applicable_rule_sources.push(k);
    }
    Ok(applicable_rule_sources)
}

fn collect_snapshot_once(
    project: &Path,
    draft: &Draft,
    root: &SecureRootDescriptor,
) -> Result<SnapshotPass, String> {
    // 1. Check case aliases and select the union of inputs and write_scope
    let (union_paths, inputs_set) = select_union_paths(draft)?;

    // 2. Read baseline files (parallelized on Unix for large repositories)
    let read_one = |path_str: &String| -> Result<ScanEntry, String> {
        let full_path = project.join(path_str);
        match fs::symlink_metadata(&full_path) {
            Ok(sym_meta) => {
                if sym_meta.file_type().is_symlink() {
                    return Err(format!("selected path '{}' is a symlink", path_str));
                }
                if !sym_meta.file_type().is_file() {
                    return Err(format!(
                        "selected path '{}' is not a regular file",
                        path_str
                    ));
                }

                let (hash_hex, len, meta_info, fastpath_ok) =
                    read_baseline_file_content(root, &full_path, path_str)?;
                Ok((
                    path_str.clone(),
                    Some((hash_hex, len, meta_info, fastpath_ok)),
                ))
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    if inputs_set.contains(path_str.as_str()) {
                        return Err(format!(
                            "input file '{}' is absent (inputs cannot be null)",
                            path_str
                        ));
                    }
                    Ok((path_str.clone(), None))
                } else {
                    Err(format!("error checking selected path '{}': {e}", path_str))
                }
            }
        }
    };

    let scanned = scan_selected_paths(&union_paths, read_one)?;
    #[cfg(unix)]
    let mut file_proofs = BTreeMap::new();
    let Baseline {
        files: baseline,
        mut seen_inodes,
    } = assemble_baseline(
        scanned,
        #[cfg(unix)]
        Some(&mut file_proofs),
    )?;

    // 3. Collect applicable rules
    let applicable_rule_sources = discover_rule_sources(project, &union_paths)?;

    // Read and parse each rule file
    let mut project_rules = Vec::new();
    let mut rule_raw_bytes = Vec::new();
    #[cfg(unix)]
    let mut rule_proofs = BTreeMap::new();

    for rule_rel in &applicable_rule_sources {
        let full_rule_path = project.join(rule_rel);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let reference = SystemTime::now();
        let (bytes, meta_info) =
            open_and_read_regular_file(root, &full_rule_path, rule_rel, MAX_RULE_FILE_BYTES)?;

        if let Some(other_path) = seen_inodes.get(&(meta_info.dev, meta_info.ino)) {
            if other_path != rule_rel {
                return Err(format!(
                    "duplicate inode detected between rule '{}' and baseline path '{}' (hardlinks denied)",
                    rule_rel, other_path
                ));
            }
        } else {
            seen_inodes.insert((meta_info.dev, meta_info.ino), rule_rel.clone());
        }

        let text = String::from_utf8(bytes.clone())
            .map_err(|e| format!("rule file '{}' is not valid strict UTF-8: {e}", rule_rel))?;
        let hash_hex = sha256::hex(&bytes);

        // Rule content is needed as bytes here, so it is always read; still
        // record the verified hash so future baseline scans of the same inode
        // can skip re-reading entirely. Insertion is gated on ctime settlement
        // so no cached key can ever collide with a later same-tick forgery.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let fastpath_ok = ctime_settled(&meta_info, reference);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if fastpath_ok {
            hash_cache_insert(
                &meta_info.hash_cache_key(),
                hash_hex.clone(),
                bytes.len() as u64,
            );
        }
        project_rules.push(ProjectRule {
            source: rule_rel.clone(),
            sha256: hash_hex,
            text,
        });
        rule_raw_bytes.push((rule_rel.clone(), bytes));
        #[cfg(unix)]
        rule_proofs.insert(rule_rel.clone(), (meta_info, fastpath_ok));
    }

    Ok(SnapshotPass {
        baseline,
        project_rules,
        rule_bytes: rule_raw_bytes,
        #[cfg(unix)]
        file_proofs,
        #[cfg(unix)]
        rule_proofs,
    })
}

/// Metadata-only scan-window verification pass (Unix fast path). For every
/// selected path and rule file, re-open through the same no-symlink secure open
/// and compare full fstat identity metadata against the pass-1 proofs. A full
/// metadata match against a proof whose ctime is settled (see ctime_settled)
/// proves the content is byte-identical to what pass 1 hashed: any modification
/// after the proof was created would have been stamped in a strictly later
/// timer tick, and ctime cannot be forged backwards, so equality can only mean
/// untouched content. The pass-1 hash is then reused without re-reading. Any
/// metadata mismatch, any unsettled proof and any file that had no pass-1
/// proof falls back to a full verified content re-read whose fresh hash is
/// then compared by the caller exactly as in the double-read design
/// (fail-safe, never fail-open). Open or verification failures propagate as
/// errors, failing closed. Case-alias selection, duplicate-inode denial and
/// byte caps are re-enforced identically to pass 1.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn verify_snapshot_meta(
    project: &Path,
    draft: &Draft,
    pass1: &SnapshotPass,
) -> Result<VerifiedSnapshot, String> {
    let (union_paths, inputs_set) = select_union_paths(draft)?;

    let verify_one = |path_str: &String| -> Result<ScanEntry, String> {
        let full_path = project.join(path_str);
        match fs::symlink_metadata(&full_path) {
            Ok(sym_meta) => {
                if sym_meta.file_type().is_symlink() {
                    return Err(format!("selected path '{}' is a symlink", path_str));
                }
                if !sym_meta.file_type().is_file() {
                    return Err(format!(
                        "selected path '{}' is not a regular file",
                        path_str
                    ));
                }

                let (file, info) =
                    secure_open_stat_regular_file(&full_path, path_str, MAX_SNAPSHOT_FILE_BYTES)?;

                match pass1.file_proofs.get(path_str) {
                    Some(proof) if proof.fastpath_ok && proof.info.same_file_state(&info) => {
                        verify_path_identity(&info, &full_path, path_str)?;
                        Ok((
                            path_str.clone(),
                            Some((proof.hash_hex.clone(), proof.len, info, true)),
                        ))
                    }
                    _ => {
                        // Fail-safe: any metadata mismatch, a missing or
                        // unsettled pass-1 proof falls back to a full verified
                        // content re-read whose hash is compared by the caller
                        // exactly as in the double-read design.
                        let reference = SystemTime::now();
                        let key = info.hash_cache_key();
                        let (bytes, info) = finish_verified_read(
                            file,
                            info,
                            &full_path,
                            path_str,
                            MAX_SNAPSHOT_FILE_BYTES,
                        )?;
                        let len = bytes.len() as u64;
                        let hash_hex = sha256::hex(&bytes);
                        if ctime_settled(&info, reference) {
                            hash_cache_insert(&key, hash_hex.clone(), len);
                        }
                        Ok((path_str.clone(), Some((hash_hex, len, info, false))))
                    }
                }
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    if inputs_set.contains(path_str.as_str()) {
                        return Err(format!(
                            "input file '{}' is absent (inputs cannot be null)",
                            path_str
                        ));
                    }
                    Ok((path_str.clone(), None))
                } else {
                    Err(format!("error checking selected path '{}': {e}", path_str))
                }
            }
        }
    };

    let scanned = scan_selected_paths(&union_paths, verify_one)?;
    let Baseline {
        files: baseline2,
        mut seen_inodes,
    } = assemble_baseline(scanned, None)?;

    let applicable_rule_sources = discover_rule_sources(project, &union_paths)?;

    let mut pass1_rule_lookup: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, rule) in pass1.project_rules.iter().enumerate() {
        pass1_rule_lookup.insert(rule.source.as_str(), idx);
    }

    let mut rules2 = Vec::new();
    let mut rule_bytes2 = Vec::new();

    for rule_rel in &applicable_rule_sources {
        let full_rule_path = project.join(rule_rel);
        let (file, info) =
            secure_open_stat_regular_file(&full_rule_path, rule_rel, MAX_RULE_FILE_BYTES)?;

        let reused_idx = match pass1.rule_proofs.get(rule_rel) {
            Some((prev_info, fastpath_ok)) if *fastpath_ok && prev_info.same_file_state(&info) => {
                verify_path_identity(&info, &full_rule_path, rule_rel)?;
                pass1_rule_lookup.get(rule_rel.as_str()).copied()
            }
            _ => None,
        };

        let (hash_hex, text, bytes) = match reused_idx {
            Some(idx) => {
                let rule = &pass1.project_rules[idx];
                (
                    rule.sha256.clone(),
                    rule.text.clone(),
                    pass1.rule_bytes[idx].1.clone(),
                )
            }
            None => {
                let reference = SystemTime::now();
                let key = info.hash_cache_key();
                let (bytes, read_info) = finish_verified_read(
                    file,
                    info.clone(),
                    &full_rule_path,
                    rule_rel,
                    MAX_RULE_FILE_BYTES,
                )?;
                let text = String::from_utf8(bytes.clone()).map_err(|e| {
                    format!("rule file '{}' is not valid strict UTF-8: {e}", rule_rel)
                })?;
                let hash_hex = sha256::hex(&bytes);
                if ctime_settled(&read_info, reference) {
                    hash_cache_insert(&key, hash_hex.clone(), bytes.len() as u64);
                }
                (hash_hex, text, bytes)
            }
        };

        if let Some(other_path) = seen_inodes.get(&(info.dev, info.ino)) {
            if other_path != rule_rel {
                return Err(format!(
                    "duplicate inode detected between rule '{}' and baseline path '{}' (hardlinks denied)",
                    rule_rel, other_path
                ));
            }
        } else {
            seen_inodes.insert((info.dev, info.ino), rule_rel.clone());
        }

        rules2.push(ProjectRule {
            source: rule_rel.clone(),
            sha256: hash_hex,
            text,
        });
        rule_bytes2.push((rule_rel.clone(), bytes));
    }

    Ok((baseline2, rules2, rule_bytes2))
}

pub fn snapshot(project: &Path, draft: &Draft) -> Result<Snapshot, String> {
    // 1. Initial secure root identity check
    let root_desc = SecureRootDescriptor::open(project)?;

    // 2. First pass read (validates case aliases, file existence, sizes, caps, inodes, rules)
    let pass1 = collect_snapshot_once(project, draft, &root_desc)?;

    // 3. Validate draft filesystem via accepted helper
    validate_draft_filesystem(project, draft)?;

    // Verify root descriptor identity after pass 1
    root_desc.verify_current(project)?;

    // 4. Second scan-window pass to prevent concurrent modification.
    // On Unix this is a metadata-only verification for files whose ctime is
    // provably settled (see ctime_settled): a full dev/ino/size/mtime/ctime
    // match against a settled pass-1 proof cannot collide with any userland
    // modification, because ctime cannot be set backwards and no later write
    // can land in the already-closed timer tick of a settled ctime. Files that
    // are too fresh, mismatched or unproven are re-read in full exactly as
    // before. Non-Unix platforms keep the full content re-read fallback.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let (baseline2, rules2, rule_bytes2) = verify_snapshot_meta(project, draft, &pass1)?;
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let (baseline2, rules2, rule_bytes2) = {
        let pass2 = collect_snapshot_once(project, draft, &root_desc)?;
        (pass2.baseline, pass2.project_rules, pass2.rule_bytes)
    };

    // Verify root descriptor identity after pass 2
    root_desc.verify_current(project)?;

    // 5. Compare baseline and rules
    if pass1.baseline != baseline2 {
        return Err("baseline content changed during snapshot collection".to_string());
    }

    if pass1.project_rules != rules2 || pass1.rule_bytes != rule_bytes2 {
        return Err("project rules content changed during snapshot collection".to_string());
    }

    Ok(Snapshot {
        baseline: pass1.baseline,
        project_rules: pass1.project_rules,
    })
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn secure_open(path: &Path, flags: i32) -> std::io::Result<std::fs::File> {
    #[cfg(target_os = "linux")]
    {
        crate::linux_posix::open_nofollow(path, flags)
    }
    #[cfg(target_os = "macos")]
    {
        OpenOptions::new()
            .read(true)
            .custom_flags(0x2000_0000 | flags)
            .open(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sealed::{Draft, parse_draft};
    use std::fs;

    fn test_temp_dir() -> std::path::PathBuf {
        let path = std::env::temp_dir();
        #[cfg(windows)]
        return path;
        #[cfg(not(windows))]
        return path.canonicalize().unwrap();
    }

    fn create_test_draft(inputs: Vec<&str>, write: Vec<&str>) -> Draft {
        let draft_json = format!(
            r#"{{
                "schema_version": 2,
                "task_id": "test-task",
                "goal": "Test snapshot",
                "inputs": {:?},
                "scope": {{
                    "write": {:?}
                }},
                "checks": ["unit-test"],
                "commands": [],
                "context": {{
                    "summary": "Test summary"
                }},
                "requirements": [
                    {{
                        "text": "Must test snapshot",
                        "source": "user",
                        "checks": ["unit-test"]
                    }}
                ],
                "budgets": {{
                    "model_calls": 10,
                    "tool_calls": 20,
                    "seconds": 300,
                    "context_chars": 8000
                }}
            }}"#,
            inputs, write
        );
        parse_draft(&draft_json).expect("valid draft JSON")
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn rooted_snapshot_comparison_reuses_only_settled_matching_content() {
        use std::borrow::Cow;
        use std::os::unix::fs::PermissionsExt;

        let id = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let project = test_temp_dir().join(format!(
            "sky_snapshot_comparison_{}_{id}",
            std::process::id()
        ));
        fs::create_dir(&project).unwrap();
        let path = project.join("file.txt");
        fs::write(&path, b"before").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let root = crate::native_fs::Root::open(&project).unwrap();
        let expected = root.read("file.txt", 6).unwrap().unwrap();
        let read = || {
            root.read_with_expected("file.txt", 6, Some(&expected))
                .unwrap()
                .unwrap()
        };
        assert!(matches!(read(), Cow::Owned(snapshot) if snapshot == expected));

        std::thread::sleep(std::time::Duration::from_millis(75));
        snapshot(
            &project,
            &create_test_draft(vec!["file.txt"], vec!["file.txt"]),
        )
        .unwrap();
        assert!(matches!(read(), Cow::Borrowed(snapshot) if std::ptr::eq(snapshot, &expected)));
        assert!(
            root.read_with_expected("file.txt", 5, Some(&expected))
                .is_err()
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(read(), Cow::Owned(snapshot) if snapshot.mode == 0o644));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&path, b"edited").unwrap();
        assert!(matches!(read(), Cow::Owned(snapshot) if snapshot.bytes == b"edited"));

        fs::rename(&path, project.join("old.txt")).unwrap();
        fs::write(&path, b"before").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(read(), Cow::Owned(snapshot) if snapshot.inode != expected.inode));
        fs::remove_dir_all(&project).unwrap();
    }

    #[test]
    fn test_snapshot_rule_ordering_and_readonly_agents() {
        let project = test_temp_dir().join(format!("sky_test_snap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(project.join("b_sub")).unwrap();
        fs::create_dir_all(project.join("a_sub")).unwrap();

        fs::write(project.join("AGENTS.md"), b"root rule text").unwrap();
        fs::write(project.join("b_sub/AGENTS.md"), b"b rule text").unwrap();
        fs::write(project.join("a_sub/AGENTS.md"), b"a rule text").unwrap();
        fs::write(project.join("b_sub/file.txt"), b"b content").unwrap();
        fs::write(project.join("a_sub/file.txt"), b"a content").unwrap();

        let draft = create_test_draft(
            vec!["AGENTS.md", "b_sub/file.txt", "a_sub/file.txt"],
            vec!["b_sub/file.txt", "a_sub/file.txt", "absent_out.txt"],
        );

        let snap = snapshot(&project, &draft).expect("snapshot should succeed");

        assert!(snap.baseline.contains_key("AGENTS.md"));
        assert!(snap.baseline.contains_key("b_sub/file.txt"));
        assert!(snap.baseline.contains_key("a_sub/file.txt"));
        assert_eq!(snap.baseline.get("absent_out.txt"), Some(&None));

        assert_eq!(snap.project_rules.len(), 3);
        assert_eq!(snap.project_rules[0].source, "AGENTS.md");
        assert_eq!(snap.project_rules[0].text, "root rule text");
        assert_eq!(snap.project_rules[1].source, "a_sub/AGENTS.md");
        assert_eq!(snap.project_rules[1].text, "a rule text");
        assert_eq!(snap.project_rules[2].source, "b_sub/AGENTS.md");
        assert_eq!(snap.project_rules[2].text, "b rule text");

        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn test_snapshot_case_alias_rejected() {
        let project = test_temp_dir().join(format!("sky_test_snap_case_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(&project).unwrap();

        fs::write(project.join("file.txt"), b"content").unwrap();

        let draft = create_test_draft(vec!["file.txt"], vec!["FILE.TXT"]);

        let res = snapshot(&project, &draft);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("case alias conflict detected"));

        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn test_snapshot_unicode_security_name_fold_collision_and_allowed_unicode() {
        let project = test_temp_dir().join(format!("sky_test_snap_uni_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(&project).unwrap();

        fs::write(project.join("test_ſile.txt"), b"test").unwrap();
        // Collision between test_ſile.txt and test_sile.txt in selected paths
        let draft_collision = create_test_draft(vec!["test_ſile.txt"], vec!["test_sile.txt"]);
        let res_collision = snapshot(&project, &draft_collision);
        assert!(res_collision.is_err());
        assert!(
            res_collision
                .unwrap_err()
                .contains("case alias conflict detected")
        );

        // Generic Unicode non-conflicting path succeeds
        fs::write(project.join("документ.txt"), b"doc").unwrap();
        let draft_valid =
            create_test_draft(vec!["test_ſile.txt", "документ.txt"], vec!["test_ſile.txt"]);
        let res_valid = snapshot(&project, &draft_valid);
        assert!(res_valid.is_ok());

        let _ = fs::remove_dir_all(&project);
    }

    /// Total logged full content reads under the given project directory.
    /// Monotonic per-path counters make deltas exact even while other tests
    /// run in parallel in this process; never subtract across unrelated trees.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn read_count_for(project: &Path) -> u64 {
        let prefix = project.to_string_lossy().to_string();
        let counts = CONTENT_READ_COUNTS.get_or_init(|| Mutex::new(HashMap::new()));
        let guard = counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .iter()
            .filter(|(path, _)| path.starts_with(&prefix))
            .map(|(_, count)| *count)
            .sum()
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn test_snapshot_cache_avoids_content_reread() {
        let project = test_temp_dir().join(format!("sky_test_cache_reread_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(&project).unwrap();

        // Twenty files: enough to exercise the parallel scan path (>= 16).
        let names: Vec<String> = (0..20).map(|i| format!("f{i:02}.txt")).collect();
        for (i, name) in names.iter().enumerate() {
            fs::write(project.join(name), format!("content-{i}")).unwrap();
        }
        // Let the files' ctimes settle beyond the fast-path safety margin so
        // the cache engages, mirroring real scans of stable trees.
        std::thread::sleep(std::time::Duration::from_millis(75));
        let name_refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let draft = create_test_draft(name_refs.clone(), name_refs);

        // First snapshot on a cold cache: pass 1 reads each file exactly once,
        // the metadata verification pass reads nothing. Before the fast path
        // every file was read twice per snapshot.
        let before = read_count_for(&project);
        let snap1 = snapshot(&project, &draft).expect("first snapshot should succeed");
        let reads_first = read_count_for(&project) - before;
        assert_eq!(
            reads_first,
            names.len() as u64,
            "first snapshot must content-read each present file exactly once (pass 1 only)"
        );

        // Second snapshot of the unchanged tree: cache hits in pass 1 and the
        // metadata-only pass 2 mean zero content reads at all.
        let before = read_count_for(&project);
        let snap2 = snapshot(&project, &draft).expect("second snapshot should succeed");
        let reads_second = read_count_for(&project) - before;
        assert_eq!(
            reads_second, 0,
            "unchanged second snapshot must perform zero content reads"
        );
        assert_eq!(snap1.baseline, snap2.baseline);

        // The cache-served hashes must be the true content hashes, not merely
        // self-consistent values.
        for (i, name) in names.iter().enumerate() {
            let expected = sha256::hex(format!("content-{i}").as_bytes());
            assert_eq!(
                snap2.baseline.get(name.as_str()).and_then(|v| v.clone()),
                Some(expected),
                "cache-served hash for {name} must match real content"
            );
        }

        let _ = fs::remove_dir_all(&project);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn test_snapshot_detects_same_size_modification_with_mtime_reset() {
        let project = test_temp_dir().join(format!("sky_test_mtime_forge_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(&project).unwrap();

        let file_path = project.join("file.txt");
        fs::write(&file_path, b"aaaa").unwrap();
        // Settle the ctime beyond the fast-path safety margin so the first
        // snapshot populates the hash cache; the test then proves the ctime
        // key — not the freshness fallback — rejects the forgery.
        std::thread::sleep(std::time::Duration::from_millis(75));
        let draft = create_test_draft(vec!["file.txt"], vec!["file.txt"]);

        let snap1 = snapshot(&project, &draft).expect("first snapshot should succeed");
        let hash1 = snap1
            .baseline
            .get("file.txt")
            .and_then(|v| v.clone())
            .expect("file.txt present in baseline");
        assert_eq!(hash1, sha256::hex(b"aaaa"));

        let orig_mtime = fs::metadata(&file_path).unwrap().modified().unwrap();

        // Same-length rewrite, then mtime forged backwards to the original
        // value. utimensat cannot touch ctime, so the cache key must miss and
        // the scanner must re-read rather than serve the stale hash.
        fs::write(&file_path, b"bbbb").unwrap();
        let reopened = std::fs::OpenOptions::new()
            .write(true)
            .open(&file_path)
            .unwrap();
        reopened
            .set_times(std::fs::FileTimes::new().set_modified(orig_mtime))
            .unwrap();
        drop(reopened);
        assert_eq!(
            fs::metadata(&file_path).unwrap().modified().unwrap(),
            orig_mtime,
            "test setup requires exact mtime round-trip on this filesystem"
        );

        let snap2 = snapshot(&project, &draft).expect("second snapshot should succeed");
        let hash2 = snap2
            .baseline
            .get("file.txt")
            .and_then(|v| v.clone())
            .expect("file.txt present in baseline");
        assert_ne!(
            hash1, hash2,
            "mtime forgery must not resurrect the stale cached hash"
        );
        assert_eq!(hash2, sha256::hex(b"bbbb"));

        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn test_snapshot_hardlink_denied() {
        let project = test_temp_dir().join(format!("sky_test_hardlink_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(&project).unwrap();

        fs::write(project.join("orig.txt"), b"shared content").unwrap();
        fs::hard_link(project.join("orig.txt"), project.join("linked.txt")).unwrap();

        let draft = create_test_draft(vec!["orig.txt", "linked.txt"], vec!["orig.txt"]);
        let res = snapshot(&project, &draft);
        assert!(res.is_err());
        let err = res.unwrap_err();
        assert!(
            err.contains("link count")
                || err.contains("hardlink")
                || err.contains("hard link")
                || err.contains("multi-link file rejected"),
            "expected hardlink denial, got: {err}"
        );

        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn test_snapshot_file_size_cap_enforced() {
        let project = test_temp_dir().join(format!("sky_test_filecap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(&project).unwrap();

        // Sparse file one byte over the per-file cap.
        let big_path = project.join("big.bin");
        let big = fs::File::create(&big_path).unwrap();
        big.set_len(MAX_SNAPSHOT_FILE_BYTES + 1).unwrap();
        drop(big);

        let draft = create_test_draft(vec!["big.bin"], vec!["big.bin"]);
        let res = snapshot(&project, &draft);
        let err = res.unwrap_err();
        assert!(
            err.contains("exceeds maximum allowed size")
                || err.contains("read byte limit exceeded"),
            "expected per-file size cap error, got: {err}"
        );

        // Exactly at the cap is accepted.
        let ok_path = project.join("ok.bin");
        fs::remove_file(&big_path).unwrap();
        let ok = fs::File::create(&ok_path).unwrap();
        ok.set_len(MAX_SNAPSHOT_FILE_BYTES).unwrap();
        drop(ok);
        let draft_ok = create_test_draft(vec!["ok.bin"], vec!["ok.bin"]);
        assert!(snapshot(&project, &draft_ok).is_ok());

        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn test_snapshot_total_bytes_cap_enforced() {
        let project = test_temp_dir().join(format!("sky_test_totalcap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(&project).unwrap();

        // 9 sparse files of exactly the per-file cap: individually valid,
        // together 36 MiB > 32 MiB total cap.
        let mut names = Vec::new();
        for i in 0..9 {
            let name = format!("part{i}.bin");
            let f = fs::File::create(project.join(&name)).unwrap();
            f.set_len(MAX_SNAPSHOT_FILE_BYTES).unwrap();
            drop(f);
            names.push(name);
        }
        let name_refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let draft = create_test_draft(name_refs.clone(), vec![name_refs[0]]);
        let res = snapshot(&project, &draft);
        assert!(res.is_err());
        assert!(
            res.unwrap_err().contains("total selected bytes"),
            "expected total bytes cap error"
        );

        let _ = fs::remove_dir_all(&project);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn test_verify_pass_metadata_only_and_fallback_reread() {
        let project = test_temp_dir().join(format!("sky_test_verifypass_{}", std::process::id()));
        let _ = fs::remove_dir_all(&project);
        fs::create_dir_all(&project).unwrap();

        fs::write(project.join("AGENTS.md"), b"rule text").unwrap();
        fs::write(project.join("a.txt"), b"alpha").unwrap();
        fs::write(project.join("b.txt"), b"beta").unwrap();
        // Settle ctimes beyond the fast-path safety margin so the verification
        // pass exercises the metadata path rather than the freshness fallback.
        std::thread::sleep(std::time::Duration::from_millis(75));
        let draft = create_test_draft(vec!["AGENTS.md", "a.txt", "b.txt"], vec!["a.txt"]);

        let root = SecureRootDescriptor::open(&project).expect("root descriptor");
        let pass1 = collect_snapshot_once(&project, &draft, &root).expect("pass 1");

        // Unchanged tree: the verification pass must be metadata-only —
        // zero content reads for baseline files and rule files alike — while
        // reproducing baseline and rules exactly.
        let before = read_count_for(&project);
        let (b2, r2, rb2) = verify_snapshot_meta(&project, &draft, &pass1).expect("verify pass");
        assert_eq!(
            read_count_for(&project) - before,
            0,
            "unchanged verification pass must not re-read any content"
        );
        assert_eq!(b2, pass1.baseline);
        assert_eq!(r2, pass1.project_rules);
        assert_eq!(rb2, pass1.rule_bytes);

        // Modify one file between passes: verification must fall back to a
        // full re-read of exactly that file and surface the new hash, while
        // the untouched file and the rule file stay metadata-verified.
        fs::write(project.join("a.txt"), b"alpha-changed").unwrap();
        let before = read_count_for(&project);
        let (b3, r3, _) = verify_snapshot_meta(&project, &draft, &pass1).expect("verify pass");
        assert_eq!(
            read_count_for(&project) - before,
            1,
            "only the modified file may be re-read"
        );
        assert_ne!(b3, pass1.baseline);
        assert_eq!(
            b3.get("a.txt").and_then(|v| v.clone()),
            Some(sha256::hex(b"alpha-changed"))
        );
        assert_eq!(
            b3.get("b.txt").and_then(|v| v.clone()),
            pass1.baseline.get("b.txt").and_then(|v| v.clone()),
            "unchanged file hash must carry over"
        );
        assert_eq!(r3, pass1.project_rules, "untouched rules must verify equal");

        // Modify the rule file between passes: rules must reflect the change.
        fs::write(project.join("AGENTS.md"), b"rule text changed").unwrap();
        let (_, r4, _) = verify_snapshot_meta(&project, &draft, &pass1).expect("verify pass");
        assert_ne!(r4, pass1.project_rules);
        assert_eq!(r4[0].text, "rule text changed");

        let _ = fs::remove_dir_all(&project);
    }
}
