// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

const MAX_INPUT_BYTES: usize = 4_194_304;
pub(crate) const MAX_CHAR_CAP: usize = 12_000;
const MAX_SEARCH_MATCHES: usize = 128;
const MAX_QUERY_CHARS: usize = 4_000;
const MAX_PATH_BYTES: usize = 240;

pub(crate) const INVALID_UTF8_MESSAGE: &str =
    "File content is not valid UTF-8. This operation requires UTF-8 text.";
pub const ENCODING_ERROR: &str = "ENCODING_ERROR";
pub const INPUT_TOO_LARGE: &str = "INPUT_TOO_LARGE";
pub const INVALID_RANGE: &str = "INVALID_RANGE";
pub const INVALID_QUERY: &str = "INVALID_QUERY";
pub const INVALID_PATH: &str = "INVALID_PATH";
pub(crate) const CURSOR_RANGE_MESSAGE: &str = "To continue, send only path and the previous next value as cursor. For a new line range, omit cursor and use start or end.";
pub(crate) const STALE_CURSOR_MESSAGE: &str = "Read cursor does not match the current file. Copy path and cursor exactly from the prior read and its next value; if the file changed, read again without cursor. No file content was returned.";
pub(crate) const DENIED_READ_MESSAGE: &str = "This path is not admitted by the task contract, so no file content was returned. Use code_search on an admitted directory or consult the provided file list; do not guess paths.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadPageError {
    Code(&'static str),
    StartAfterEnd(u64),
}

const READ_EOF_PREFIX: &str = "Read starts past EOF. File lines: ";
const READ_EOF_SUFFIX: &str = ". Use a valid start line or omit the range.";

pub(crate) fn eof_message(lines: u64) -> String {
    format!("{READ_EOF_PREFIX}{lines}{READ_EOF_SUFFIX}")
}

pub(crate) fn trusted_eof_message(message: &str, start: u64) -> Option<String> {
    let count = message
        .strip_prefix(READ_EOF_PREFIX)?
        .strip_suffix(READ_EOF_SUFFIX)?;
    let lines = count.parse::<u64>().ok()?;
    if lines >= start || lines > MAX_INPUT_BYTES as u64 || count != lines.to_string() {
        return None;
    }
    Some(eof_message(lines))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadView {
    pub text: String,
    pub truncated: bool,
    pub next: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchView {
    pub text: String,
    pub truncated: bool,
}

/// A continuation is scoped to the full file SHA, selected end line, and a
/// one-based Unicode scalar column. It carries no path or read authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadCursor {
    pub sha256: String,
    pub line: u64,
    pub column: u64,
    pub end: u64,
}
impl ReadCursor {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let parts: Vec<_> = raw.split(':').collect();
        if parts.len() != 4
            || parts[0].len() != 64
            || !parts[0]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(INVALID_RANGE.into());
        }
        let number = |s: &str| -> Result<u64, String> {
            let n = s.parse::<u64>().map_err(|_| INVALID_RANGE.to_string())?;
            if n == 0 || n.to_string() != s {
                return Err(INVALID_RANGE.into());
            }
            Ok(n)
        };
        let cursor = Self {
            sha256: parts[0].into(),
            line: number(parts[1])?,
            column: number(parts[2])?,
            end: number(parts[3])?,
        };
        if cursor.line > cursor.end {
            return Err(INVALID_RANGE.into());
        }
        Ok(cursor)
    }
    fn encode(&self) -> String {
        format!("{}:{}:{}:{}", self.sha256, self.line, self.column, self.end)
    }
}

pub fn read_view(bytes: &[u8], start: Option<u64>, end: Option<u64>) -> Result<ReadView, String> {
    read_page(bytes, start, end, None)
}

pub fn read_page(
    bytes: &[u8],
    start: Option<u64>,
    end: Option<u64>,
    cursor: Option<&str>,
) -> Result<ReadView, String> {
    read_page_with_limit(bytes, start, end, cursor, MAX_CHAR_CAP).map_err(|error| match error {
        ReadPageError::Code(code) => code.into(),
        ReadPageError::StartAfterEnd(_) => INVALID_RANGE.into(),
    })
}

pub(crate) fn read_page_with_limit(
    bytes: &[u8],
    start: Option<u64>,
    end: Option<u64>,
    cursor: Option<&str>,
    max_chars: usize,
) -> Result<ReadView, ReadPageError> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(ReadPageError::Code(INPUT_TOO_LARGE));
    }
    let s = std::str::from_utf8(bytes).map_err(|_| ReadPageError::Code(ENCODING_ERROR))?;
    read_text_lines(s, bytes, start, end, cursor, max_chars)
}

/// Read-only inputs may contain arbitrary bytes. Keep text edits on their
/// existing UTF-8 path and bind continuation tokens to the original bytes.
pub(crate) fn read_input_page(
    bytes: &[u8],
    start: Option<u64>,
    end: Option<u64>,
    cursor: Option<&str>,
    max_chars: usize,
) -> Result<ReadView, ReadPageError> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(ReadPageError::Code(INPUT_TOO_LARGE));
    }
    if let Ok(text) = std::str::from_utf8(bytes)
        && !bytes.contains(&0)
    {
        return read_text_lines(text, bytes, start, end, cursor, max_chars);
    }

    const ROW_BYTES: usize = 16;
    const MAX_HEX_CHARS: usize = 1024;
    read_lines(
        bytes,
        bytes.len().div_ceil(ROW_BYTES),
        start,
        end,
        cursor,
        max_chars.min(MAX_HEX_CHARS),
        |index| {
            use std::fmt::Write;
            let offset = index * ROW_BYTES;
            let mut row = format!("hex@{offset:08x}");
            for byte in &bytes[offset..bytes.len().min(offset + ROW_BYTES)] {
                write!(row, " {byte:02x}").expect("writing to a String");
            }
            row.push('\n');
            std::borrow::Cow::Owned(row)
        },
    )
}

fn read_text_lines(
    text: &str,
    bytes: &[u8],
    start: Option<u64>,
    end: Option<u64>,
    cursor: Option<&str>,
    max_chars: usize,
) -> Result<ReadView, ReadPageError> {
    let lines: Vec<_> = text.split_inclusive('\n').collect();
    read_lines(bytes, lines.len(), start, end, cursor, max_chars, |index| {
        lines[index].into()
    })
}

fn read_lines<'a>(
    bytes: &[u8],
    line_count: usize,
    start: Option<u64>,
    end: Option<u64>,
    cursor: Option<&str>,
    max_chars: usize,
    line_at: impl Fn(usize) -> std::borrow::Cow<'a, str>,
) -> Result<ReadView, ReadPageError> {
    let total = line_count as u64;
    let (st, column, en) = if let Some(raw) = cursor {
        if start.is_some() || end.is_some() {
            return Err(ReadPageError::Code(INVALID_RANGE));
        }
        let c = ReadCursor::parse(raw).map_err(|_| ReadPageError::Code(INVALID_RANGE))?;
        if c.sha256 != crate::sha256::hex(bytes) {
            return Err(ReadPageError::Code("STALE_READ"));
        }
        if c.end > total {
            return Err(ReadPageError::Code(INVALID_RANGE));
        }
        (c.line, c.column, c.end)
    } else {
        if start == Some(0) || end == Some(0) || start.zip(end).is_some_and(|(s, e)| s > e) {
            return Err(ReadPageError::Code(INVALID_RANGE));
        }
        (start.unwrap_or(1), 1, end.unwrap_or(total).min(total))
    };
    if total == 0 && st == 1 && cursor.is_none() {
        return Ok(ReadView {
            text: String::new(),
            truncated: false,
            next: None,
        });
    }
    if st > total && cursor.is_none() {
        return Err(ReadPageError::StartAfterEnd(total));
    }
    if en < st {
        return Err(ReadPageError::Code(INVALID_RANGE));
    }
    let mut out = String::new();
    let mut used = 0;
    for line_num in st..=en {
        let line = line_at((line_num - 1) as usize);
        let skip = if line_num == st { column - 1 } else { 0 };
        let count = line.chars().count() as u64;
        if skip > count {
            return Err(ReadPageError::Code(INVALID_RANGE));
        }
        // Older cursors can point just beyond the last unterminated line.
        if skip == count {
            continue;
        }
        let prefix = format!("{}: ", line_num);
        let prefix_len = prefix.chars().count();
        // Never clip a display prefix or emit a prefix without making progress.
        if max_chars - used <= prefix_len {
            let next = ReadCursor {
                sha256: crate::sha256::hex(bytes),
                line: line_num,
                column: skip + 1,
                end: en,
            }
            .encode();
            return Ok(ReadView {
                text: out,
                truncated: true,
                next: Some(next),
            });
        }
        out.push_str(&prefix);
        used += prefix_len;
        let remaining = (count - skip) as usize;
        let take = remaining.min(max_chars - used);
        out.extend(line.chars().skip(skip as usize).take(take));
        used += take;
        if take < remaining {
            let next = ReadCursor {
                sha256: crate::sha256::hex(bytes),
                line: line_num,
                column: skip + take as u64 + 1,
                end: en,
            }
            .encode();
            return Ok(ReadView {
                text: out,
                truncated: true,
                next: Some(next),
            });
        }
    }
    Ok(ReadView {
        text: out,
        truncated: false,
        next: None,
    })
}

pub struct SearchBuilder {
    query: String,
    acc_text: String,
    char_count: usize,
    matches_count: usize,
    truncated: bool,
}

impl SearchBuilder {
    pub fn new(query: &str) -> Result<Self, String> {
        if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS {
            return Err(INVALID_QUERY.to_string());
        }
        Ok(Self {
            query: query.to_string(),
            acc_text: String::new(),
            char_count: 0,
            matches_count: 0,
            truncated: false,
        })
    }

    pub fn push(&mut self, path: &str, bytes: &[u8]) -> Result<bool, String> {
        if self.truncated {
            return Ok(true);
        }

        if path.is_empty()
            || path.len() > MAX_PATH_BYTES
            || path.contains('\n')
            || path.contains('\r')
            || path.contains('\0')
        {
            return Err(INVALID_PATH.to_string());
        }

        if bytes.len() > MAX_INPUT_BYTES {
            return Err(INPUT_TOO_LARGE.to_string());
        }

        let s = std::str::from_utf8(bytes).map_err(|_| ENCODING_ERROR.to_string())?;
        for (idx, raw) in s.split_terminator('\n').enumerate() {
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if line.contains(&self.query) {
                if self.matches_count >= MAX_SEARCH_MATCHES {
                    self.truncated = true;
                    return Ok(true);
                }

                let line_num = idx + 1;
                let formatted_line = format!("{}:{}:{}\n", path, line_num, line);
                let line_char_count = formatted_line.chars().count();

                if self.char_count + line_char_count > MAX_CHAR_CAP {
                    let remain = MAX_CHAR_CAP.saturating_sub(self.char_count);
                    let clipped: String = formatted_line.chars().take(remain).collect();
                    self.acc_text.push_str(&clipped);
                    self.char_count += clipped.chars().count();
                    self.matches_count += 1;
                    self.truncated = true;
                    return Ok(true);
                } else {
                    self.acc_text.push_str(&formatted_line);
                    self.char_count += line_char_count;
                    self.matches_count += 1;
                }
            }
        }

        Ok(self.truncated)
    }

    pub fn finish(self) -> SearchView {
        SearchView {
            text: self.acc_text,
            truncated: self.truncated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_binary_pages_preserve_exact_bytes_and_pin_the_cursor() {
        let bytes: Vec<u8> = (0..=255).cycle().take(735).collect();
        let mut displayed = String::new();
        let mut cursor = None;
        loop {
            let page =
                read_input_page(&bytes, None, None, cursor.as_deref(), MAX_CHAR_CAP).unwrap();
            assert!(page.text.len() <= 1024);
            for line in page.text.split_inclusive('\n') {
                displayed.push_str(line.split_once(": ").unwrap().1);
            }
            if let Some(next) = &page.next {
                let mut changed = bytes.clone();
                changed[0] = 1;
                assert_eq!(
                    read_input_page(&changed, None, None, Some(next), MAX_CHAR_CAP),
                    Err(ReadPageError::Code("STALE_READ"))
                );
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        let mut recovered = Vec::new();
        for row in displayed.lines() {
            let (offset, hex) = row.split_once(' ').unwrap();
            assert_eq!(offset, format!("hex@{:08x}", recovered.len()));
            recovered.extend(
                hex.split_whitespace()
                    .map(|b| u8::from_str_radix(b, 16).unwrap()),
            );
        }
        assert_eq!(recovered, bytes);
        let range = read_input_page(&bytes, Some(2), Some(2), None, MAX_CHAR_CAP).unwrap();
        assert_eq!(
            range.text,
            "2: hex@00000010 10 11 12 13 14 15 16 17 18 19 1a 1b 1c 1d 1e 1f\n"
        );
        assert!(!range.truncated);
        assert_eq!(
            read_input_page(&bytes, Some(100), None, None, MAX_CHAR_CAP),
            Err(ReadPageError::StartAfterEnd(46))
        );
        for data in [b"hi\0".as_slice(), b"\xff"] {
            assert!(
                read_input_page(data, None, None, None, 100)
                    .unwrap()
                    .text
                    .contains("hex@00000000")
            );
        }
        for text in [b"plain\r\n".as_slice(), "строка".as_bytes(), b""] {
            assert_eq!(
                read_input_page(text, None, None, None, 100),
                read_page_with_limit(text, None, None, None, 100)
            );
        }
    }

    #[test]
    fn test_read_view_basic() {
        let text = b"hello\nworld\n";
        let view = read_view(text, None, None).unwrap();
        assert_eq!(view.text, "1: hello\n2: world\n");
        assert!(!view.truncated);
    }

    #[test]
    fn test_read_view_crlf_and_empty() {
        let text = b"foo\r\nbar\r\nbaz";
        let view = read_view(text, Some(2), Some(3)).unwrap();
        assert_eq!(view.text, "2: bar\r\n3: baz");
        assert!(!view.truncated);

        let empty = b"";
        let v_empty = read_view(empty, None, None).unwrap();
        assert_eq!(v_empty.text, "");
        assert!(!v_empty.truncated);

        assert!(read_view(empty, Some(2), None).is_err());
    }

    #[test]
    fn read_pages_round_trip_line_endings_and_unterminated_last_line() {
        for source in ["no final LF", "a\r\nb\nc\r\n", "a\r\nb\nc\r", "\r\n\n"] {
            for limit in 5..=15 {
                let mut recovered = String::new();
                let mut cursor = None;
                loop {
                    let page = read_page_with_limit(
                        source.as_bytes(),
                        None,
                        None,
                        cursor.as_deref(),
                        limit,
                    )
                    .unwrap();
                    for line in page.text.split_inclusive('\n') {
                        recovered.push_str(line.split_once(": ").unwrap().1);
                    }
                    cursor = page.next;
                    if cursor.is_none() {
                        break;
                    }
                }
                assert_eq!(source, recovered);
            }
        }
    }

    #[test]
    fn test_read_view_ranges_and_errors() {
        let text = b"line1\nline2";
        assert!(read_view(text, Some(0), Some(1)).is_err());
        assert!(read_view(text, Some(2), Some(1)).is_err());
        assert_eq!(
            read_page_with_limit(text, Some(3), None, None, MAX_CHAR_CAP),
            Err(ReadPageError::StartAfterEnd(2)),
        );
        assert_eq!(read_view(text, Some(3), None).unwrap_err(), INVALID_RANGE);
        assert!(read_view(text, Some(u64::MAX), None).is_err());

        let bad_utf8 = b"\xff\xfe";
        assert_eq!(read_view(bad_utf8, None, None).unwrap_err(), ENCODING_ERROR);
    }

    #[test]
    fn reduced_model_page_preserves_unicode_cursor_and_stale_check() {
        let source = "🙂".repeat(300);
        let first = read_page_with_limit(source.as_bytes(), None, None, None, 120).unwrap();
        let next = first.next.as_deref().unwrap();
        let second = read_page_with_limit(source.as_bytes(), None, None, Some(next), 120).unwrap();
        let last = read_page(source.as_bytes(), None, None, second.next.as_deref()).unwrap();
        assert_eq!(first.text.chars().count(), 120);
        assert_eq!(second.text.chars().count(), 120);
        assert!(!last.truncated);
        assert_eq!(
            [&first, &second, &last]
                .iter()
                .map(|page| page.text.matches('🙂').count())
                .sum::<usize>(),
            300
        );
        let changed = format!("{source}!");
        assert!(
            matches!(read_page(changed.as_bytes(), None, None, Some(next)), Err(e) if e == "STALE_READ")
        );
    }

    #[test]
    fn test_read_view_truncation() {
        let long_line = "a".repeat(12500);
        let view = read_view(long_line.as_bytes(), None, None).unwrap();
        assert!(view.truncated);
        assert_eq!(view.text.chars().count(), 12000);
    }

    #[test]
    fn test_search_builder_basic_and_limits() {
        let mut builder = SearchBuilder::new("match").unwrap();
        let content = b"first match\nno\nsecond match\n";
        let res = builder.push("test.txt", content).unwrap();
        assert!(!res);
        let view = builder.finish();
        assert_eq!(
            view.text,
            "test.txt:1:first match\ntest.txt:3:second match\n"
        );
        assert!(!view.truncated);
    }

    #[test]
    fn test_search_builder_128_limit() {
        let mut builder = SearchBuilder::new("foo").unwrap();
        let mut content = String::new();
        for _ in 0..128 {
            content.push_str("foo\n");
        }
        let stop = builder.push("f1.txt", content.as_bytes()).unwrap();
        assert!(!stop);
        let view = builder.finish();
        assert!(!view.truncated);

        let mut builder2 = SearchBuilder::new("foo").unwrap();
        content.push_str("foo\n"); // 129 lines
        let stop2 = builder2.push("f2.txt", content.as_bytes()).unwrap();
        assert!(stop2);
        let view2 = builder2.finish();
        assert!(view2.truncated);
    }

    #[test]
    fn test_search_builder_atomic_failure() {
        let mut builder = SearchBuilder::new("foo").unwrap();
        builder.push("valid.txt", b"foo\n").unwrap();
        assert!(builder.push("bad.txt", b"\xff\xfe").is_err());
        let view = builder.finish();
        assert_eq!(view.text, "valid.txt:1:foo\n");
    }

    #[test]
    fn test_search_builder_validation() {
        assert!(SearchBuilder::new("").is_err());
        assert!(SearchBuilder::new(&"a".repeat(4001)).is_err());

        let mut builder = SearchBuilder::new("a").unwrap();
        assert!(builder.push("", b"a").is_err());
        assert!(builder.push("a\nb", b"a").is_err());
        assert!(builder.push("a\rb", b"a").is_err());
        assert!(builder.push("a\0b", b"a").is_err());
        assert!(builder.push(&"x".repeat(241), b"a").is_err());
    }
}
