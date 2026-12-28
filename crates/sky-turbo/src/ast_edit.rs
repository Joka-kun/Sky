use crate::types::{SkyError, SkyResult};

/// Finds the exact 0-based `[start_line, end_line_exclusive)` span of a named symbol
/// (`def`/`async def`/`class` for Python; `fn`/`struct`/`enum`/`trait`/`impl`/`func`/`function`/`class`
/// for brace-delimited languages) without external C grammar dependencies.
pub fn find_symbol_span(rel: &str, text: &str, symbol: &str) -> SkyResult<(usize, usize)> {
    if symbol.trim().is_empty() {
        return Err(SkyError::InvalidContract("symbol cannot be empty".into()));
    }
    let lines: Vec<&str> = text.lines().collect();
    let is_python = rel.ends_with(".py");
    let mut matches = Vec::new();

    for (i, line) in lines.iter().enumerate() {
        if is_symbol_decl(line.trim(), symbol, is_python) {
            matches.push(i);
        }
    }

    if matches.is_empty() {
        return Err(SkyError::NotFound(format!(
            "symbol '{symbol}' not found in '{rel}'"
        )));
    }
    if matches.len() > 1 {
        return Err(SkyError::InvalidContract(format!(
            "symbol '{symbol}' is ambiguous ({} definitions in '{rel}') — use line_start/line_end or target",
            matches.len()
        )));
    }

    let start = matches[0];
    let end = if is_python {
        find_python_block_end(&lines, start)
    } else {
        find_brace_block_end(&lines, start)
    };
    Ok((start, end))
}

fn is_symbol_decl(trimmed: &str, sym: &str, is_python: bool) -> bool {
    let prefixes: &[&str] = if is_python {
        &["def ", "async def ", "class "]
    } else {
        &[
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
            "func ",
            "function ",
            "async function ",
            "export function ",
            "export async function ",
            "export default function ",
            "class ",
            "export class ",
        ]
    };
    for p in prefixes {
        if let Some(rest) = trimmed.strip_prefix(p)
            && let Some(after) = rest.strip_prefix(sym)
        {
            let next = after.chars().next();
            if matches!(
                next,
                None | Some('(') | Some(':') | Some('{') | Some('<') | Some(' ') | Some('\t')
            ) {
                return true;
            }
        }
    }
    false
}

fn indent_width(line: &str) -> usize {
    line.bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .map(|b| if b == b'\t' { 4 } else { 1 })
        .sum()
}

fn find_python_block_end(lines: &[&str], start: usize) -> usize {
    let base_indent = indent_width(lines[start]);
    let mut end = start + 1;
    let mut last_non_blank = start + 1;
    while end < lines.len() {
        let trimmed = lines[end].trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            end += 1;
            continue;
        }
        let ind = indent_width(lines[end]);
        // Multi-line signature continuation or body must be indented deeper than def/class,
        // except a closing ')' at base_indent before ':' on multi-line signatures.
        if ind <= base_indent && !trimmed.starts_with(')') && !trimmed.starts_with("->") {
            break;
        }
        end += 1;
        last_non_blank = end;
    }
    last_non_blank
}

fn find_brace_block_end(lines: &[&str], start: usize) -> usize {
    let mut depth: i32 = 0;
    let mut saw_open = false;
    let mut in_block_comment = false;

    for (idx, line) in lines.iter().enumerate().skip(start) {
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut in_str: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if in_block_comment {
                if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    in_block_comment = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(q) = in_str {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    in_str = None;
                }
                i += 1;
                continue;
            }
            if b == b'/' && i + 1 < bytes.len() {
                if bytes[i + 1] == b'/' {
                    break;
                }
                if bytes[i + 1] == b'*' {
                    in_block_comment = true;
                    i += 2;
                    continue;
                }
            }
            if b == b'"' || b == b'\'' || b == b'`' {
                in_str = Some(b);
                i += 1;
                continue;
            }
            if b == b'{' {
                depth += 1;
                saw_open = true;
            } else if b == b'}' {
                depth -= 1;
                if saw_open && depth <= 0 {
                    return idx + 1;
                }
            }
            i += 1;
        }
        if !saw_open && line.trim_end().ends_with(';') {
            return idx + 1;
        }
    }
    lines.len()
}

/// Replaces a 1-indexed inclusive `[line_start..=line_end]` range with `replacement`.
pub fn replace_line_range(
    text: &str,
    line_start: usize,
    line_end: usize,
    replacement: &str,
) -> SkyResult<String> {
    let orig_lines: Vec<&str> = text.lines().collect();
    if line_start == 0 || line_end < line_start || line_end > orig_lines.len() {
        return Err(SkyError::InvalidContract(format!(
            "invalid line range {line_start}..={line_end} (file has {} lines)",
            orig_lines.len()
        )));
    }
    let mut out = Vec::with_capacity(orig_lines.len());
    for l in &orig_lines[..line_start - 1] {
        out.push(*l);
    }
    if !replacement.is_empty() {
        for l in replacement.lines() {
            out.push(l);
        }
    }
    for l in &orig_lines[line_end..] {
        out.push(*l);
    }
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut joined = out.join(eol);
    if !out.is_empty()
        && (text.ends_with('\n') || (line_end == orig_lines.len() && replacement.ends_with('\n')))
    {
        joined.push_str(eol);
    }
    Ok(joined)
}

/// Replaces a uniquely identified symbol's full definition block with `replacement`.
pub fn replace_symbol_block(
    rel: &str,
    text: &str,
    symbol: &str,
    replacement: &str,
) -> SkyResult<String> {
    let (start0, end0) = find_symbol_span(rel, text, symbol)?;
    replace_line_range(text, start0 + 1, end0, replacement)
}
