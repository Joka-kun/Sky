// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! A narrow hint for Python source transported as a JSON string.
//! Inspect decoded text only. Never run the candidate or quote it in feedback.
use super::{JsonValue, Session};

const REVIEW: &str = "Check the length of the Python literal compared with a string loop variable. One iteration yields one character. Repeated escaping can produce two characters at runtime. Distinguish the saved Python source from JSON transport. For a single backslash, Python source uses two backslashes between quotes. Reread the saved file, check the intended characters, correct only if necessary, then run code_verify with complete:true again.";

fn identifier(s: &str) -> bool {
    // A conservative hint, not a Python parser. Preserve the 64-character
    // budget and support ordinary non-ASCII names without accepting numeric starts.
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && chars
            .enumerate()
            .all(|(i, c)| i < 63 && (c.is_alphabetic() || c.is_ascii_digit() || c == '_'))
}

// Ordinary quoted Python literals only. Two escaped backslashes, or an
// escaped backslash followed by a letter, have length two after decoding.
fn double_escape(literal: &str) -> bool {
    match literal.as_bytes() {
        [q @ (b'\'' | b'"'), b'\\', b'\\', b'\\', b'\\', end]
        | [q @ (b'\'' | b'"'), b'\\', b'\\', b'n' | b'r' | b't', end] => q == end,
        _ => false,
    }
}

// Recognize a direct loop and a simple comparison in its body. Skip
// ambiguous scopes, container expressions, docstrings and compound tests.
fn sequence(source: &str) -> Option<(&str, &str)> {
    if source.len() > 32768
        || !source.contains(r"\\")
        || source.contains("'''")
        || source.contains("\"\"\"")
    {
        return None;
    }
    let mut current = None;
    let mut signature = "";
    for raw in source.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        if indent == 0 {
            signature = if line.starts_with("def ") && line.ends_with(':') {
                line
            } else {
                ""
            };
        }
        if current.is_some_and(|(level, _, _)| indent <= level) {
            current = None;
        }
        if signature.is_empty() || indent == 0 {
            continue;
        }
        if let Some(header) = line.strip_prefix("for ") {
            current = None;
            if let Some((item, input)) = header.strip_suffix(':').and_then(|v| v.split_once(" in "))
                && identifier(item)
                && identifier(input)
                && item != input
            {
                current = Some((indent, item, input));
            }
            continue;
        }
        let Some((_, item, input)) = current else {
            continue;
        };
        if let Some(rest) = line.strip_prefix(item)
            && rest.trim_start().starts_with('=')
        {
            current = None;
            continue;
        }
        if let Some(test) = line
            .strip_prefix("if ")
            .or_else(|| line.strip_prefix("elif "))
            && let Some(expr) = test.strip_suffix(':').and_then(|s| s.strip_prefix(item))
            && let Some(rhs) = expr
                .trim_start()
                .strip_prefix("==")
                .or_else(|| expr.trim_start().strip_prefix("!="))
            && double_escape(rhs.trim())
        {
            return Some((signature, input));
        }
    }
    None
}

fn declares_string(text: &str, name: &str) -> bool {
    if text.len() > 32768 {
        return false;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(pos, _)| {
        if text[..pos].ends_with(word) {
            return false;
        }
        let rest = &text[pos + name.len()..];
        [" is a string", " is a str", " — строка", ": str"]
            .iter()
            .any(|prefix| {
                rest.strip_prefix(prefix)
                    .is_some_and(|tail| !tail.starts_with(word))
            })
    })
}

impl Session<'_> {
    pub(super) fn character_reminder(&self, draft: &crate::sealed::Draft) -> Option<&'static str> {
        let [target] = draft.write_scope.as_slice() else {
            return None;
        };
        let source = self.last_full_write(target)?;
        let (signature, name) = sequence(source)?;
        let declared = declares_string(signature, name)
            || draft
                .requirements
                .iter()
                .any(|r| r.source == "user" && declares_string(&r.text, name))
            || self.turns.iter().any(|turn| {
                turn.tool_calls
                    .iter()
                    .zip(&turn.tool_results)
                    .any(|(call, result)| {
                        call.name == "code_read"
                            && call.arguments.as_object().is_some_and(|o| o.len() == 1)
                            && result.get("ok").and_then(JsonValue::as_bool) == Some(true)
                            && result.get("truncated").and_then(JsonValue::as_bool) == Some(false)
                            && result
                                .get("path")
                                .and_then(JsonValue::as_str)
                                .is_some_and(|p| {
                                    p != target && draft.inputs.iter().any(|input| input == p)
                                })
                            && result
                                .get("text")
                                .and_then(JsonValue::as_str)
                                .is_some_and(|s| declares_string(s, name))
                    })
            });
        declared.then_some(REVIEW)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_literal_width_after_json_decoding() {
        for text in [r#""\\\\""#, r"'\\\\'", r"'\\n'", r#""\\t""#, r"'\\r'"] {
            assert!(double_escape(text), "{text}");
        }
        for text in [
            r#""\\""#,
            r"'\\'",
            r"'\n'",
            r"'x'",
            r"r'\\'",
            r"'\\nabc'",
            r#"'\\t""#,
        ] {
            assert!(!double_escape(text), "{text}");
        }
    }

    #[test]
    fn checks_direct_character_tests_in_their_own_loop() {
        let body = r#"def parse(line: str):
    for unit in line:
        if unit == " ":
            continue
        elif unit == "\\\\":
            return unit
"#;
        assert_eq!(
            sequence(&format!(
                "def earlier(line: str):\n    pass\n{}",
                body.replace("line: str", "line")
            )),
            Some(("def parse(line):", "line"))
        );
        assert_eq!(sequence(body), Some(("def parse(line: str):", "line")));
        assert_eq!(
            sequence(&body.replace("unit ==", "unit!=")),
            Some(("def parse(line: str):", "line"))
        );
        for (old, new) in [
            ("in line:", "in line.split():"),
            ("for unit", "for key, unit"),
            ("elif unit", "elif units"),
            ("elif unit", "    # elif unit"),
            ("elif unit", "unit = token\n        if unit"),
            ("elif unit", "for unit in tokens[1:]:\n            if unit"),
            ("        elif unit", "    if unit"),
            ("elif unit", "elif obj.unit"),
            ("elif unit", "elif other and unit"),
            ("def parse", "# def parse"),
            (r"\\\\", r"\\"),
        ] {
            assert_eq!(sequence(&body.replace(old, new)), None, "{new}");
        }
        assert_eq!(sequence(&format!("'''{body}'''")), None);
        assert_eq!(sequence(&format!("{body}{}", " ".repeat(32768))), None);
    }

    #[test]
    fn require_string_evidence_for_the_iterated_name() {
        for declaration in [
            "1: row is a string.",
            "def strip(row: str):",
            "row — строка.",
        ] {
            assert!(declares_string(declaration, "row"));
        }
        for declaration in [
            "array is a string.",
            "arrow is a string.",
            "row: stream",
            "row is a list of strings",
            "row is a structure",
            "my_row: str",
            "rows: str",
        ] {
            assert!(!declares_string(declaration, "row"));
        }
    }
}

#[cfg(test)]
mod identifier_hint_tests {
    use super::*;

    #[test]
    fn python_hint_accepts_bounded_cyrillic_identifiers() {
        let name = "ж".repeat(64);
        assert!(identifier("_поле2"));
        assert!(!identifier("2поле"));
        assert!(!identifier(""));
        assert!(!identifier("две части"));
        assert!(!identifier("v²"));
        assert!(identifier(&name));
        assert!(!identifier(&"ж".repeat(65)));

        let source = r#"def parse(строка: str):
    for буква in строка:
        if буква == "\\\\":
            return буква
"#;
        assert_eq!(
            sequence(source),
            Some(("def parse(строка: str):", "строка"))
        );
    }
}
