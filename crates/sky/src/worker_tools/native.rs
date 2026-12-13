// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{
    AtomicBool, BUDGET_EXHAUSTED, CANCELLED, CLEANUP_MARGIN_SECS, COMMAND_DENIED, Deadline,
    Duration, INTEGRITY_ERROR, Instant, JsonValue, NativeBackend, NativeProfile, Ordering, Path,
    Prepared, Session, Tools, UNSUPPORTED_COMMAND_CAPABILITY, checks, error_response,
    is_native_argv, ok_response,
};

impl<'supervisor, 'roots> Tools<'supervisor, 'roots> {
    pub(crate) fn open_native(
        prepared: Prepared,
        session_private: &Path,
        supervisor: &'supervisor mut crate::oci_probe::NativeCommandSupervisor<'roots>,
        profile: NativeProfile,
    ) -> Result<Self, String> {
        if supervisor.is_quarantined() {
            return Err("supervisor is quarantined".to_string());
        }

        if !prepared.is_ready() {
            return Err("workspace is not ready".to_string());
        }
        prepared.verify()?;

        let authority = prepared.authority();
        let seconds = authority.draft.budgets.seconds;
        let deadline =
            Deadline::after_secs(seconds).ok_or_else(|| "deadline overflow".to_string())?;

        let session = Session::open(
            prepared.workspace(),
            prepared.sealed(),
            prepared.policy(),
            session_private,
        )?;

        let backend = NativeBackend {
            supervisor,
            profile,
            counter: 0,
        };

        Ok(Tools {
            prepared,
            session,
            deadline,
            request_deadline: Deadline::Unlimited,
            poisoned: false,
            native: Some(backend),
            verified_native: None,
            ui: crate::ui_guard::UiTools::new(),
        })
    }

    pub(super) fn native_quarantined(&self) -> bool {
        match &self.native {
            Some(n) => n.supervisor.is_quarantined(),
            None => false,
        }
    }

    pub(super) fn native_capability(&self) -> &'static str {
        match &self.native {
            Some(_) => "native-rootless-oci",
            None => crate::checks::LOCAL_CHECK_CAPABILITY,
        }
    }

    pub(super) fn dispatch_ui(
        &mut self,
        id: &str,
        kind: crate::ui_guard::UiKind,
        args: &crate::json::JsonValue,
        cancel: &AtomicBool,
    ) -> JsonValue {
        let now = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs(),
            Err(_) => return error_response(Some(id), "UI_PERMISSION_DENIED"),
        };
        let deadline = self.execution_deadline();
        self.ui
            .dispatch_until(id, kind, args, now, cancel, deadline)
    }

    pub(super) fn dispatch_native_code_run(
        &mut self,
        id: &str,
        cmd_id: &str,
        cancel: &AtomicBool,
    ) -> JsonValue {
        let policy_row = match self
            .prepared
            .policy()
            .commands
            .iter()
            .find(|row| row.id == *cmd_id)
        {
            Some(r) => r,
            None => return error_response(Some(id), COMMAND_DENIED),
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

        let backend = match &mut self.native {
            Some(b) => b,
            None => {
                self.session.gate.close();
                self.poisoned = true;
                return error_response(Some(id), INTEGRITY_ERROR);
            }
        };

        if backend.supervisor.is_quarantined() {
            self.session.gate.close();
            self.poisoned = true;
            return error_response(Some(id), INTEGRITY_ERROR);
        }

        let nonce = match backend.reserve_native_nonce(&self.prepared.authority().digest) {
            Ok(n) => n,
            Err(_) => {
                self.session.gate.close();
                self.poisoned = true;
                return error_response(Some(id), INTEGRITY_ERROR);
            }
        };

        let host_stage_str = match backend.profile.host_stage.to_str() {
            Some(s) => s,
            None => {
                self.session.gate.close();
                self.poisoned = true;
                return error_response(Some(id), INTEGRITY_ERROR);
            }
        };

        let context = crate::oci_roles::Context {
            podman: &backend.profile.podman,
            machine: &backend.profile.machine,
            connection: &backend.profile.connection,
            image: &backend.profile.image,
            platform_digest: &backend.profile.platform_digest,
            host_stage: host_stage_str,
            configured_stage: &backend.profile.configured_stage,
            canonical_stage: &backend.profile.canonical_stage,
            share_tag: &backend.profile.share_tag,
            host_uid: backend.profile.host_uid,
            host_gid: backend.profile.host_gid,
            guest_uid: backend.profile.guest_uid,
            guest_gid: backend.profile.guest_gid,
            container_gid: backend.profile.container_gid,
            nonce: &nonce,
            contract_digest: &self.prepared.authority().digest,
            revision: &initial_rev,
            check_id: cmd_id,
            timeout_seconds: policy_row.timeout,
        };

        let seccomp_digest = backend.profile.seccomp_digest.clone();
        let supervisor = &mut *backend.supervisor;

        let res = crate::execution_budget::run(cancel, work_deadline, |bounded_cancel| {
            checks::run_command_native(
                &self.prepared,
                cmd_id,
                supervisor,
                &context,
                &seccomp_digest,
                bounded_cancel,
            )
        });
        if cancel.load(Ordering::Relaxed) {
            self.session.gate.close();
            return error_response(Some(id), CANCELLED);
        }
        if Instant::now() >= work_deadline {
            self.session.gate.close();
            return error_response(Some(id), BUDGET_EXHAUSTED);
        }

        if self.native_quarantined() {
            self.session.gate.close();
            self.poisoned = true;
            return error_response(Some(id), INTEGRITY_ERROR);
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

        let native_res = match res {
            Ok(nr) => nr,
            Err(err) => {
                if err == checks::CHECK_DENIED {
                    return error_response(Some(id), COMMAND_DENIED);
                } else if err == checks::UNSUPPORTED_CHECK_CAPABILITY {
                    return error_response(Some(id), UNSUPPORTED_COMMAND_CAPABILITY);
                } else {
                    self.session.gate.close();
                    self.poisoned = true;
                    return error_response(Some(id), INTEGRITY_ERROR);
                }
            }
        };

        let receipt = native_res.command();
        let failed = receipt.exit_code != Some(0) || receipt.timed_out || receipt.output_truncated;

        let exit_code_val = match receipt.exit_code {
            Some(c) => JsonValue::Number(c.to_string()),
            None => JsonValue::Null,
        };

        let cmd_obj = vec![
            ("exit_code".to_string(), exit_code_val),
            ("timed_out".to_string(), JsonValue::Bool(receipt.timed_out)),
            (
                "wall_seconds".to_string(),
                JsonValue::Number(receipt.wall_seconds.to_string()),
            ),
            (
                "stdout".to_string(),
                JsonValue::String(receipt.stdout.clone()),
            ),
            (
                "stderr".to_string(),
                JsonValue::String(receipt.stderr.clone()),
            ),
            (
                "output_truncated".to_string(),
                JsonValue::Bool(receipt.output_truncated),
            ),
        ];
        let command_val = JsonValue::Object(cmd_obj);

        let mut fields = Vec::new();
        fields.push(("command".to_string(), command_val));
        fields.push(("revision".to_string(), JsonValue::String(initial_rev)));
        fields.push((
            "capability".to_string(),
            JsonValue::String("native-rootless-oci".to_string()),
        ));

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

    pub(super) fn run_selected_check(
        &mut self,
        check_id: &str,
        cancel: &AtomicBool,
        deadline: Deadline,
        known_revision: Option<&str>,
    ) -> Result<crate::checks::CheckReceipt, String> {
        let row = match self
            .prepared
            .policy()
            .checks
            .iter()
            .find(|r| r.id == *check_id)
        {
            Some(r) => r,
            None => return Err(checks::CHECK_DENIED.to_string()),
        };

        if self
            .native
            .as_ref()
            .is_some_and(|b| is_native_argv(&row.argv, b.profile.schema_version))
        {
            let backend = match &mut self.native {
                Some(b) => b,
                None => return Err("native missing".to_string()),
            };

            if backend.supervisor.is_quarantined() {
                return Err("quarantined".to_string());
            }

            let nonce = backend.reserve_native_nonce(&self.prepared.authority().digest)?;

            let host_stage_str = match backend.profile.host_stage.to_str() {
                Some(s) => s,
                None => return Err("invalid host stage".to_string()),
            };

            let rev = match known_revision {
                Some(revision) => revision.to_string(),
                None => match checks::workspace_revision(&self.prepared) {
                    Ok(r) => r,
                    Err(e) => return Err(e.to_string()),
                },
            };

            let context = crate::oci_roles::Context {
                podman: &backend.profile.podman,
                machine: &backend.profile.machine,
                connection: &backend.profile.connection,
                image: &backend.profile.image,
                platform_digest: &backend.profile.platform_digest,
                host_stage: host_stage_str,
                configured_stage: &backend.profile.configured_stage,
                canonical_stage: &backend.profile.canonical_stage,
                share_tag: &backend.profile.share_tag,
                host_uid: backend.profile.host_uid,
                host_gid: backend.profile.host_gid,
                guest_uid: backend.profile.guest_uid,
                guest_gid: backend.profile.guest_gid,
                container_gid: backend.profile.container_gid,
                nonce: &nonce,
                contract_digest: &self.prepared.authority().digest,
                revision: &rev,
                check_id,
                timeout_seconds: row.timeout,
            };

            let seccomp_digest = backend.profile.seccomp_digest.clone();
            let supervisor = &mut *backend.supervisor;

            checks::run_check_native(
                &self.prepared,
                check_id,
                supervisor,
                &context,
                &seccomp_digest,
                cancel,
            )
        } else {
            checks::run_check_until_with(&self.prepared, check_id, cancel, deadline, known_revision)
        }
    }
}
