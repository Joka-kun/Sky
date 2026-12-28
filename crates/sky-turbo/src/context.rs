use std::collections::HashSet;
use std::fs;
use std::path::Path;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
    ".blood",
    ".sky-turbo",
    "dist",
    "build",
];

const CODE_EXTS: &[&str] = &[
    "py", "rs", "ts", "tsx", "js", "mjs", "go", "c", "h", "cc", "cpp", "hpp", "sh", "sql",
];

fn is_code_file(rel: &str) -> bool {
    Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| CODE_EXTS.contains(&ext))
}

fn is_test_file(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let name = Path::new(&lower)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    name.starts_with("test_")
        || name.ends_with("_test.py")
        || name.ends_with("_tests.rs")
        || name.ends_with("_test.go")
        || name.ends_with(".test.ts")
        || name.ends_with(".test.js")
        || name.ends_with(".spec.ts")
        || lower.starts_with("tests/")
        || lower.contains("/tests/")
}

pub(crate) fn walk_project_files(
    project_dir: &Path,
    sub_dir: &Path,
    out: &mut Vec<String>,
    cap: usize,
) {
    if out.len() >= cap {
        return;
    }
    let Ok(entries) = fs::read_dir(sub_dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if out.len() >= cap {
            break;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let Ok(meta) = p.symlink_metadata() else {
            continue;
        };
        if crate::workspace::is_link(&meta) || name.starts_with('.') {
            continue;
        }
        if meta.is_dir() {
            if SKIP_DIRS.contains(&name)
                || p.components().count() > project_dir.components().count() + 32
            {
                continue;
            }
            walk_project_files(project_dir, &p, out, cap);
        } else if meta.is_file()
            && meta.len() <= crate::types::MAX_FILE_BYTES as u64
            && let Ok(rel) = p.strip_prefix(project_dir)
        {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            if is_code_file(&rel_s) && crate::contract::validate_rel_path(&rel_s).is_ok() {
                out.push(rel_s);
            }
        }
    }
}

fn extract_keywords(query: Option<&str>, task: &str) -> Vec<String> {
    let mut kws = Vec::new();
    if let Some(q) = query {
        for tok in q.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if tok.len() >= 3 {
                kws.push(tok.to_ascii_lowercase());
            }
        }
    }
    for tok in task.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '.') {
        let lower = tok.to_ascii_lowercase();
        if lower.len() >= 4
            && !matches!(
                lower.as_str(),
                "that"
                    | "this"
                    | "with"
                    | "from"
                    | "when"
                    | "should"
                    | "return"
                    | "make"
                    | "pass"
                    | "into"
                    | "only"
                    | "file"
                    | "code"
                    | "test"
                    | "tests"
                    | "function"
            )
        {
            kws.push(lower);
        }
    }
    kws.sort();
    kws.dedup();
    kws
}

fn has_symbol_definition(lower_text: &str, sym: &str) -> bool {
    let patterns = [
        format!("def {sym}("),
        format!("def {sym} "),
        format!("class {sym}("),
        format!("class {sym}:"),
        format!("class {sym} "),
        format!("fn {sym}("),
        format!("fn {sym}<"),
        format!("func {sym}("),
        format!("function {sym}("),
        format!("struct {sym} "),
        format!("struct {sym}{{"),
        format!("trait {sym} "),
        format!("enum {sym} "),
    ];
    patterns.iter().any(|p| lower_text.contains(p))
}

/// Zero-search local scope resolution: given `scope_dir` + optional `query`/symptom,
/// ranks local project files in < 5ms (0 LLM tokens) and returns `(write_paths, read_paths, check_inputs)`.
pub fn resolve_zero_search_scope(
    project_dir: &Path,
    scope_dir: &str,
    query: Option<&str>,
    task: &str,
    max_writes: usize,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let start_dir = if scope_dir.is_empty() || scope_dir == "." {
        project_dir.to_path_buf()
    } else {
        project_dir.join(scope_dir.trim_matches('/'))
    };
    let mut all_files = Vec::new();
    walk_project_files(project_dir, &start_dir, &mut all_files, 4096);

    let kws = extract_keywords(query, task);
    let mut scored_src: Vec<(usize, String)> = Vec::new();
    let mut check_inputs: Vec<String> = Vec::new();

    for rel in &all_files {
        let Ok(text) = crate::workspace::read_text(project_dir, rel) else {
            continue;
        };
        let lower_rel = rel.to_ascii_lowercase();
        let lower_text = text.to_ascii_lowercase();
        let mut score = 0usize;
        if let Some(q) = query
            && !q.is_empty()
        {
            let ql = q.to_ascii_lowercase();
            if has_symbol_definition(&lower_text, &ql) {
                score += 150;
            }
            if lower_rel.contains(&ql) {
                score += 50;
            }
            if lower_text.contains(&ql) {
                score += 30;
            }
        }
        for kw in &kws {
            if has_symbol_definition(&lower_text, kw) {
                score += 60;
            }
            if lower_rel.contains(kw) {
                score += 15;
            }
            if lower_text.contains(kw) {
                score += 5;
            }
        }
        if is_test_file(rel) {
            if score > 0 || all_files.len() <= 16 {
                check_inputs.push(rel.clone());
            }
        } else {
            scored_src.push((score, rel.clone()));
        }
    }

    scored_src.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let dominant_single = scored_src.len() >= 2
        && scored_src[0].0 >= 100
        && scored_src[0].0 >= scored_src[1].0.saturating_mul(2);
    let take_writes = if dominant_single {
        1
    } else {
        max_writes.max(1)
    };

    let write_paths: Vec<String> = scored_src
        .iter()
        .take(take_writes)
        .map(|(_, p)| p.clone())
        .collect();

    let max_reads = if dominant_single { 2 } else { 4 };
    let read_paths = discover_auto_context(project_dir, &write_paths, &check_inputs, max_reads);
    check_inputs.truncate(8);
    (write_paths, read_paths, check_inputs)
}

/// Auto-detects the project's real verification command when the parent omits `checks`.
pub fn detect_project_checks(project_dir: &Path, check_inputs: &[String]) -> Vec<String> {
    if project_dir.join("Cargo.toml").is_file() {
        return vec!["cargo test --offline".into()];
    }
    if project_dir.join("go.mod").is_file() {
        return vec!["go test ./...".into()];
    }
    if project_dir.join("package.json").is_file() {
        return vec!["npm test".into()];
    }
    // Python unittest discovery
    let py_tests: Vec<&String> = check_inputs
        .iter()
        .filter(|p| p.ends_with(".py") && is_test_file(p))
        .collect();
    if !py_tests.is_empty() {
        if py_tests.len() == 1 {
            let mod_name = py_tests[0].trim_end_matches(".py").replace('/', ".");
            if mod_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
            {
                return vec![format!("python3 -B -m unittest {mod_name}")];
            }
        }
        return vec!["python3 -B -m unittest discover -s . -p 'test_*.py'".into()];
    }
    if project_dir.join("pyproject.toml").is_file() || project_dir.join("pytest.ini").is_file() {
        return vec!["python3 -B -m pytest -q".into()];
    }
    Vec::new()
}

/// Lightweight 1-hop local import resolver for Python, Rust, JS/TS, and C/C++.
pub fn discover_auto_context(
    project_dir: &Path,
    write_paths: &[String],
    existing_reads: &[String],
    max_files: usize,
) -> Vec<String> {
    let mut seen: HashSet<String> = write_paths
        .iter()
        .chain(existing_reads.iter())
        .cloned()
        .collect();
    let mut discovered = Vec::new();

    for rel in write_paths {
        if discovered.len() >= max_files {
            break;
        }
        let Ok(text) = crate::workspace::read_text(project_dir, rel) else {
            continue;
        };
        let parent_rel = Path::new(rel).parent().unwrap_or_else(|| Path::new(""));
        for candidate in extract_import_candidates(&text, parent_rel) {
            #[cfg(windows)]
            let candidate = candidate.replace('\\', "/");
            if discovered.len() >= max_files {
                break;
            }
            if !seen.contains(&candidate)
                && crate::workspace::safe_file(project_dir, &candidate).is_ok_and(|p| p.is_file())
            {
                seen.insert(candidate.clone());
                discovered.push(candidate);
            }
        }
    }
    discovered
}

fn extract_import_candidates(text: &str, parent_rel: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("from ") {
            if let Some(mod_path) = rest.split_whitespace().next() {
                let cleaned = mod_path.trim_start_matches('.').replace('.', "/");
                if !cleaned.is_empty() {
                    out.push(format!("{cleaned}.py"));
                    if !parent_rel.as_os_str().is_empty() {
                        out.push(
                            parent_rel
                                .join(format!("{cleaned}.py"))
                                .to_string_lossy()
                                .into_owned(),
                        );
                    }
                }
            }
        } else if let Some(rest) = t.strip_prefix("import ")
            && let Some(mod_path) = rest.split([',', ' ']).next()
        {
            let cleaned = mod_path.trim().replace('.', "/");
            if !cleaned.is_empty() && !cleaned.contains('"') && !cleaned.contains('\'') {
                out.push(format!("{cleaned}.py"));
            }
        }
        if let Some(rest) = t.strip_prefix("use crate::") {
            if let Some(seg) = rest.split("::").next() {
                let seg = seg.trim_end_matches(';');
                if !seg.is_empty() {
                    out.push(format!("src/{seg}.rs"));
                    out.push(format!("{seg}.rs"));
                }
            }
        } else if let Some(rest) = t.strip_prefix("mod ") {
            let seg = rest.trim_end_matches(';').trim();
            if !seg.is_empty() && !seg.contains(' ') {
                out.push(
                    parent_rel
                        .join(format!("{seg}.rs"))
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        if let Some(idx) = t.find("from '").or_else(|| t.find("from \"")) {
            let after = &t[idx + 6..];
            if let Some(end) = after.find(['\'', '"']) {
                let spec = &after[..end];
                if spec.starts_with("./") {
                    let clean = spec.trim_start_matches("./");
                    for ext in ["", ".ts", ".tsx", ".js", ".mjs"] {
                        out.push(
                            parent_rel
                                .join(format!("{clean}{ext}"))
                                .to_string_lossy()
                                .into_owned(),
                        );
                    }
                }
            }
        }
        if let Some(rest) = t.strip_prefix("#include \"")
            && let Some(end) = rest.find('"')
        {
            let h = &rest[..end];
            out.push(parent_rel.join(h).to_string_lossy().into_owned());
            out.push(h.to_string());
        }
    }
    out
}
