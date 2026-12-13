// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::collections::BTreeMap;
use std::path::Path;

use crate::file_state::State;
use crate::json::JsonValue;
use crate::sealed::Policy;
use crate::tool_protocol::{Gate, error_response, error_response_with_message, ok_response};
use crate::tool_text::{
    MAX_CHAR_CAP, ReadCursor, ReadPageError, ReadView, SearchBuilder, eof_message, read_input_page,
    read_page_with_limit,
};

type ReadArgs = (String, Option<u64>, Option<u64>, Option<String>);
type ReadArgsError = (Option<String>, &'static str);

pub const INTEGRITY_ERROR: &str = "INTEGRITY_ERROR";
pub const TOOL_UNAVAILABLE: &str = "TOOL_UNAVAILABLE";
pub const INVALID_ARGUMENTS: &str = "INVALID_ARGUMENTS";
pub const FILE_NOT_FOUND: &str = "FILE_NOT_FOUND";
pub const DENIED: &str = "DENIED";

const MAX_DIFF_SUMMARY_CHARS: usize = 12_000;
pub const MAX_HANDOFF_TEXT_CHARS: usize = 4_000;

enum ReadFailure {
    UserError(&'static str),
    StartAfterEnd(u64),
    IntegrityError,
}

pub(crate) fn resolve_search_scope(
    scope: &str,
    selected: &[String],
) -> Result<Vec<String>, &'static str> {
    // Search scopes are a presentation of selected file grants. Accept common
    // directory spellings without normalizing traversal, absolute paths, or
    // changing the syntax accepted for actual file reads and mutations.
    let scope = if scope == "./" {
        "."
    } else {
        scope.strip_prefix("./").unwrap_or(scope)
    };
    let directory = scope.ends_with('/');
    let scope = scope.strip_suffix('/').unwrap_or(scope);
    if scope.is_empty() {
        return Err(DENIED);
    }

    if scope == "." {
        let mut matches = Vec::new();
        for p in selected {
            matches.push(p.clone());
        }
        if matches.is_empty() {
            return Err(DENIED);
        }
        return Ok(matches);
    }

    if !directory && selected.iter().any(|path| path == scope) {
        crate::contract::validate_path_syntax(scope, false).map_err(|_| DENIED)?;
        return Ok(vec![scope.to_owned()]);
    }

    crate::contract::validate_private_directory_path(scope).map_err(|_| DENIED)?;
    let dir_prefix = format!("{}/", scope);
    let matches: Vec<String> = selected
        .iter()
        .filter(|path| path.starts_with(&dir_prefix))
        .cloned()
        .collect();

    if matches.is_empty() {
        return Err(DENIED);
    }

    Ok(matches)
}

pub struct Session {
    pub(crate) state: State,
    pub(crate) gate: Gate,
    pub(crate) fresh_reads: BTreeMap<String, String>,
    pub(crate) backups: crate::backups::Backups,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DiffAction {
    Create,
    Replace,
    Delete,
}

impl DiffAction {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            DiffAction::Create => "create",
            DiffAction::Replace => "replace",
            DiffAction::Delete => "delete",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DiffRow {
    pub(crate) path: String,
    pub(crate) action: DiffAction,
    pub(crate) original: Option<String>,
    pub(crate) current: Option<String>,
}

pub(crate) fn classify_change(
    orig_sha: Option<&str>,
    curr_sha: Option<&str>,
) -> Option<DiffAction> {
    match (orig_sha, curr_sha) {
        (None, Some(_)) => Some(DiffAction::Create),
        (Some(o), Some(c)) if o != c => Some(DiffAction::Replace),
        (Some(_), None) => Some(DiffAction::Delete),
        _ => None,
    }
}

pub(crate) fn format_diff_summary(diffs: &[DiffRow]) -> (String, bool) {
    let mut out = String::new();
    let mut current_chars = 0;
    let mut truncated = false;

    for (i, row) in diffs.iter().enumerate() {
        let line = if i == 0 {
            format!("{}: {}", row.action.as_str(), row.path)
        } else {
            format!("\n{}: {}", row.action.as_str(), row.path)
        };
        let line_chars = line.chars().count();
        if current_chars + line_chars > MAX_DIFF_SUMMARY_CHARS {
            let remain = MAX_DIFF_SUMMARY_CHARS.saturating_sub(current_chars);
            if remain > 0 {
                let clipped: String = line.chars().take(remain).collect();
                out.push_str(&clipped);
            }
            truncated = true;
            break;
        }
        out.push_str(&line);
        current_chars += line_chars;
    }

    (out, truncated)
}

impl Session {
    pub fn open(
        project: &Path,
        sealed: &str,
        policy: &Policy,
        private: &Path,
    ) -> Result<Self, String> {
        let validated = crate::envelope::validate(project, sealed, policy)?;
        let tool_limit = validated.draft.budgets.tool_calls;
        let seconds = validated.draft.budgets.seconds;

        let gate = Gate::from_budgets(tool_limit, seconds)?;
        let state = State::open(project, sealed, policy, private)?;

        Ok(Session {
            state,
            gate,
            fresh_reads: BTreeMap::new(),
            backups: crate::backups::Backups::new(),
        })
    }

    pub fn is_terminal(&self) -> bool {
        self.gate.is_terminal() || self.state.is_poisoned()
    }

    pub fn dispatch(&mut self, line: &str) -> JsonValue {
        self.dispatch_with_read_limit(line, MAX_CHAR_CAP)
    }

    pub(crate) fn dispatch_with_read_limit(&mut self, line: &str, read_limit: usize) -> JsonValue {
        let req = match self.gate.enter(line) {
            Ok(r) => r,
            Err(resp) => return resp,
        };

        if self.state.refresh().is_err() {
            self.gate.close();
            return error_response(Some(&req.id), INTEGRITY_ERROR);
        }

        self.fresh_reads
            .retain(|path, hash| match self.state.hashes().get(path) {
                Some(Some(curr_hash)) => curr_hash == hash,
                _ => false,
            });

        match req.tool.as_str() {
            "code_task" => self.dispatch_code_task(&req.id, &req.arguments),
            "code_compute" => crate::model_compute::dispatch(self, &req.id, &req.arguments),
            "code_read" => self.dispatch_code_read(&req.id, &req.arguments, read_limit),
            "code_search" => self.dispatch_code_search(&req.id, &req.arguments),
            "code_change" => crate::session_change::dispatch(self, &req.id, &req.arguments),
            "code_write" => crate::session_change::dispatch_write(self, &req.id, &req.arguments),
            "code_knowledge" => crate::model_guidance::dispatch(&req.id, &req.arguments),
            "code_browser" => {
                crate::tool_protocol::dispatch_ui_unavailable(&req.id, true, &req.arguments)
            }
            "code_computer" => {
                crate::tool_protocol::dispatch_ui_unavailable(&req.id, false, &req.arguments)
            }
            "code_run" | "code_verify" | "code_ui" => {
                error_response(Some(&req.id), TOOL_UNAVAILABLE)
            }
            _ => error_response(Some(&req.id), TOOL_UNAVAILABLE),
        }
    }

    fn dispatch_code_read(&mut self, id: &str, args: &JsonValue, read_limit: usize) -> JsonValue {
        let (path_str, start_opt, end_opt, cursor) = match self.parse_read_args(args) {
            Ok(parsed) => parsed,
            Err((opt_p, err_code)) => {
                if let Some(p) = opt_p {
                    self.fresh_reads.remove(&p);
                }
                return error_response(Some(id), err_code);
            }
        };

        let result =
            self.execute_code_read(&path_str, start_opt, end_opt, cursor.as_deref(), read_limit);
        match result {
            Ok((view, full_sha, rev)) => {
                self.fresh_reads.insert(path_str.clone(), full_sha.clone());
                let mut fields = vec![
                    ("path".to_string(), JsonValue::String(path_str)),
                    ("sha256".to_string(), JsonValue::String(full_sha)),
                    ("text".to_string(), JsonValue::String(view.text)),
                    ("truncated".to_string(), JsonValue::Bool(view.truncated)),
                    ("revision".to_string(), JsonValue::String(rev)),
                ];
                if let Some(next) = view.next {
                    fields.push(("next".into(), JsonValue::String(next)));
                }
                ok_response(id, fields)
            }
            Err(ReadFailure::UserError(err_code)) => {
                self.fresh_reads.remove(&path_str);
                error_response(Some(id), err_code)
            }
            Err(ReadFailure::StartAfterEnd(lines)) => {
                self.fresh_reads.remove(&path_str);
                error_response_with_message(Some(id), INVALID_ARGUMENTS, Some(&eof_message(lines)))
            }
            Err(ReadFailure::IntegrityError) => {
                self.fresh_reads.remove(&path_str);
                self.gate.close();
                error_response(Some(id), INTEGRITY_ERROR)
            }
        }
    }

    fn parse_read_args(&self, args: &JsonValue) -> Result<ReadArgs, ReadArgsError> {
        let map = match args.as_object() {
            Some(m) => m,
            None => return Err((None, INVALID_ARGUMENTS)),
        };

        let mut path_str: Option<String> = None;
        let mut start_val: Option<u64> = None;
        let mut end_val: Option<u64> = None;
        let mut cursor = None;
        let mut has_start = false;
        let mut has_end = false;

        for (k, v) in map {
            if k == "path"
                && let Some(s) = v.as_str()
            {
                path_str = Some(s.to_string());
            }
        }

        for (k, v) in map {
            match k.as_str() {
                "path" => match v.as_str() {
                    Some(_) => {}
                    _ => return Err((path_str, INVALID_ARGUMENTS)),
                },
                "start" => {
                    has_start = true;
                    match v {
                        JsonValue::Number(n) => match n.parse::<u64>() {
                            Ok(u) if u >= 1 => start_val = Some(u),
                            _ => return Err((path_str, INVALID_ARGUMENTS)),
                        },
                        _ => return Err((path_str, INVALID_ARGUMENTS)),
                    }
                }
                "end" => {
                    has_end = true;
                    match v {
                        JsonValue::Number(n) => match n.parse::<u64>() {
                            Ok(u) if u >= 1 => end_val = Some(u),
                            _ => return Err((path_str, INVALID_ARGUMENTS)),
                        },
                        _ => return Err((path_str, INVALID_ARGUMENTS)),
                    }
                }
                "cursor" => match v.as_str() {
                    Some(raw) if ReadCursor::parse(raw).is_ok() => cursor = Some(raw.to_string()),
                    _ => return Err((path_str, INVALID_ARGUMENTS)),
                },
                _ => return Err((path_str, INVALID_ARGUMENTS)),
            }
        }
        if cursor.is_some() && (has_start || has_end) {
            return Err((path_str, INVALID_ARGUMENTS));
        }

        let p = match path_str {
            Some(p) => p,
            None => return Err((None, INVALID_ARGUMENTS)),
        };

        let _ = (has_start, has_end);
        Ok((p, start_val, end_val, cursor))
    }

    fn execute_code_read(
        &mut self,
        path: &str,
        start: Option<u64>,
        end: Option<u64>,
        cursor: Option<&str>,
        read_limit: usize,
    ) -> Result<(ReadView, String, String), ReadFailure> {
        if !self.state.selected().iter().any(|p| p == path) {
            return Err(ReadFailure::UserError(DENIED));
        }

        let snap_opt = match self.state.read(path) {
            Ok(snap) => snap,
            Err(_) => {
                return Err(ReadFailure::IntegrityError);
            }
        };

        let snap = match snap_opt {
            Some(s) => s,
            None => return Err(ReadFailure::UserError(FILE_NOT_FOUND)),
        };

        // The archive builder needs a fresh receipt to replace an existing ZIP.
        // Display bounded hex rows for binary archives, retaining the whole-file hash below.
        let read_page = if self.state.can_write(path) && !path.ends_with(".zip") {
            read_page_with_limit
        } else {
            read_input_page
        };
        let view = match read_page(&snap.bytes, start, end, cursor, read_limit) {
            Ok(v) => v,
            Err(ReadPageError::Code("STALE_READ")) => {
                return Err(ReadFailure::UserError("STALE_READ"));
            }
            Err(ReadPageError::Code(crate::tool_text::ENCODING_ERROR)) => {
                return Err(ReadFailure::UserError("INVALID_UTF8"));
            }
            Err(ReadPageError::StartAfterEnd(lines)) => {
                return Err(ReadFailure::StartAfterEnd(lines));
            }
            Err(_) => return Err(ReadFailure::UserError(INVALID_ARGUMENTS)),
        };

        let full_sha = snap.sha256;
        let rev = self.state.revision().to_string();

        Ok((view, full_sha, rev))
    }

    fn dispatch_code_search(&mut self, id: &str, args: &JsonValue) -> JsonValue {
        let (query, search_scope, paths_only) = match self.parse_search_args(args) {
            Ok(parsed) => parsed,
            Err(err_code) => return error_response(Some(id), err_code),
        };

        let matching_paths = match resolve_search_scope(&search_scope, self.state.selected()) {
            Ok(paths) => paths,
            Err(err_code) => return error_response(Some(id), err_code),
        };

        if paths_only {
            let mut text = String::new();
            let mut truncated = false;
            for path in matching_paths.iter().filter(|path| path.contains(&query)) {
                if text.len() + path.len() + 1 > 12_000 {
                    truncated = true;
                    break;
                }
                text.push_str(path);
                text.push('\n');
            }
            return ok_response(
                id,
                vec![
                    ("text".into(), JsonValue::String(text)),
                    ("truncated".into(), JsonValue::Bool(truncated)),
                    (
                        "revision".into(),
                        JsonValue::String(self.state.revision().to_string()),
                    ),
                ],
            );
        }

        let mut builder = match SearchBuilder::new(&query) {
            Ok(b) => b,
            Err(_) => return error_response(Some(id), INVALID_ARGUMENTS),
        };

        let mut skipped_non_utf8 = 0u64;
        let mut search_error = None;
        let exact_path = search_scope.strip_prefix("./").unwrap_or(&search_scope);
        if self
            .state
            .scan_selected(&matching_paths, |path, bytes| {
                match builder.push(path, bytes) {
                    Ok(stop) => stop,
                    Err(code) if code == crate::tool_text::ENCODING_ERROR && path != exact_path => {
                        skipped_non_utf8 += 1;
                        false
                    }
                    Err(code) => {
                        search_error = Some(if code == crate::tool_text::ENCODING_ERROR {
                            "INVALID_UTF8"
                        } else {
                            INVALID_ARGUMENTS
                        });
                        true
                    }
                }
            })
            .is_err()
        {
            self.gate.close();
            return error_response(Some(id), INTEGRITY_ERROR);
        }

        if let Some(code) = search_error {
            return error_response(Some(id), code);
        }
        let view = builder.finish();
        let rev = self.state.revision().to_string();

        let mut fields = vec![
            ("text".to_string(), JsonValue::String(view.text)),
            ("truncated".to_string(), JsonValue::Bool(view.truncated)),
            ("revision".to_string(), JsonValue::String(rev)),
        ];
        if skipped_non_utf8 > 0 {
            fields.push((
                "skipped_non_utf8".into(),
                JsonValue::Number(skipped_non_utf8.to_string()),
            ));
        }
        ok_response(id, fields)
    }

    fn parse_search_args(&self, args: &JsonValue) -> Result<(String, String, bool), &'static str> {
        let map = match args.as_object() {
            Some(m) => m,
            None => return Err(INVALID_ARGUMENTS),
        };

        let mut query_val: Option<String> = None;
        let mut path_val: Option<String> = None;
        let mut paths_only = false;

        for (k, v) in map {
            match k.as_str() {
                "query" => match v.as_str() {
                    Some(q) => {
                        let count = q.chars().count();
                        if !(1..=4000).contains(&count) {
                            return Err(INVALID_ARGUMENTS);
                        }
                        query_val = Some(q.to_string());
                    }
                    None => return Err(INVALID_ARGUMENTS),
                },
                "path" => match v.as_str() {
                    Some(p) => path_val = Some(p.to_string()),
                    None => return Err(INVALID_ARGUMENTS),
                },
                "paths_only" => paths_only = v.as_bool().ok_or(INVALID_ARGUMENTS)?,
                _ => return Err(INVALID_ARGUMENTS),
            }
        }

        let q = match query_val {
            Some(q) => q,
            None => return Err(INVALID_ARGUMENTS),
        };

        let p = path_val.unwrap_or_else(|| ".".to_string());
        Ok((q, p, paths_only))
    }

    fn dispatch_code_task(&mut self, id: &str, args: &JsonValue) -> JsonValue {
        let map = match args.as_object() {
            Some(m) => m,
            None => return error_response(Some(id), INVALID_ARGUMENTS),
        };

        let mut action_val: Option<&str> = None;
        let mut text_val: Option<&str> = None;
        let mut offset_val: Option<u64> = None;

        for (k, v) in map {
            match k.as_str() {
                "action" => match v.as_str() {
                    Some(s) => action_val = Some(s),
                    None => return error_response(Some(id), INVALID_ARGUMENTS),
                },
                "text" => match v.as_str() {
                    Some(s) => text_val = Some(s),
                    None => return error_response(Some(id), INVALID_ARGUMENTS),
                },
                "offset" => match v {
                    JsonValue::Number(n) => match n.parse::<u64>() {
                        Ok(u) => offset_val = Some(u),
                        Err(_) => return error_response(Some(id), INVALID_ARGUMENTS),
                    },
                    _ => return error_response(Some(id), INVALID_ARGUMENTS),
                },
                _ => return error_response(Some(id), INVALID_ARGUMENTS),
            }
        }

        let _ = offset_val;

        let action = match action_val {
            Some(a) => a,
            None => return error_response(Some(id), INVALID_ARGUMENTS),
        };

        match action {
            "status" => self.handle_task_status(id),
            "diff" => self.handle_task_diff(id),
            "finish" => self.handle_task_finish(id),
            "request_context" => self.handle_task_handoff(id, "needs_context", text_val),
            "blocked" => self.handle_task_handoff(id, "blocked", text_val),
            _ => error_response(Some(id), INVALID_ARGUMENTS),
        }
    }

    fn collect_diffs(&mut self) -> Result<Vec<DiffRow>, ()> {
        let mut diffs = Vec::new();
        for path in self.state.selected() {
            let orig_snap = match self.state.original(path) {
                Ok(snap) => snap,
                Err(_) => return Err(()),
            };
            let orig_sha = orig_snap.map(|s| s.sha256.as_str());

            let curr_sha_opt = match self.state.hashes().get(path) {
                Some(sha_opt) => sha_opt.as_deref(),
                None => return Err(()),
            };

            if let Some(act) = classify_change(orig_sha, curr_sha_opt) {
                diffs.push(DiffRow {
                    path: path.clone(),
                    action: act,
                    original: orig_sha.map(|s| s.to_string()),
                    current: curr_sha_opt.map(|s| s.to_string()),
                });
            }
        }
        Ok(diffs)
    }

    fn handle_task_status(&mut self, id: &str) -> JsonValue {
        let diffs = match self.collect_diffs() {
            Ok(d) => d,
            Err(()) => {
                self.gate.close();
                return error_response(Some(id), INTEGRITY_ERROR);
            }
        };

        let changed_files: Vec<JsonValue> = diffs
            .into_iter()
            .map(|d| JsonValue::String(d.path))
            .collect();

        let fresh_reads_fields: Vec<(String, JsonValue)> = self
            .fresh_reads
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect();

        let fields = vec![
            (
                "revision".to_string(),
                JsonValue::String(self.state.revision().to_string()),
            ),
            (
                "fresh_reads".to_string(),
                JsonValue::Object(fresh_reads_fields),
            ),
            ("changed_files".to_string(), JsonValue::Array(changed_files)),
            (
                "tool_calls_used".to_string(),
                JsonValue::Number(self.gate.used().to_string()),
            ),
        ];

        ok_response(id, fields)
    }

    fn handle_task_diff(&mut self, id: &str) -> JsonValue {
        let diffs = match self.collect_diffs() {
            Ok(d) => d,
            Err(()) => {
                self.gate.close();
                return error_response(Some(id), INTEGRITY_ERROR);
            }
        };

        let (text_summary, truncated) = format_diff_summary(&diffs);

        let diff_rows: Vec<JsonValue> = diffs
            .into_iter()
            .map(|d| {
                JsonValue::Object(vec![
                    ("path".to_string(), JsonValue::String(d.path)),
                    (
                        "action".to_string(),
                        JsonValue::String(d.action.as_str().to_string()),
                    ),
                    (
                        "original".to_string(),
                        match d.original {
                            Some(sha) => JsonValue::String(sha),
                            None => JsonValue::Null,
                        },
                    ),
                    (
                        "current".to_string(),
                        match d.current {
                            Some(sha) => JsonValue::String(sha),
                            None => JsonValue::Null,
                        },
                    ),
                ])
            })
            .collect();

        let fields = vec![
            ("diffs".to_string(), JsonValue::Array(diff_rows)),
            ("text".to_string(), JsonValue::String(text_summary)),
            ("truncated".to_string(), JsonValue::Bool(truncated)),
            (
                "revision".to_string(),
                JsonValue::String(self.state.revision().to_string()),
            ),
        ];

        ok_response(id, fields)
    }

    fn handle_task_finish(&mut self, id: &str) -> JsonValue {
        self.gate.close();

        let fields = vec![
            (
                "status".to_string(),
                JsonValue::String("unverified".to_string()),
            ),
            (
                "acceptance".to_string(),
                JsonValue::String("unverified".to_string()),
            ),
            (
                "revision".to_string(),
                JsonValue::String(self.state.revision().to_string()),
            ),
        ];

        ok_response(id, fields)
    }

    fn handle_task_handoff(
        &mut self,
        id: &str,
        status_name: &str,
        text_val: Option<&str>,
    ) -> JsonValue {
        let text = match text_val {
            Some(t) => t,
            None => return error_response(Some(id), INVALID_ARGUMENTS),
        };

        if text.is_empty() || text.chars().count() > MAX_HANDOFF_TEXT_CHARS {
            return error_response(Some(id), INVALID_ARGUMENTS);
        }

        self.gate.close();

        let fields = vec![
            (
                "status".to_string(),
                JsonValue::String(status_name.to_string()),
            ),
            ("text".to_string(), JsonValue::String(text.to_string())),
            (
                "revision".to_string(),
                JsonValue::String(self.state.revision().to_string()),
            ),
        ];

        ok_response(id, fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_classify_change_logic() {
        assert_eq!(classify_change(None, Some("abc")), Some(DiffAction::Create));
        assert_eq!(
            classify_change(Some("abc"), Some("def")),
            Some(DiffAction::Replace)
        );
        assert_eq!(classify_change(Some("abc"), None), Some(DiffAction::Delete));
        assert_eq!(classify_change(Some("abc"), Some("abc")), None);
        assert_eq!(classify_change(None, None), None);
    }

    #[test]
    fn test_format_diff_summary_basic() {
        let diffs = vec![
            DiffRow {
                path: "src/foo.rs".to_string(),
                action: DiffAction::Create,
                original: None,
                current: Some("123".to_string()),
            },
            DiffRow {
                path: "src/bar.rs".to_string(),
                action: DiffAction::Replace,
                original: Some("456".to_string()),
                current: Some("789".to_string()),
            },
        ];

        let (text, truncated) = format_diff_summary(&diffs);
        assert!(!truncated);
        assert_eq!(text, "create: src/foo.rs\nreplace: src/bar.rs");
    }

    #[test]
    fn test_format_diff_summary_truncation() {
        let mut diffs = Vec::new();
        for i in 0..1000 {
            diffs.push(DiffRow {
                path: format!("very/long/path/to/some/nested/file_{}.rs", i),
                action: DiffAction::Replace,
                original: Some("aaa".to_string()),
                current: Some("bbb".to_string()),
            });
        }
        let (text, truncated) = format_diff_summary(&diffs);
        assert!(truncated);
        assert!(text.chars().count() <= MAX_DIFF_SUMMARY_CHARS);
    }
}

#[cfg(test)]
mod search_scope_compatibility_tests {
    use super::resolve_search_scope;
    fn selected() -> Vec<String> {
        vec![
            "rules/current.md".into(),
            "rules2/other.md".into(),
            "src/x.py".into(),
        ]
    }
    #[test]
    fn common_directory_spellings_keep_exact_selection() {
        for scope in ["rules", "rules/", "./rules", "./rules/"] {
            assert_eq!(
                resolve_search_scope(scope, &selected()).unwrap(),
                vec!["rules/current.md"]
            );
        }
        for scope in [".", "./"] {
            assert_eq!(
                resolve_search_scope(scope, &selected()).unwrap(),
                selected()
            );
        }
    }
    #[test]
    fn no_traversal_absolute_empty_or_repeated_separators() {
        for scope in [
            "",
            "/",
            "/rules/",
            "../rules/",
            "rules/../",
            "rules//",
            "././rules",
            "missing/",
            "rules/current.md/",
        ] {
            assert!(resolve_search_scope(scope, &selected()).is_err(), "{scope}");
        }
    }
    #[test]
    fn files_still_require_exact_names() {
        assert_eq!(
            resolve_search_scope("./rules/current.md", &selected()).unwrap(),
            vec!["rules/current.md"]
        );
        assert!(resolve_search_scope("rules/current", &selected()).is_err());
    }

    #[test]
    fn route_directories_only_match_their_selected_descendants() {
        let files = [
            "app/[lang]/page.tsx",
            "app/[lang]/docs/[...slug]/page.tsx",
            "app/[language]/page.tsx",
            "app/static/page.tsx",
            "Inputs/app/[[...rest]]/page.tsx",
        ]
        .map(String::from);
        for scope in ["app/[lang]", "app/[lang]/", "./app/[lang]/"] {
            assert_eq!(resolve_search_scope(scope, &files).unwrap(), files[..2]);
        }
        for (scope, index) in [
            ("app/[lang]/docs/[...slug]", 1),
            ("Inputs/app/[[...rest]]/", 4),
        ] {
            assert_eq!(
                resolve_search_scope(scope, &files).unwrap(),
                files[index..=index]
            );
        }
        for scope in [
            "app/[l*]/",
            "app/[lang]/../",
            "app/[missing]",
            "docs/[lang]/",
            "app/[lang]/page.tsx/",
        ] {
            assert_eq!(resolve_search_scope(scope, &files), Err(super::DENIED));
        }
    }
}
