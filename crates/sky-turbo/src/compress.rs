pub const SKELETON_THRESHOLD_BYTES: usize = 1500;
pub const SKELETON_MAX_BYTES: usize = 1200;
pub const PREFILL_WRITE_MAX_BYTES: usize = 8192;
pub const FOCUSED_HUNK_MAX_BYTES: usize = 4096;
pub const PREFILL_SMALL_TASK_MAX_BYTES: usize = 16_384;
pub const DISTILL_MAX_BYTES: usize = 1200;

pub fn estimate_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    (text.len() as u64).div_ceil(4)
}

/// Strips ANSI CSI escape sequences (`ESC [ ... <letter>`) from terminal output.
pub fn strip_ansi(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            // Skip only complete CSI sequences. A truncated escape or an
            // unrelated UTF-8 byte must not consume the rest of a diagnostic.
            let mut end = i + 2;
            while matches!(bytes.get(end), Some(0x30..=0x3f)) {
                end += 1;
            }
            while matches!(bytes.get(end), Some(0x20..=0x2f)) {
                end += 1;
            }
            if matches!(bytes.get(end), Some(0x40..=0x7e)) {
                i = end + 1;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn is_signature_line(trimmed: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "import ",
        "from ",
        "use ",
        "package ",
        "namespace ",
        "#include ",
        "export ",
        "def ",
        "async def ",
        "class ",
        "fn ",
        "pub fn ",
        "pub(crate) fn ",
        "async fn ",
        "pub async fn ",
        "struct ",
        "pub struct ",
        "enum ",
        "pub enum ",
        "trait ",
        "pub trait ",
        "impl ",
        "type ",
        "pub type ",
        "interface ",
        "function ",
        "async function ",
        "func ",
        "const ",
        "pub const ",
    ];
    PREFIXES.iter().any(|p| trimmed.starts_with(p))
}

/// Keep the surrounding instructions visible when a short document includes
/// a large JSON array. Only Read inputs have a full snapshot in Python.
pub fn prefill_read(rel: &str, text: &str) -> String {
    let extension = rel.rsplit_once('.').map_or("", |(_, e)| e);
    if text.len() > SKELETON_THRESHOLD_BYTES
        && ["md", "txt", "rst"]
            .iter()
            .any(|e| extension.eq_ignore_ascii_case(e))
        && let Some(preview) = inline_array_preview(text)
    {
        return preview;
    }
    compress_to_skeleton(rel, text)
}

fn inline_array_preview(text: &str) -> Option<String> {
    // A small, fixed candidate count bounds work on malformed or nested input.
    // Use byte offsets, since decoding text can normalize CRLF or Unicode.
    for (start, _) in text.match_indices('[').take(8) {
        if start > SKELETON_THRESHOLD_BYTES {
            break;
        }
        let mut stream =
            serde_json::Deserializer::from_str(&text[start..]).into_iter::<serde::de::IgnoredAny>();
        if !matches!(stream.next(), Some(Ok(_))) {
            continue;
        }
        let size = stream.byte_offset();
        let end = start + size;
        if size <= SKELETON_THRESHOLD_BYTES
            || text.len() - size > SKELETON_THRESHOLD_BYTES
            || (text[..start].trim().is_empty() && text[end..].trim().is_empty())
        {
            continue;
        }
        // Include field names, never values, from a small first object.
        let head = &text[start + 1..end];
        let sample = &head[..head.floor_char_boundary(2048.min(head.len()))];
        let keys = match serde_json::Deserializer::from_str(sample)
            .into_iter::<serde_json::Value>()
            .next()
        {
            Some(Ok(serde_json::Value::Object(row))) => {
                let fields: Vec<_> = row.keys().take(16).collect();
                let names = serde_json::json!(fields).to_string();
                if names.len() <= 384 {
                    format!(", first object keys {names}")
                } else {
                    String::new()
                }
            }
            _ => String::new(),
        };
        return Some(format!(
            "[preview: inline JSON array omitted{keys}. Read it with json.loads(open(path, 'rb').read()[{start}:{end}]).]\n{}<JSON array>{}",
            &text[..start],
            &text[end..]
        ));
    }
    None
}

/// Compresses large source files into a line-indexed structural skeleton.
/// Small files and task documents up to their size limit retain every line.
pub fn compress_to_skeleton(rel: &str, text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let is_task_doc = rel.eq_ignore_ascii_case("TASK.md") || rel.ends_with("/TASK.md");
    if text.len() <= SKELETON_THRESHOLD_BYTES
        || (is_task_doc && text.len() <= PREFILL_SMALL_TASK_MAX_BYTES)
    {
        let mut out = String::with_capacity(text.len() + total * 6);
        for (i, line) in lines.iter().enumerate() {
            out.push_str(&format!("{}| {}\n", i + 1, line));
        }
        return out;
    }

    let ext = rel
        .rsplit_once('.')
        .map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase());
    if matches!(ext.as_str(), "csv" | "tsv" | "json" | "ndjson" | "jsonl") {
        return preview(rel, &lines, 4, 2);
    }
    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "[skeleton of {rel} ({total} lines, {} bytes) — call code_read(path, start, end) for exact bodies]\n",
        text.len()
    ));

    let mut skipped = 0usize;
    let mut kept = 0usize;
    let mut truncated_at: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let indent_ok = !line.starts_with("        ");
        if indent_ok && is_signature_line(trimmed) {
            let entry = format!("{}| {}\n", i + 1, line);
            if out.len() + entry.len() > SKELETON_MAX_BYTES {
                truncated_at = Some(i);
                break;
            }
            if skipped > 0 {
                out.push_str(&format!("  ... ({skipped} lines omitted)\n"));
                skipped = 0;
            }
            out.push_str(&entry);
            kept += 1;
        } else {
            skipped += 1;
        }
    }
    if let Some(pos) = truncated_at {
        out.push_str(&format!(
            "  ... ({} lines omitted; skeleton capped at {SKELETON_MAX_BYTES}B)\n",
            total.saturating_sub(pos)
        ));
    } else if skipped > 0 {
        out.push_str(&format!("  ... ({skipped} lines omitted)\n"));
    }
    if kept == 0 {
        return preview(rel, &lines, 20, 10);
    }
    out
}

// Always mark omissions, including partial UTF-8 lines. Never let a single
// minified JSON record consume the entire model context.
fn preview(rel: &str, lines: &[&str], head: usize, tail: usize) -> String {
    let count = lines.len();
    let first = count.min(head);
    let last = count.saturating_sub(tail).max(first);
    let mut out = format!("[preview of {rel} ({count} lines)]\n");
    // Share a bounded excerpt across the displayed records, letting short
    // previews include complete, wider lines without expanding long ones.
    let per_line = (3072 / count.clamp(1, head + tail)).min(512);
    for i in (0..first).chain(last..count) {
        if i == last && first < last {
            out.push_str(&format!("  ... ({} lines omitted)\n", last - first));
        }
        let line = lines[i];
        let end = line.floor_char_boundary(per_line.min(line.len()));
        let mark = if end < line.len() {
            " … [rest omitted]"
        } else {
            ""
        };
        out.push_str(&format!("{}| {}{mark}\n", i + 1, &line[..end]));
    }
    out
}

fn extract_focus_tokens(query: Option<&str>, task: &str) -> (Vec<String>, Vec<String>) {
    let mut primary = Vec::new();
    if let Some(q) = query {
        let ql = q.trim().to_ascii_lowercase();
        if ql.len() >= 3 {
            primary.push(ql);
        }
        for tok in q.split(|c: char| !c.is_alphanumeric() && c != '_') {
            let tl = tok.to_ascii_lowercase();
            if tl.len() >= 3 && !primary.contains(&tl) {
                primary.push(tl);
            }
        }
    }
    let mut secondary = Vec::new();
    for tok in task.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if tok.len() < 4 {
            continue;
        }
        let lower = tok.to_ascii_lowercase();
        if matches!(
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
                | "check"
                | "checks"
                | "passes"
                | "handling"
                | "stopped"
        ) {
            continue;
        }
        // Strongly favor identifiers (snake_case or camelCase)
        let is_ident = tok.contains('_')
            || (tok.chars().any(|c| c.is_lowercase()) && tok.chars().any(|c| c.is_uppercase()));
        if (is_ident || tok.len() >= 6) && !primary.contains(&lower) && !secondary.contains(&lower)
        {
            secondary.push(lower);
        }
    }
    (primary, secondary)
}

/// For large writable files (> `PREFILL_WRITE_MAX_BYTES`), extracts line-numbered focused hunks
/// around `query` / task identifier matches (capped to `PREFILL_WRITE_MAX_BYTES`), enabling
/// 1-turn edits even on 50-100 KiB files. Falls back to structural skeleton if nothing matches.
pub fn compress_focused_write_file(
    rel: &str,
    text: &str,
    query: Option<&str>,
    task: &str,
) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    if text.len() <= PREFILL_WRITE_MAX_BYTES {
        let mut out = String::with_capacity(text.len() + total * 6);
        for (i, line) in lines.iter().enumerate() {
            out.push_str(&format!("{}| {}\n", i + 1, line));
        }
        return out;
    }

    let (primary, secondary) = extract_focus_tokens(query, task);
    let mut hit_lines: Vec<usize> = Vec::new();

    if !primary.is_empty() {
        for (i, line) in lines.iter().enumerate() {
            let lower = line.to_ascii_lowercase();
            if primary.iter().any(|p| lower.contains(p)) {
                hit_lines.push(i);
            }
        }
    }
    if hit_lines.is_empty() && !secondary.is_empty() {
        for (i, line) in lines.iter().enumerate() {
            let lower = line.to_ascii_lowercase();
            if secondary.iter().any(|s| lower.contains(s)) {
                hit_lines.push(i);
            }
        }
    }

    if hit_lines.is_empty() {
        return compress_to_skeleton(rel, text);
    }

    // Prioritize definition lines first (top 2 defs or top 3 general hits), merging compact windows.
    let def_hits: Vec<usize> = hit_lines
        .iter()
        .copied()
        .filter(|&i| is_signature_line(lines[i].trim()))
        .collect();
    let chosen: Vec<usize> = if !def_hits.is_empty() {
        def_hits.into_iter().take(2).collect()
    } else {
        hit_lines.into_iter().take(3).collect()
    };

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for h in chosen {
        let s = h.saturating_sub(5);
        let e = (h + 55).min(total);
        ranges.push((s, e));
    }
    ranges.sort_by_key(|r| r.0);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut()
            && s <= last.1 + 5
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }

    let mut out = String::with_capacity(FOCUSED_HUNK_MAX_BYTES.min(text.len()) + 256);
    out.push_str(&format!(
        "[focused hunks of {rel} ({total} lines, {} bytes) — call code_read(path, start, end) for omitted lines]\n",
        text.len()
    ));

    let mut cursor = 0usize;
    for (s, e) in merged {
        if s > cursor {
            out.push_str(&format!("  ... ({} lines omitted)\n", s - cursor));
        }
        for (i, line) in lines.iter().enumerate().take(e).skip(s) {
            let entry = format!("{}| {line}\n", i + 1);
            if out.len() + entry.len() > FOCUSED_HUNK_MAX_BYTES {
                out.push_str(&format!(
                    "  ... ({} lines remaining)\n",
                    total.saturating_sub(i)
                ));
                return out;
            }
            out.push_str(&entry);
            cursor = i + 1;
        }
    }
    if cursor < total {
        out.push_str(&format!("  ... ({} lines omitted)\n", total - cursor));
    }
    out
}

fn is_diagnostic_signal_line(trimmed: &str) -> bool {
    const NEEDLES: &[&str] = &[
        "FAIL",
        "ERROR",
        "Error",
        "error:",
        "error[",
        "AssertionError",
        "assert",
        "Traceback",
        "panicked",
        "expected",
        "Expected",
        "!= ",
        "rejected",
        "failed",
        "Exception",
    ];
    !trimmed.is_empty() && NEEDLES.iter().any(|n| trimmed.contains(n))
}

pub fn distill_check_output(stdout: &str, stderr: &str) -> String {
    let clean_out = strip_ansi(stdout);
    let clean_err = strip_ansi(stderr);
    let mut combined = String::with_capacity(clean_out.len() + clean_err.len() + 2);
    if !clean_err.trim().is_empty() {
        combined.push_str(clean_err.trim_end());
        combined.push('\n');
    }
    if !clean_out.trim().is_empty() {
        combined.push_str(clean_out.trim_end());
    }
    if combined.len() <= DISTILL_MAX_BYTES {
        return combined.trim().to_string();
    }

    let lines: Vec<&str> = combined.lines().collect();
    let total = lines.len();
    let mut signal = String::with_capacity(DISTILL_MAX_BYTES + 128);
    let mut kept = 0usize;

    for line in &lines {
        let trimmed = line.trim();
        if is_diagnostic_signal_line(trimmed) {
            if signal.len() + trimmed.len() + 1 > DISTILL_MAX_BYTES {
                break;
            }
            signal.push_str(trimmed);
            signal.push('\n');
            kept += 1;
        }
    }

    if kept == 0 || signal.len() < 400 {
        let start = total.saturating_sub(12);
        for line in &lines[start..] {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if signal.len() + trimmed.len() + 1 > DISTILL_MAX_BYTES {
                break;
            }
            signal.push_str(trimmed);
            signal.push('\n');
        }
    }

    let omitted = total.saturating_sub(kept);
    if omitted > 0 {
        signal.push_str(&format!("[distilled: {omitted} noisy lines omitted]"));
    }
    signal.trim().to_string()
}
