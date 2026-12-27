// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::artifacts::Package;
use crate::checks;
use crate::command_spec::CommandPaths;
use crate::json::JsonValue;
use crate::model_client::Deadline;
use crate::sealed::PolicyRow;
use crate::session::Session;
use crate::tool_protocol::{error_response, error_response_with_message, ok_response};
use crate::workspace::Prepared;

pub const COMMAND_DENIED: &str = "COMMAND_DENIED";
pub const UNSUPPORTED_COMMAND_CAPABILITY: &str = "UNSUPPORTED_COMMAND_CAPABILITY";
pub const INVALID_ARGUMENTS: &str = "INVALID_ARGUMENTS";
pub const INTEGRITY_ERROR: &str = "INTEGRITY_ERROR";
pub const CANCELLED: &str = "CANCELLED";
pub const BUDGET_EXHAUSTED: &str = "BUDGET_EXHAUSTED";
pub const SESSION_TERMINAL: &str = "SESSION_TERMINAL";

const CLEANUP_MARGIN_SECS: u64 = 2;

pub(crate) struct VerifiedNativeSnapshot {
    capture: crate::artifact_capture::Capture,
    receipts: Vec<checks::CheckReceipt>,
    source: (std::path::PathBuf, u64, u64),
    workspace: (std::path::PathBuf, u64, u64),
    contract_digest: String,
    operator_sha256: String,
    execution_profile_digest: String,
}

#[cfg(all(test, unix))]
#[path = "verified_snapshot_tests.rs"]
mod verified_snapshot_tests;

impl VerifiedNativeSnapshot {
    fn seal(
        prepared: &Prepared,
        capture: crate::artifact_capture::Capture,
        receipts: Vec<checks::CheckReceipt>,
        execution_profile_digest: String,
    ) -> Result<Self, String> {
        let authority = prepared.authority();
        let proof = Self {
            capture,
            receipts,
            source: Self::identity(&prepared.state.source),
            workspace: Self::identity(&prepared.workspace),
            contract_digest: authority.digest.clone(),
            operator_sha256: authority.operator_sha256.clone(),
            execution_profile_digest,
        };
        proof.receipts_for(prepared)?;
        Ok(proof)
    }

    fn identity(root: &crate::native_fs::Root) -> (std::path::PathBuf, u64, u64) {
        (root.path.clone(), root.dev, root.inode)
    }

    pub(crate) fn receipts_for(
        &self,
        prepared: &Prepared,
    ) -> Result<Vec<checks::CheckReceipt>, String> {
        prepared.verify()?;
        let authority = prepared.authority();
        if !prepared.is_ready()
            || self.source != Self::identity(&prepared.state.source)
            || self.workspace != Self::identity(&prepared.workspace)
            || self.contract_digest != authority.digest
            || self.operator_sha256 != authority.operator_sha256
            || self.execution_profile_digest.len() != 64
            || crate::artifact_capture::capture(prepared)? != self.capture
            || self.receipts.is_empty()
            || self.receipts.len() != authority.draft.checks.len()
        {
            return Err("verified native snapshot no longer matches producer".to_string());
        }
        let mut seen = std::collections::BTreeSet::new();
        for (id, receipt) in authority.draft.checks.iter().zip(&self.receipts) {
            if receipt.id() != id || !seen.insert(receipt.id()) {
                return Err("verified native snapshot check selection mismatch".to_string());
            }
            receipt.verify_native_acceptance(prepared, &self.capture.revision)?;
        }
        Ok(self.receipts.clone())
    }

    pub(crate) fn execution_profile_digest(&self) -> &str {
        &self.execution_profile_digest
    }
}

pub struct Tools<'supervisor, 'roots> {
    prepared: Prepared,
    session: Session,
    deadline: Deadline,
    request_deadline: Deadline,
    poisoned: bool,
    native: Option<NativeBackend<'supervisor, 'roots>>,
    verified_native: Option<VerifiedNativeSnapshot>,
    ui: crate::ui_guard::UiTools,
}

impl<'supervisor, 'roots> Tools<'supervisor, 'roots> {
    pub fn open(prepared: Prepared, session_private: &Path) -> Result<Self, String> {
        if !prepared.is_ready() {
            return Err("workspace is not ready".to_string());
        }
        prepared.verify()?;

        let authority = prepared.authority();
        let seconds = authority.draft.budgets.seconds;
        let deadline =
            Deadline::after_secs(seconds).ok_or_else(|| "deadline overflow".to_string())?;

        let mut session = Session::open(
            prepared.workspace(),
            prepared.sealed(),
            prepared.policy(),
            session_private,
        )?;

        // The standalone worker checks a private workspace. Check new
        // outputs with the same mode that the CLI will publish.
        if cfg!(all(unix, feature = "standalone-client")) {
            session.new_file_mode = crate::candidate_delivery::NEW_OUTPUT_MODE;
        }
        Ok(Tools {
            prepared,
            session,
            deadline,
            request_deadline: Deadline::Unlimited,
            poisoned: false,
            native: None,
            verified_native: None,
            ui: crate::ui_guard::UiTools::new(),
        })
    }

    pub fn attach_ui(
        &mut self,
        kind: crate::ui_guard::UiKind,
        grant: crate::ui_guard::OperatorGrant,
        adapter: Box<dyn crate::ui_guard::Adapter>,
    ) -> Result<(), String> {
        if self.used() != 0 || self.is_terminal() || std::time::Instant::now() >= self.deadline {
            return Err("cannot attach ui to active or terminal session".to_string());
        }
        self.prepared.verify()?;
        self.ui
            .attach(kind, grant, adapter)
            .map_err(|e| e.to_string())
    }

    pub fn ui_enabled(&self, kind: crate::ui_guard::UiKind) -> bool {
        self.ui.enabled(kind)
    }

    pub(crate) fn has_fresh_read(&self, path: &str) -> bool {
        self.session.fresh_reads.get(path).is_some_and(|hash| {
            self.session
                .state
                .hashes()
                .get(path)
                .is_some_and(|current| current.as_ref() == Some(hash))
        })
    }

    pub fn used(&self) -> u64 {
        self.session.gate.used()
    }

    pub(crate) fn candidate_receipt(&self, expected: &str) -> Result<JsonValue, String> {
        let (revision, snapshot, directories) =
            checks::workspace_revision_snapshot(&self.prepared)?;
        if revision != expected {
            return Err(INTEGRITY_ERROR.into());
        }
        let mut files = snapshot.baseline;
        for rule in snapshot.project_rules {
            files.insert(rule.source, Some(rule.sha256));
        }
        // Bind modes to the same content hashes as the verified revision.
        // Keep the legacy files map readable by older Python clients.
        let mut modes = Vec::new();
        for (name, hash) in &files {
            let Some(hash) = hash else { continue };
            let file = self
                .prepared
                .workspace
                .read(name, crate::candidate_delivery::MAX_FILE as usize)?
                .filter(|file| file.sha256 == *hash)
                .ok_or(INTEGRITY_ERROR)?;
            modes.push((name.clone(), JsonValue::Number(file.mode.to_string())));
        }
        Ok(JsonValue::Object(vec![
            ("receipt_version".into(), JsonValue::Number("2".into())),
            ("modes".into(), JsonValue::Object(modes)),
            ("revision".into(), JsonValue::String(revision)),
            (
                "files".into(),
                JsonValue::Object(
                    files
                        .into_iter()
                        .filter_map(|(path, hash)| hash.map(|hash| (path, JsonValue::String(hash))))
                        .collect(),
                ),
            ),
            (
                "directories".into(),
                JsonValue::Array(directories.into_iter().map(JsonValue::String).collect()),
            ),
        ]))
    }

    pub fn is_terminal(&self) -> bool {
        self.poisoned || self.session.is_terminal() || self.native_quarantined()
    }

    pub fn deadline(&self) -> Deadline {
        self.deadline
    }

    // Each request can shorten execution, but cannot extend the sealed session budget.
    pub(crate) fn set_request_deadline(&mut self, deadline: Deadline) {
        self.request_deadline = deadline;
    }

    fn execution_deadline(&self) -> Deadline {
        self.deadline.min(self.request_deadline)
    }

    pub fn prepared(&self) -> &Prepared {
        &self.prepared
    }

    pub fn into_prepared(self) -> Result<Prepared, String> {
        if self.poisoned || self.session.state.is_poisoned() {
            return Err("session is poisoned by integrity error".to_string());
        }
        if self.is_terminal() {
            return Err("session is terminal".to_string());
        }
        self.prepared.verify()?;
        Ok(self.prepared)
    }

    pub(crate) fn into_native_delivery(
        mut self,
    ) -> Result<(Prepared, Option<VerifiedNativeSnapshot>), String> {
        let proof = self
            .verified_native
            .take()
            .filter(|proof| proof.receipts_for(&self.prepared).is_ok());
        Ok((self.into_prepared()?, proof))
    }

    pub fn package(&mut self) -> Result<Package, String> {
        if self.is_terminal() || self.session.state.is_poisoned() {
            return Err("session is terminal or poisoned".to_string());
        }
        if Instant::now() >= self.execution_deadline() {
            self.session.gate.close();
            return Err("deadline expired".to_string());
        }
        let pkg = match Package::collect(&self.prepared) {
            Ok(p) => p,
            Err(e) => {
                self.poisoned = true;
                self.session.gate.close();
                return Err(e);
            }
        };
        self.session.gate.close();
        Ok(pkg)
    }

    pub fn dispatch(&mut self, line: &str, cancel: &AtomicBool) -> JsonValue {
        self.dispatch_with_read_limit(line, cancel, crate::tool_text::MAX_CHAR_CAP)
    }

    pub(crate) fn dispatch_with_read_limit(
        &mut self,
        line: &str,
        cancel: &AtomicBool,
        read_limit: usize,
    ) -> JsonValue {
        if self.poisoned || self.session.state.is_poisoned() || self.native_quarantined() {
            self.poisoned = true;
            self.session.gate.close();
        }

        let is_cancel = cancel.load(Ordering::Relaxed);
        let is_expired = Instant::now() >= self.execution_deadline();
        let is_blocked = is_cancel || is_expired || self.is_terminal();

        let parsed_tool = crate::json::parse(line).ok().and_then(|v| {
            v.get("tool")
                .and_then(JsonValue::as_str)
                .map(str::to_string)
        });
        if !matches!(
            parsed_tool.as_deref(),
            Some(
                "code_task"
                    | "code_read"
                    | "code_search"
                    | "code_knowledge"
                    | "code_tools"
                    | "code_compute"
            )
        ) {
            self.verified_native = None;
        }
        let is_core = match crate::json::parse(line) {
            Ok(JsonValue::Object(map)) => map.iter().any(|(k, v)| {
                k == "tool"
                    && matches!(
                        v,
                        JsonValue::String(s)
                            if matches!(
                                s.as_str(),
                                "code_task" | "code_read" | "code_search" | "code_change" | "code_write" | "code_compute"
                            )
                    )
            }),
            _ => false,
        };

        if !is_blocked
            && !self.prepared.authority().draft.checks.is_empty()
            && is_task_finish_call(line)
        {
            let req = match self.session.gate.enter(line) {
                Ok(r) => r,
                Err(resp) => return resp,
            };
            return error_response_with_message(
                Some(&req.id),
                INVALID_ARGUMENTS,
                Some(
                    "Checks are required for this contract; fix any failures and call code_verify with complete:true instead of code_task.finish. Use action:\"request_context\" or action:\"blocked\" only if you cannot proceed.",
                ),
            );
        }

        if is_core && !is_blocked {
            let resp = self.session.dispatch_with_read_limit(line, read_limit);
            if self.session.state.is_poisoned() {
                self.poisoned = true;
            }
            return resp;
        }

        let req = match self.session.gate.enter(line) {
            Ok(r) => r,
            Err(resp) => return resp,
        };

        if is_cancel {
            self.session.gate.close();
            return error_response(Some(&req.id), CANCELLED);
        }
        if is_expired {
            self.session.gate.close();
            return error_response(Some(&req.id), BUDGET_EXHAUSTED);
        }
        if self.poisoned || self.session.state.is_poisoned() {
            self.session.gate.close();
            return error_response(Some(&req.id), INTEGRITY_ERROR);
        }
        if self.is_terminal() {
            return error_response(Some(&req.id), SESSION_TERMINAL);
        }

        if self.session.state.refresh().is_err() {
            self.session.gate.close();
            self.poisoned = true;
            return error_response(Some(&req.id), INTEGRITY_ERROR);
        }

        self.session
            .fresh_reads
            .retain(|path, hash| match self.session.state.hashes().get(path) {
                Some(Some(curr_hash)) => curr_hash == hash,
                _ => false,
            });

        let resp = match req.tool.as_str() {
            "code_run" => self.dispatch_code_run(&req.id, &req.arguments, cancel),
            "code_verify" => self.dispatch_code_verify(&req.id, &req.arguments, cancel),
            "code_knowledge" => crate::model_guidance::dispatch(&req.id, &req.arguments),
            "code_tools" => {
                let draft = &self.prepared().authority().draft;
                let run = !draft.commands.is_empty()
                    && !crate::model_interface::duplicate_run(draft, self.prepared().policy());
                let names = crate::model_economy::catalog_names(
                    self.ui_enabled(crate::ui_guard::UiKind::Browser),
                    self.ui_enabled(crate::ui_guard::UiKind::Computer),
                    run,
                );
                crate::model_economy::load(&req.id, &req.arguments, &names)
            }
            "code_browser" => self.dispatch_ui(
                &req.id,
                crate::ui_guard::UiKind::Browser,
                &req.arguments,
                cancel,
            ),
            "code_computer" => self.dispatch_ui(
                &req.id,
                crate::ui_guard::UiKind::Computer,
                &req.arguments,
                cancel,
            ),
            "code_ui" => error_response(Some(&req.id), crate::session::TOOL_UNAVAILABLE),
            _ => error_response(Some(&req.id), crate::session::TOOL_UNAVAILABLE),
        };
        if resp.get("ok").and_then(|v| v.as_bool()) == Some(false)
            && matches!(
                resp.get("code").and_then(|v| v.as_str()),
                Some(CANCELLED | BUDGET_EXHAUSTED)
            )
        {
            self.session.gate.close();
        }
        resp
    }

    fn dispatch_code_run(&mut self, id: &str, args: &JsonValue, cancel: &AtomicBool) -> JsonValue {
        self.dispatch_code_run_with(id, args, cancel, crate::command::execute_until)
    }

    fn dispatch_code_run_with(
        &mut self,
        id: &str,
        args: &JsonValue,
        cancel: &AtomicBool,
        execute: impl FnOnce(
            &PolicyRow,
            &CommandPaths,
            &AtomicBool,
            Deadline,
        ) -> Result<crate::command::CommandReceipt, String>,
    ) -> JsonValue {
        let cmd_id = match self.parse_run_args(args) {
            Ok(cid) => cid,
            Err(code) => return error_response(Some(id), code),
        };

        let authority = self.prepared.authority();
        if !authority.draft.commands.iter().any(|c| c == &cmd_id) {
            return error_response(Some(id), COMMAND_DENIED);
        }

        let policy_row = match self
            .prepared
            .policy()
            .commands
            .iter()
            .find(|row| row.id == cmd_id)
        {
            Some(r) => r,
            None => return error_response(Some(id), COMMAND_DENIED),
        };

        if self
            .native
            .as_ref()
            .is_some_and(|b| is_native_argv(&policy_row.argv, b.profile.schema_version))
        {
            return self.dispatch_native_code_run(id, &cmd_id, cancel);
        }
        let effective_argv = match validate_and_normalize_argv(&policy_row.argv) {
            Ok(argv) => argv,
            Err(_) => return error_response(Some(id), UNSUPPORTED_COMMAND_CAPABILITY),
        };

        let work_deadline = match crate::execution_budget::before_cleanup(
            self.execution_deadline(),
            Duration::from_secs(CLEANUP_MARGIN_SECS),
        ) {
            Some(deadline) => deadline,
            None => {
                self.session.gate.close();
                return error_response(Some(id), BUDGET_EXHAUSTED);
            }
        };

        if cancel.load(Ordering::Relaxed) {
            return error_response(Some(id), CANCELLED);
        }

        // workspace_revision opens with the same prepared.verify internally;
        // a separate outer verify in the same window is a literal duplicate.
        let initial_rev = match checks::workspace_revision(&self.prepared) {
            Ok(r) => r,
            Err(_) => {
                self.session.gate.close();
                self.poisoned = true;
                return error_response(Some(id), INTEGRITY_ERROR);
            }
        };

        let execution_row = PolicyRow {
            id: policy_row.id.clone(),
            argv: effective_argv,
            cwd: policy_row.cwd.clone(),
            timeout: policy_row.timeout,
        };

        let command_paths = CommandPaths {
            workspace: std::path::PathBuf::from(self.prepared.workspace()),
            scratch: std::path::PathBuf::from(self.prepared.scratch()),
            extra_read: Vec::new(),
        };

        let exec_res = execute(&execution_row, &command_paths, cancel, work_deadline);

        // workspace_revision opens with the same prepared.verify internally;
        // a separate outer verify in the same window is a literal duplicate.
        let post_rev = checks::workspace_revision(&self.prepared);
        let integrity_ok = match &post_rev {
            Ok(r) => r == &initial_rev,
            Err(_) => false,
        };

        if !integrity_ok {
            self.session.gate.close();
            self.poisoned = true;
            return error_response(Some(id), INTEGRITY_ERROR);
        }

        if cancel.load(Ordering::Relaxed) {
            return error_response(Some(id), CANCELLED);
        }
        if Instant::now() >= self.execution_deadline() {
            self.session.gate.close();
            return error_response(Some(id), BUDGET_EXHAUSTED);
        }

        let receipt = match exec_res {
            Ok(rc) => rc,
            Err(error) if error == CANCELLED || error == BUDGET_EXHAUSTED => {
                self.session.gate.close();
                return error_response(Some(id), &error);
            }
            Err(_) => {
                return error_response(Some(id), crate::command::COMMAND_FAILED);
            }
        };

        let failed = receipt.exit_code != Some(0) || receipt.timed_out;

        let exit_code_val = match receipt.exit_code {
            Some(c) => JsonValue::Number(c.to_string()),
            None => JsonValue::Null,
        };

        let command_val = JsonValue::Object(vec![
            ("exit_code".to_string(), exit_code_val),
            ("timed_out".to_string(), JsonValue::Bool(receipt.timed_out)),
            (
                "wall_seconds".to_string(),
                JsonValue::Number(receipt.wall_seconds.to_string()),
            ),
            ("stdout".to_string(), JsonValue::String(receipt.stdout)),
            ("stderr".to_string(), JsonValue::String(receipt.stderr)),
            (
                "output_truncated".to_string(),
                JsonValue::Bool(receipt.output_truncated),
            ),
        ]);

        let fields = vec![
            ("command".to_string(), command_val),
            ("revision".to_string(), JsonValue::String(initial_rev)),
            (
                "capability".to_string(),
                JsonValue::String(crate::checks::LOCAL_CHECK_CAPABILITY.to_string()),
            ),
        ];

        if failed {
            let mut resp = error_response(Some(id), crate::command::COMMAND_FAILED);
            if let JsonValue::Object(ref mut obj) = resp {
                obj.extend(fields);
            }
            resp
        } else {
            ok_response(id, fields)
        }
    }

    fn parse_run_args(&self, args: &JsonValue) -> Result<String, &'static str> {
        let map = match args.as_object() {
            Some(m) => m,
            None => return Err(INVALID_ARGUMENTS),
        };

        let mut id_val: Option<String> = None;
        for (k, v) in map {
            if k == "id" {
                match v.as_str() {
                    Some(s) => id_val = Some(s.to_string()),
                    None => return Err(INVALID_ARGUMENTS),
                }
            } else {
                return Err(INVALID_ARGUMENTS);
            }
        }

        id_val.ok_or(INVALID_ARGUMENTS)
    }

    fn dispatch_code_verify(
        &mut self,
        id: &str,
        args: &JsonValue,
        cancel: &AtomicBool,
    ) -> JsonValue {
        if crate::model_completion::verify_arguments(args).is_err() {
            return error_response(Some(id), INVALID_ARGUMENTS);
        }

        let authority = self.prepared.authority();
        let selected_checks = authority.draft.checks.clone();
        if selected_checks.is_empty() {
            return error_response(Some(id), COMMAND_DENIED);
        }

        for check_id in &selected_checks {
            if !self
                .prepared
                .policy()
                .checks
                .iter()
                .any(|r| r.id == *check_id)
            {
                return error_response(Some(id), COMMAND_DENIED);
            }
        }

        let native_checks = self.native.as_ref().is_some_and(|backend| {
            selected_checks.iter().all(|check_id| {
                self.prepared
                    .policy()
                    .checks
                    .iter()
                    .find(|row| row.id == *check_id)
                    .is_some_and(|row| is_native_argv(&row.argv, backend.profile.schema_version))
            })
        });
        let work_deadline = match crate::execution_budget::before_cleanup(
            self.execution_deadline(),
            Duration::from_secs(CLEANUP_MARGIN_SECS),
        ) {
            Some(deadline) => deadline,
            None => {
                self.session.gate.close();
                return error_response(Some(id), BUDGET_EXHAUSTED);
            }
        };

        if cancel.load(Ordering::Relaxed) {
            return error_response(Some(id), CANCELLED);
        }

        // workspace_revision opens with the same prepared.verify internally;
        // a separate outer verify in the same window is a literal duplicate.
        let initial_rev = match checks::workspace_revision(&self.prepared) {
            Ok(r) => r,
            Err(_) => {
                self.session.gate.close();
                self.poisoned = true;
                return error_response(Some(id), INTEGRITY_ERROR);
            }
        };

        let native_capture = if self.native.is_some()
            && args.get("complete") == Some(&JsonValue::Bool(true))
        {
            match crate::artifact_capture::capture_with_expected(&self.prepared, Some(&initial_rev))
            {
                Ok(capture) => Some(capture),
                Err(_) => {
                    self.session.gate.close();
                    self.poisoned = true;
                    return error_response(Some(id), INTEGRITY_ERROR);
                }
            }
        } else {
            None
        };
        let mut receipts = Vec::new();
        let mut typed_receipts = Vec::new();
        for check_id in &selected_checks {
            if cancel.load(Ordering::Relaxed) {
                return error_response(Some(id), CANCELLED);
            }
            if Instant::now() >= self.execution_deadline() {
                self.session.gate.close();
                return error_response(Some(id), BUDGET_EXHAUSTED);
            }

            let result = if native_checks {
                crate::execution_budget::run(cancel, work_deadline, |bounded_cancel| {
                    self.run_selected_check(
                        check_id,
                        bounded_cancel,
                        work_deadline,
                        Some(&initial_rev),
                    )
                })
            } else {
                self.run_selected_check(check_id, cancel, work_deadline, Some(&initial_rev))
            };
            if cancel.load(Ordering::Relaxed) {
                self.session.gate.close();
                return error_response(Some(id), CANCELLED);
            }
            if Instant::now() >= work_deadline {
                self.session.gate.close();
                return error_response(Some(id), BUDGET_EXHAUSTED);
            }
            match result {
                Ok(rc) => {
                    receipts.push(rc.to_json_value());
                    typed_receipts.push(rc);
                }
                Err(err) => {
                    if err == CANCELLED || err == BUDGET_EXHAUSTED {
                        self.session.gate.close();
                        return error_response(Some(id), &err);
                    } else if err == checks::CHECK_MUTATED_WORKSPACE {
                        self.session.gate.close();
                        self.poisoned = true;
                        return error_response(Some(id), INTEGRITY_ERROR);
                    } else if err == checks::CHECK_BACKEND_FAILED
                        || err == checks::CHECK_EXECUTABLE_MISSING
                    {
                        self.session.gate.close();
                        return error_response(Some(id), &err);
                    } else if err == checks::UNSUPPORTED_CHECK_CAPABILITY {
                        return error_response(Some(id), UNSUPPORTED_COMMAND_CAPABILITY);
                    } else if err == checks::CHECK_DENIED {
                        return error_response(Some(id), COMMAND_DENIED);
                    } else {
                        self.session.gate.close();
                        self.poisoned = true;
                        return error_response(Some(id), INTEGRITY_ERROR);
                    }
                }
            }
        }

        // workspace_revision opens with the same prepared.verify internally;
        // a separate outer verify in the same window is a literal duplicate.
        let post_rev = checks::workspace_revision(&self.prepared);
        let integrity_ok = match &post_rev {
            Ok(r) => r == &initial_rev,
            Err(_) => false,
        };

        if !integrity_ok {
            self.session.gate.close();
            self.poisoned = true;
            return error_response(Some(id), INTEGRITY_ERROR);
        }

        if cancel.load(Ordering::Relaxed) {
            return error_response(Some(id), CANCELLED);
        }
        if Instant::now() >= self.execution_deadline() {
            self.session.gate.close();
            return error_response(Some(id), BUDGET_EXHAUSTED);
        }

        if let Some(capture) = native_capture
            && typed_receipts.iter().all(checks::CheckReceipt::passed)
        {
            let digest = self.native.as_ref().unwrap().profile.verification_digest();
            let proof =
                VerifiedNativeSnapshot::seal(&self.prepared, capture, typed_receipts, digest);
            match proof {
                Ok(proof) => self.verified_native = Some(proof),
                Err(_) => {
                    self.session.gate.close();
                    self.poisoned = true;
                    return error_response(Some(id), INTEGRITY_ERROR);
                }
            }
        }
        let fields = vec![
            ("checks".to_string(), JsonValue::Array(receipts)),
            ("revision".to_string(), JsonValue::String(initial_rev)),
            (
                "capability".to_string(),
                JsonValue::String(self.native_capability().to_string()),
            ),
        ];

        ok_response(id, fields)
    }
}

fn is_task_finish_call(line: &str) -> bool {
    let Ok(JsonValue::Object(map)) = crate::json::parse(line) else {
        return false;
    };
    let is_code_task = map
        .iter()
        .any(|(k, v)| k == "tool" && v.as_str() == Some("code_task"));
    if !is_code_task {
        return false;
    }
    map.iter().any(|(k, v)| {
        k == "arguments" && v.get("action").and_then(JsonValue::as_str) == Some("finish")
    })
}

struct NativeBackend<'supervisor, 'roots> {
    supervisor: &'supervisor mut crate::oci_probe::NativeCommandSupervisor<'roots>,
    profile: NativeProfile,
    counter: u64,
}

impl<'supervisor, 'roots> NativeBackend<'supervisor, 'roots> {
    fn reserve_native_nonce(&mut self, contract_digest: &str) -> Result<String, String> {
        let next_counter = match self.counter.checked_add(1) {
            Some(c) => c,
            None => return Err("counter overflow".to_string()),
        };
        self.counter = next_counter;
        let mut seed_input = String::new();
        seed_input.push_str(&self.profile.nonce_seed);
        seed_input.push(':');
        seed_input.push_str(contract_digest);
        seed_input.push(':');
        seed_input.push_str(&self.counter.to_string());
        let full_hash = crate::sha256::hex(seed_input.as_bytes());
        let mut nonce = String::new();
        for (i, c) in full_hash.chars().enumerate() {
            if i >= 32 {
                break;
            }
            nonce.push(c);
        }
        Ok(nonce)
    }
}

mod argv;
use argv::is_native_argv;
use argv::validate_and_normalize_argv;

mod profile;
pub(crate) use profile::NativeProfile;

mod native;

mod protected;
pub(crate) use protected::ProtectedNativeChecks;

#[cfg(all(test, unix))]
mod request_deadline_tests;

#[cfg(test)]
mod task_finish_guard_tests {
    use super::*;
    use crate::{envelope, json, sealed};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn open_tools() -> (std::path::PathBuf, Tools<'static, 'static>) {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "sky-finish-guard-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join("value.py"), b"value = 0\n").unwrap();
        let draft_json = r#"{
            "schema_version":2,"task_id":"finish-guard","goal":"Set value to 7.",
            "inputs":["value.py"],"scope":{"write":["value.py"]},"commands":[],"checks":["qa"],
            "context":{"summary":"Offline finish guard test."},
            "requirements":[{"source":"user","text":"Set value to 7.","checks":["qa"]}],
            "budgets":{"model_calls":8,"tool_calls":16,"seconds":120,"context_chars":128000}
        }"#;
        let policy_json = r#"{
            "read":["value.py"],"write":["value.py"],
            "commands":[],
            "checks":[{"id":"qa","argv":["python3","-I","-B","-c","pass"],"cwd":".","timeout":40}],
            "budgets":{"model_calls":8,"tool_calls":16,"seconds":120,"context_chars":128000}
        }"#;
        let draft = sealed::parse_draft(draft_json).unwrap();
        let policy = sealed::parse_policy(policy_json).unwrap();
        let contract = json::stringify(&envelope::seal(&project, &draft, &policy).unwrap());
        let prepared = Prepared::open(&project, &contract, &policy, &root.join("run")).unwrap();
        let tools = Tools::open(prepared, &root.join("session")).unwrap();
        (root, tools)
    }

    #[test]
    fn task_finish_is_rejected_without_closing_session_when_checks_are_required() {
        let (root, mut tools) = open_tools();
        let cancel = AtomicBool::new(false);
        let resp = tools.dispatch(
            r#"{"id":"c1","tool":"code_task","arguments":{"action":"finish","text":"done"}}"#,
            &cancel,
        );
        assert_eq!(resp.get("ok"), Some(&JsonValue::Bool(false)));
        assert_eq!(
            resp.get("code").and_then(JsonValue::as_str),
            Some(INVALID_ARGUMENTS)
        );
        assert!(
            !tools.is_terminal(),
            "refusing premature code_task.finish must keep the worker session open"
        );
        let status = tools.dispatch(
            r#"{"id":"c2","tool":"code_task","arguments":{"action":"status","text":"check"}}"#,
            &cancel,
        );
        assert_eq!(status.get("ok"), Some(&JsonValue::Bool(true)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn explicit_handoff_actions_still_close_the_session() {
        for (action, expected_status) in
            [("request_context", "needs_context"), ("blocked", "blocked")]
        {
            let (root, mut tools) = open_tools();
            let cancel = AtomicBool::new(false);
            let req = format!(
                r#"{{"id":"c1","tool":"code_task","arguments":{{"action":"{action}","text":"missing fixture"}}}}"#
            );
            let resp = tools.dispatch(&req, &cancel);
            assert_eq!(resp.get("ok"), Some(&JsonValue::Bool(true)));
            assert_eq!(
                resp.get("status").and_then(JsonValue::as_str),
                Some(expected_status)
            );
            assert!(tools.is_terminal());
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}
