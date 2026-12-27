use crate::contract::{
    blake3_hex, is_create_allowed, is_read_allowed, is_write_allowed, sha256_hex, validate_rel_path,
};
use crate::types::{
    Contract, MAX_FILE_BYTES, MAX_RETURN_ARTIFACT_BYTES, MAX_TOTAL_SNAPSHOT_BYTES, SkyError,
    SkyResult, VerifiedArtifact,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
#[cfg(not(windows))]
use std::io::Read;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Workspace {
    pub project_dir: PathBuf,
    pub candidate_dir: PathBuf,
    pub contract: Contract,
    pub baseline: BTreeMap<String, Option<String>>,
}

fn map_io(op: &str, path: &Path, err: std::io::Error) -> SkyError {
    SkyError::Io(format!("{op} '{}': {err}", path.display()))
}

fn ensure_parent_dir(full_path: &Path) -> SkyResult<()> {
    if let Some(parent) = full_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| map_io("mkdir", parent, e))?;
    }
    Ok(())
}

fn conflict(rel: &str, reason: &str) -> SkyError {
    SkyError::ScopeViolation {
        path: rel.into(),
        message: reason.into(),
    }
}

pub fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        crate::windows::is_reparse(meta)
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

// Keep discovery, snapshots, tools, cache reads and apply on the same path
// policy. Missing suffixes are allowed for create-only paths.
fn checked_path(root: &Path, rel: &str, directory: bool) -> SkyResult<PathBuf> {
    validate_rel_path(rel)?;
    let mut full = root.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        full.push(part);
        let meta = match full.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(map_io("metadata", &full, e)),
        };
        if is_link(&meta) {
            return Err(conflict(rel, "links are not allowed"));
        }
        if parts.peek().is_some() || directory {
            if !meta.is_dir() {
                return Err(conflict(rel, "expected a directory"));
            }
        } else {
            if !meta.is_file() {
                return Err(conflict(rel, "expected a regular file"));
            }
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
                return Err(conflict(rel, "hard links are not allowed"));
            }
        }
    }
    Ok(full)
}

pub fn safe_file(root: &Path, rel: &str) -> SkyResult<PathBuf> {
    checked_path(root, rel, false)
}

pub fn scope_root(root: &Path, subdir: &str) -> SkyResult<PathBuf> {
    let path = if subdir == "." {
        root.to_path_buf()
    } else {
        checked_path(root, subdir, true)?
    };
    if !path.is_dir() {
        return Err(conflict(subdir, "missing scope directory"));
    }
    Ok(path)
}

#[cfg(windows)]
fn read_bytes(root: &Path, rel: &str) -> SkyResult<Vec<u8>> {
    validate_rel_path(rel)?;
    sky::native_fs::Root::open(root)
        .and_then(|dir| dir.read(rel, MAX_FILE_BYTES))
        .map_err(|e| conflict(rel, &e))?
        .map(|snapshot| snapshot.bytes)
        .ok_or_else(|| conflict(rel, "file not found"))
}

#[cfg(not(windows))]
fn read_bytes(root: &Path, rel: &str) -> SkyResult<Vec<u8>> {
    let path = safe_file(root, rel)?;
    let file = fs::File::open(&path).map_err(|e| map_io("open", &path, e))?;
    let mut data = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|e| map_io("read", &path, e))?;
    if data.len() > MAX_FILE_BYTES {
        return Err(SkyError::BudgetExceeded(format!("{rel} exceeds 4 MiB")));
    }
    Ok(data)
}

pub fn read_text(root: &Path, rel: &str) -> SkyResult<String> {
    String::from_utf8(read_bytes(root, rel)?).map_err(|_| conflict(rel, "expected UTF-8"))
}

pub(crate) fn new_file(path: &Path, bytes: &[u8]) -> SkyResult<()> {
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|e| map_io("create", path, e))?;
    file.write_all(bytes).map_err(|e| map_io("write", path, e))
}

pub fn prepare_workspace(contract: &Contract, runs_root: &Path) -> SkyResult<Workspace> {
    crate::contract::validate_contract(contract)?;
    let project_dir = PathBuf::from(&contract.project);
    #[cfg(windows)]
    let _project = sky::native_fs::Root::open(&project_dir).map_err(SkyError::InvalidContract)?;
    let mut inputs: BTreeSet<_> = contract
        .read_paths
        .iter()
        .chain(&contract.check_inputs)
        .chain(&contract.write_paths)
        .cloned()
        .collect();
    // Imports for discovered scopes use bounded, independent copies. Checks
    // never get symlinks into the origin. Only explicit grants reach tools.
    if contract.scope_dir.is_some() || contract.auto_checks {
        let scope = scope_root(&project_dir, contract.scope_dir.as_deref().unwrap_or("."))?;
        let mut siblings = Vec::new();
        crate::context::walk_project_files(&project_dir, &scope, &mut siblings, 4097);
        if siblings.len() > 4096 {
            return Err(SkyError::BudgetExceeded("scope exceeds 4096 files".into()));
        }
        inputs.extend(siblings);
        for manifest in [
            "Cargo.toml",
            "Cargo.lock",
            "go.mod",
            "go.sum",
            "package.json",
            "pyproject.toml",
            "pytest.ini",
        ] {
            if safe_file(&project_dir, manifest)?.is_file() {
                inputs.insert(manifest.into());
            }
        }
    }
    for rel in &contract.create_paths {
        if safe_file(&project_dir, rel)?.exists() {
            return Err(conflict(rel, "create target already exists"));
        }
    }
    fs::create_dir_all(runs_root).map_err(|e| map_io("mkdir", runs_root, e))?;
    #[cfg(windows)]
    let _runs = sky::native_fs::Root::open(runs_root).map_err(SkyError::Io)?;
    // Root::open already requires an absolute local non-reparse path. Keep the
    // drive-letter spelling for MCP clients that compare the receipt with --base.
    #[cfg(windows)]
    let root = runs_root;
    #[cfg(not(windows))]
    let root = runs_root
        .canonicalize()
        .map_err(|e| map_io("resolve", runs_root, e))?;
    let parent = root.join(blake3_hex(contract.project.as_bytes()));
    if parent.symlink_metadata().is_ok_and(|meta| is_link(&meta)) {
        return Err(conflict("runs", "unexpected link"));
    }
    fs::create_dir_all(&parent).map_err(|e| map_io("mkdir", &parent, e))?;
    #[cfg(windows)]
    let _parent = sky::native_fs::Root::open(&parent).map_err(SkyError::Io)?;
    let run = parent.join(&contract.request_id);
    // Reserve once. A concurrent or repeated request cannot destroy a prior candidate.
    fs::create_dir(&run).map_err(|e| map_io("reserve request", &run, e))?;
    let candidate_dir = run.join("candidate");
    fs::create_dir(&candidate_dir).map_err(|e| map_io("mkdir", &candidate_dir, e))?;
    let mut baseline = BTreeMap::new();
    let mut total_bytes = 0;
    for rel in inputs {
        let data = read_bytes(&project_dir, &rel)?;
        total_bytes += data.len();
        if total_bytes > MAX_TOTAL_SNAPSHOT_BYTES {
            return Err(SkyError::BudgetExceeded("snapshot exceeds 32 MiB".into()));
        }
        let dst = safe_file(&candidate_dir, &rel)?;
        ensure_parent_dir(&dst)?;
        new_file(&dst, &data)?;
        baseline.insert(rel, Some(blake3_hex(&data)));
    }
    for rel in &contract.create_paths {
        ensure_parent_dir(&safe_file(&candidate_dir, rel)?)?;
        baseline.insert(rel.clone(), None);
    }
    Ok(Workspace {
        project_dir,
        candidate_dir,
        contract: contract.clone(),
        baseline,
    })
}

/// A fresh working directory per computation. Only copy immutable Read grants,
/// never the candidate, check inputs, writable targets or discovered siblings.
pub struct ComputeInputs(PathBuf);

impl ComputeInputs {
    pub fn from_workspace(ws: &Workspace) -> SkyResult<Self> {
        let run = ws.candidate_dir.parent().ok_or_else(|| {
            SkyError::InvalidContract("candidate is missing its run directory".into())
        })?;
        let path = run.join("compute");
        #[cfg(windows)]
        let _run = sky::native_fs::Root::open(run).map_err(SkyError::Io)?;
        // Never open or remove an existing directory for a second invocation.
        #[cfg(unix)]
        let created = {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&path)
        };
        #[cfg(not(unix))]
        let created = fs::create_dir(&path);
        created.map_err(|e| map_io("mkdir", &path, e))?;
        let inputs = Self(path);
        for rel in &ws.contract.read_paths {
            let bytes = read_bytes(&ws.candidate_dir, rel)?;
            if ws.baseline.get(rel).and_then(Option::as_deref) != Some(blake3_hex(&bytes).as_str())
            {
                return Err(conflict(rel, "compute input changed since staging"));
            }
            let file = safe_file(&inputs.0, rel)?;
            ensure_parent_dir(&file)?;
            new_file(&file, &bytes)?;
        }
        Ok(inputs)
    }

    pub fn directory(&self) -> &Path {
        &self.0
    }
}

impl Drop for ComputeInputs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn format_binary_hex_page(data: &[u8], start_row: usize, end_row: usize) -> String {
    let total_rows = data.len().div_ceil(16);
    let first = start_row.saturating_sub(1);
    let last = if end_row == 0 || end_row > total_rows {
        total_rows
    } else {
        end_row
    };
    let mut out = format!(
        "[binary {} bytes, rows {}..{} of {}]\n",
        data.len(),
        if first < last { first + 1 } else { 0 },
        last,
        total_rows
    );
    for row in first..last {
        if out.len() >= 1024 {
            out.push_str(&format!("next={}\n", row + 1));
            break;
        }
        let off = row * 16;
        let row_end = (off + 16).min(data.len());
        out.push_str(&format!("{}: ", row + 1));
        for (idx, b) in data[off..row_end].iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            out.push_str(&format!("{b:02x}"));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
pub fn read_scoped(
    ws: &Workspace,
    rel: &str,
    start_line: usize,
    end_line: usize,
) -> SkyResult<String> {
    read_page(ws, rel, start_line, end_line, 0)
}

pub fn read_page(
    ws: &Workspace,
    rel: &str,
    start_line: usize,
    end_line: usize,
    byte_offset: usize,
) -> SkyResult<String> {
    validate_rel_path(rel)?;
    if !is_read_allowed(&ws.contract, rel) {
        return Err(SkyError::ScopeViolation {
            path: rel.into(),
            message: "path is outside read scope".into(),
        });
    }
    let raw = read_bytes(&ws.candidate_dir, rel)?;
    let Some(text) = std::str::from_utf8(&raw).ok().filter(|_| !raw.contains(&0)) else {
        if byte_offset != 0 {
            return Err(SkyError::InvalidContract(
                "binary reads use row numbers only".into(),
            ));
        }
        return Ok(format_binary_hex_page(&raw, start_line, end_line));
    };
    // Offset is a byte index on the first requested line, never a character
    // count. A continued read still goes through the normal path and scope checks.
    let first = start_line.max(1);
    let mut pending = byte_offset;
    let limit = (ws.contract.max_context_bytes / 3).clamp(128, 32768);
    let mut out = String::new();
    for (index, line) in text.lines().enumerate().skip(start_line.saturating_sub(1)) {
        let n = index + 1;
        if end_line != 0 && n > end_line {
            break;
        }
        let line = line.get(pending..).ok_or_else(|| {
            SkyError::InvalidContract(
                "offset must be a UTF-8 byte boundary on the starting line".into(),
            )
        })?;
        let prefix = format!("{n}| ");
        // Keep a fitting line intact. A trailing display newline alone
        // is not a reason to require another model turn.
        if out.len() + prefix.len() + line.len() > limit {
            if out.is_empty() {
                let cutoff = line.floor_char_boundary(limit - prefix.len());
                out.push_str(&prefix);
                out.push_str(&line[..cutoff]);
                out.push_str(&format!(
                    "\n[line truncated] start={n} offset={}\n",
                    pending + cutoff
                ));
                pending = 0;
            } else {
                out.push_str(&format!("next={n}\n"));
            }
            break;
        }
        out.push_str(&prefix);
        pending = 0;
        out.push_str(line);
        out.push('\n');
    }
    if pending != 0 {
        return Err(SkyError::InvalidContract(format!(
            "missing starting line {first}"
        )));
    }
    Ok(out)
}

pub fn write_scoped(ws: &Workspace, rel: &str, content: &str) -> SkyResult<usize> {
    validate_rel_path(rel)?;
    if !(is_write_allowed(&ws.contract, rel) || is_create_allowed(&ws.contract, rel)) {
        return Err(SkyError::ScopeViolation {
            path: rel.into(),
            message: "path is outside write/create scope".into(),
        });
    }
    let bytes = content.as_bytes();
    if bytes.len() > MAX_FILE_BYTES {
        return Err(SkyError::BudgetExceeded(format!(
            "write to '{rel}' exceeds 4 MiB file limit"
        )));
    }
    let full = safe_file(&ws.candidate_dir, rel)?;
    ensure_parent_dir(&full)?;
    fs::write(&full, bytes).map_err(|e| map_io("write", &full, e))?;
    Ok(bytes.len())
}

fn try_unique_trimmed_replace(existing: &str, target: &str, replacement: &str) -> Option<String> {
    let target_lines: Vec<&str> = target.lines().map(str::trim).collect();
    if target_lines.is_empty() {
        return None;
    }
    let orig_lines: Vec<&str> = existing.lines().collect();
    if target_lines.len() > orig_lines.len() {
        return None;
    }
    let mut match_pos: Option<usize> = None;
    for i in 0..=orig_lines.len() - target_lines.len() {
        let all_match = target_lines
            .iter()
            .enumerate()
            .all(|(k, tl)| orig_lines[i + k].trim() == *tl);
        if all_match {
            if match_pos.is_some() {
                return None; // Ambiguous (>=2 matches): fail closed
            }
            match_pos = Some(i);
        }
    }
    let pos = match_pos?;
    let mut out_lines: Vec<String> = Vec::with_capacity(orig_lines.len());
    for line in &orig_lines[..pos] {
        out_lines.push((*line).to_string());
    }
    for line in replacement.lines() {
        out_lines.push(line.to_string());
    }
    for line in &orig_lines[pos + target_lines.len()..] {
        out_lines.push((*line).to_string());
    }
    let eol = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut joined = out_lines.join(eol);
    if existing.ends_with('\n') {
        joined.push_str(eol);
    }
    Some(joined)
}

fn replace_target(rel: &str, existing: &str, target: &str, replacement: &str) -> SkyResult<String> {
    if target.is_empty() {
        return Err(SkyError::InvalidContract(
            "edit target cannot be empty".into(),
        ));
    }
    let updated = if existing.contains(target) {
        if existing.matches(target).count() != 1 {
            return Err(conflict(rel, "ambiguous edit target"));
        }
        existing.replacen(target, replacement, 1)
    } else if let Some(fuzzy) = try_unique_trimmed_replace(existing, target, replacement) {
        fuzzy
    } else {
        return Err(SkyError::NotFound(format!(
            "edit target not found in '{rel}'"
        )));
    };
    Ok(updated)
}

// A malformed edit must never turn into an implicit deletion or leave earlier
// edits in the candidate for a later turn to accidentally approve.
#[derive(serde::Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Edit {
    Write {
        path: String,
        content: String,
    },
    Target {
        path: String,
        target: String,
        replacement: String,
    },
    Symbol {
        path: String,
        symbol: String,
        replacement: String,
    },
    Lines {
        path: String,
        line_start: usize,
        line_end: usize,
        replacement: String,
    },
}

pub fn apply_edits(ws: &Workspace, values: &[serde_json::Value]) -> SkyResult<usize> {
    if values.is_empty() || values.len() > 256 {
        return Err(SkyError::InvalidContract("expected 1..=256 edits".into()));
    }
    let mut pending = BTreeMap::<String, String>::new();
    for raw in values {
        let edit: Edit = serde_json::from_value(raw.clone()).map_err(|_| {
            SkyError::InvalidContract(
                "supply a path and either content or one selector with replacement".into(),
            )
        })?;
        let rel = match &edit {
            Edit::Write { path, .. }
            | Edit::Target { path, .. }
            | Edit::Symbol { path, .. }
            | Edit::Lines { path, .. } => path,
        };
        if !(is_write_allowed(&ws.contract, rel) || is_create_allowed(&ws.contract, rel)) {
            return Err(conflict(rel, "outside write/create scope"));
        }
        safe_file(&ws.candidate_dir, rel)?;
        let previous = || match pending.get(rel) {
            Some(data) => Ok(data.clone()),
            None => read_text(&ws.candidate_dir, rel),
        };
        let updated = match &edit {
            Edit::Write { content, .. } => content.clone(),
            Edit::Target {
                target,
                replacement,
                ..
            } => replace_target(rel, &previous()?, target, replacement)?,
            Edit::Symbol {
                symbol,
                replacement,
                ..
            } => {
                if symbol.trim().is_empty() {
                    return Err(SkyError::InvalidContract("empty symbol".into()));
                }
                crate::ast_edit::replace_symbol_block(rel, &previous()?, symbol, replacement)?
            }
            Edit::Lines {
                line_start,
                line_end,
                replacement,
                ..
            } => crate::ast_edit::replace_line_range(
                &previous()?,
                *line_start,
                *line_end,
                replacement,
            )?,
        };
        if updated.len() > MAX_FILE_BYTES {
            return Err(SkyError::BudgetExceeded(format!("{rel} exceeds 4 MiB")));
        }
        pending.insert(rel.clone(), updated);
        if pending.values().map(String::len).sum::<usize>() > MAX_TOTAL_SNAPSHOT_BYTES {
            return Err(SkyError::BudgetExceeded("edits exceed 32 MiB".into()));
        }
    }
    for (path, content) in pending {
        write_scoped(ws, &path, &content)?;
    }
    Ok(values.len())
}

pub fn collect_changed_files(ws: &Workspace) -> SkyResult<Vec<String>> {
    let current = snapshot(&ws.candidate_dir, &ws.baseline)?;
    let mut changed = Vec::new();
    for (rel, hash) in current {
        if ws.baseline[&rel] != hash {
            if hash.is_none()
                || !(is_write_allowed(&ws.contract, &rel) || is_create_allowed(&ws.contract, &rel))
            {
                return Err(conflict(&rel, "check changed or removed a protected input"));
            }
            changed.push(rel);
        }
    }
    Ok(changed)
}

pub fn build_verified_artifact(ws: &Workspace) -> SkyResult<Option<VerifiedArtifact>> {
    let Some(rel) = &ws.contract.return_file else {
        return Ok(None);
    };
    let full = safe_file(&ws.candidate_dir, rel)?;
    if !full.exists() {
        return Ok(None);
    }
    let raw = read_bytes(&ws.candidate_dir, rel)?;
    if raw.len() > MAX_RETURN_ARTIFACT_BYTES || raw.contains(&0) {
        return Ok(None);
    }
    let Ok(content) = String::from_utf8(raw.clone()) else {
        return Ok(None);
    };
    Ok(Some(VerifiedArtifact {
        path: rel.clone(),
        bytes: raw.len(),
        sha256: sha256_hex(&raw),
        untrusted_content: content,
    }))
}

type Manifest = BTreeMap<String, Option<String>>;

fn snapshot(dir: &Path, baseline: &Manifest) -> SkyResult<Manifest> {
    let mut manifest = Manifest::new();
    let mut total = 0;
    for rel in baseline.keys() {
        let data = if safe_file(dir, rel)?
            .try_exists()
            .map_err(|e| map_io("stat", dir, e))?
        {
            let data = read_bytes(dir, rel)?;
            total += data.len();
            if total > MAX_TOTAL_SNAPSHOT_BYTES {
                return Err(SkyError::BudgetExceeded("snapshot exceeds 32 MiB".into()));
            }
            Some(blake3_hex(&data))
        } else {
            None
        };
        manifest.insert(rel.clone(), data);
    }
    Ok(manifest)
}

pub fn fingerprint_scope_files(ws: &Workspace) -> SkyResult<String> {
    let contents = snapshot(&ws.candidate_dir, &ws.baseline)?;
    // Check reuse is local to this request, including the verification mode.
    Ok(blake3_hex(
        &serde_json::to_vec(&(
            &ws.contract,
            &contents,
            #[cfg(windows)]
            crate::windows::image(),
        ))
        .map_err(|e| SkyError::Json(e.to_string()))?,
    ))
}

pub fn task_cache_key(
    ws: &Workspace,
    provider: &crate::types::ProviderConfig,
) -> SkyResult<String> {
    let mut contract = ws.contract.clone();
    contract.request_id.clear();
    contract.auto_apply = false;
    let key = (
        "sky-turbo-task-v5",
        #[cfg(windows)]
        crate::windows::image(),
        &contract,
        &ws.baseline,
        &provider.kind,
        &provider.base_url,
        &provider.model,
        &provider.reasoning_effort,
        provider.max_output_tokens,
    );
    Ok(blake3_hex(
        &serde_json::to_vec(&key).map_err(|e| SkyError::Json(e.to_string()))?,
    ))
}

pub fn check_cache_key(command: &str, workspace_fp: &str) -> String {
    blake3_hex(format!("{command}\nfp:{workspace_fp}").as_bytes())
}

fn token_for(
    project: &str,
    id: &str,
    baseline: &Manifest,
    files: &[(String, Vec<u8>)],
) -> SkyResult<String> {
    let digests: Vec<_> = files
        .iter()
        .map(|(path, data)| (path, blake3_hex(data)))
        .collect();
    let binding = ("sky-turbo-apply-v2", project, id, baseline, digests);
    Ok(blake3_hex(
        &serde_json::to_vec(&binding).map_err(|e| SkyError::Json(e.to_string()))?,
    ))
}

fn changed_bytes(
    candidate: &Path,
    changed: &[String],
    baseline: &Manifest,
) -> SkyResult<Vec<(String, Vec<u8>)>> {
    let mut files = Vec::new();
    let mut total = 0;
    for rel in changed {
        if !baseline.contains_key(rel) {
            return Err(conflict(rel, "path missing from snapshot"));
        }
        let bytes = read_bytes(candidate, rel)?;
        total += bytes.len();
        if total > MAX_TOTAL_SNAPSHOT_BYTES {
            return Err(SkyError::BudgetExceeded("candidate exceeds 32 MiB".into()));
        }
        files.push((rel.clone(), bytes));
    }
    Ok(files)
}

pub fn compute_apply_token(ws: &Workspace, changed: &[String]) -> SkyResult<String> {
    let files = changed_bytes(&ws.candidate_dir, changed, &ws.baseline)?;
    token_for(
        &ws.contract.project,
        &ws.contract.request_id,
        &ws.baseline,
        &files,
    )
}

// Return the very bytes we validated. Never re-open a candidate after verifying it.
fn verified_bytes(
    receipt: &crate::types::Receipt,
    expected: &str,
) -> SkyResult<Vec<(String, Vec<u8>)>> {
    if receipt.state != "SUCCEEDED"
        || !crate::checks::all_checks_passed(&receipt.checks)
        || !receipt.applied_files.is_empty()
        || receipt.apply_token.as_deref() != Some(expected)
    {
        return Err(SkyError::InvalidContract(
            "receipt is not eligible for apply".into(),
        ));
    }
    let dir = Path::new(&receipt.candidate_dir);
    let files = changed_bytes(dir, &receipt.changed_files, &receipt.baseline)?;
    if token_for(
        &receipt.project,
        &receipt.request_id,
        &receipt.baseline,
        &files,
    )? != expected
    {
        return Err(SkyError::InvalidContract(
            "candidate or snapshot changed after verification".into(),
        ));
    }
    Ok(files)
}

pub fn restore_cached(ws: &Workspace, receipt: &crate::types::Receipt) -> SkyResult<()> {
    if receipt.project != ws.contract.project
        || receipt.baseline != ws.baseline
        || receipt
            .changed_files
            .iter()
            .any(|r| !is_write_allowed(&ws.contract, r) && !is_create_allowed(&ws.contract, r))
    {
        return Err(SkyError::InvalidContract("cached scope differs".into()));
    }
    let files = verified_bytes(receipt, receipt.apply_token.as_deref().unwrap_or(""))?;
    for (rel, bytes) in files {
        let dst = safe_file(&ws.candidate_dir, &rel)?;
        fs::write(&dst, bytes).map_err(|e| map_io("restore", &dst, e))?;
    }
    Ok(())
}

/// Builds a compact unified diff across all changed/created files (capped to `max_bytes`)
/// so the parent agent can review changes inline with 0 extra read turns.
pub fn build_unified_diff(ws: &Workspace, changed_files: &[String], max_bytes: usize) -> String {
    let mut out = String::new();
    for rel in changed_files {
        let orig = read_text(&ws.project_dir, rel).unwrap_or_default();
        let cand = read_text(&ws.candidate_dir, rel).unwrap_or_default();
        let old_lines: Vec<&str> = orig.lines().collect();
        let new_lines: Vec<&str> = cand.lines().collect();

        let mut prefix = 0;
        while prefix < old_lines.len()
            && prefix < new_lines.len()
            && old_lines[prefix] == new_lines[prefix]
        {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix + prefix < old_lines.len()
            && suffix + prefix < new_lines.len()
            && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
        {
            suffix += 1;
        }

        let ctx_start = prefix.saturating_sub(2);
        let old_end = (old_lines.len() - suffix + 2).min(old_lines.len());
        let new_end = (new_lines.len() - suffix + 2).min(new_lines.len());

        let header = format!(
            "--- a/{rel}\n+++ b/{rel}\n@@ -{},{} +{},{} @@\n",
            ctx_start + 1,
            old_end.saturating_sub(ctx_start),
            ctx_start + 1,
            new_end.saturating_sub(ctx_start),
        );
        if out.len() + header.len() > max_bytes {
            out.push_str("...[diff truncated]\n");
            break;
        }
        out.push_str(&header);

        for line in &old_lines[ctx_start..prefix] {
            if out.len() + line.len() + 2 > max_bytes {
                out.push_str("...[diff truncated]\n");
                return out;
            }
            out.push(' ');
            out.push_str(line);
            out.push('\n');
        }
        for line in &old_lines[prefix..old_lines.len() - suffix] {
            if out.len() + line.len() + 2 > max_bytes {
                out.push_str("...[diff truncated]\n");
                return out;
            }
            out.push('-');
            out.push_str(line);
            out.push('\n');
        }
        for line in &new_lines[prefix..new_lines.len() - suffix] {
            if out.len() + line.len() + 2 > max_bytes {
                out.push_str("...[diff truncated]\n");
                return out;
            }
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        let tail_start = new_lines.len() - suffix;
        for line in &new_lines[tail_start..new_end] {
            if out.len() + line.len() + 2 > max_bytes {
                out.push_str("...[diff truncated]\n");
                return out;
            }
            out.push(' ');
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Check the full original snapshot before touching the first file. Stage
/// replacements next to their destination to avoid partial file contents.
pub fn apply_verified_receipt(
    receipt: &crate::types::Receipt,
    expected_token: &str,
) -> SkyResult<Vec<String>> {
    let files = verified_bytes(receipt, expected_token)?;
    let project = Path::new(&receipt.project);
    if snapshot(project, &receipt.baseline)? != receipt.baseline {
        return Err(SkyError::InvalidContract(
            "project changed since snapshot; delegate again".into(),
        ));
    }
    let mut applied = Vec::new();
    for (rel, bytes) in files {
        let dst = safe_file(project, &rel)?;
        ensure_parent_dir(&dst)?;
        #[cfg(windows)]
        let _parent = sky::native_fs::Root::open(
            dst.parent()
                .ok_or_else(|| conflict(&rel, "missing parent"))?,
        )
        .map_err(SkyError::Io)?;
        let tmp = dst.with_file_name(format!(
            ".sky-turbo-{}-{}",
            std::process::id(),
            crate::worker::now_ns()
        ));
        new_file(&tmp, &bytes)?;
        let result = (|| {
            if let Some(hash) = &receipt.baseline[&rel] {
                if blake3_hex(&read_bytes(project, &rel)?) != *hash {
                    return Err(conflict(&rel, "original changed during apply"));
                }
                let perms = fs::metadata(&dst)
                    .map_err(|e| map_io("stat", &dst, e))?
                    .permissions();
                #[cfg(windows)]
                if perms.readonly() {
                    return Err(conflict(&rel, "read-only destination"));
                }
                fs::set_permissions(&tmp, perms).map_err(|e| map_io("set permissions", &tmp, e))?;
                fs::rename(&tmp, &dst).map_err(|e| map_io("replace", &dst, e))?;
            } else {
                // Link creation is exclusive even if a new file appeared after preflight.
                fs::hard_link(&tmp, &dst).map_err(|e| map_io("create", &dst, e))?;
                fs::remove_file(&tmp).map_err(|e| map_io("remove staging file", &tmp, e))?;
            }
            Ok(())
        })();
        if let Err(err) = result {
            let _ = fs::remove_file(&tmp);
            return Err(SkyError::Io(format!(
                "apply failed after {applied:?}: {err}"
            )));
        }
        applied.push(rel);
    }
    Ok(applied)
}
