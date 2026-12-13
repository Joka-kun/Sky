// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{
    AtomicBool, CANCELLED, NativeProfile, Ordering, PolicyRow, Prepared, checks, is_native_argv,
};

pub(crate) struct ProtectedNativeChecks {
    pub(super) profile: NativeProfile,
    bound_source_path: std::path::PathBuf,
    bound_source_dev: u64,
    bound_source_inode: u64,
    contract_digest: String,
    operator_sha256: String,
    counter: u64,
    poisoned: bool,
}

impl ProtectedNativeChecks {
    pub(crate) fn open(prepared: &Prepared, profile_text: &str) -> Result<Self, String> {
        if !prepared.is_ready() {
            return Err("workspace is not ready".to_string());
        }
        prepared.verify()?;
        let profile = NativeProfile::parse(profile_text)?;
        let authority = prepared.authority();
        Ok(ProtectedNativeChecks {
            bound_source_path: prepared.state.source.path.clone(),
            bound_source_dev: prepared.state.source.dev,
            bound_source_inode: prepared.state.source.inode,
            contract_digest: authority.digest.clone(),
            operator_sha256: authority.operator_sha256.clone(),
            profile,
            counter: 0,
            poisoned: false,
        })
    }

    pub(crate) fn run(
        &mut self,
        prepared: &Prepared,
        check_id: &str,
        cancel: &AtomicBool,
    ) -> Result<crate::checks::CheckReceipt, String> {
        if self.poisoned {
            return Err("executor is poisoned".to_string());
        }
        if !prepared.is_ready() {
            self.poisoned = true;
            return Err("workspace is not ready".to_string());
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        if prepared.state.source.path != self.bound_source_path
            || prepared.state.source.dev != self.bound_source_dev
            || prepared.state.source.inode != self.bound_source_inode
        {
            self.poisoned = true;
            return Err("source root drift".to_string());
        }
        let authority = prepared.authority();
        if authority.digest != self.contract_digest
            || authority.operator_sha256 != self.operator_sha256
        {
            self.poisoned = true;
            return Err("contract or operator drift".to_string());
        }
        if let Err(e) = prepared.verify() {
            self.poisoned = true;
            return Err(e);
        }
        if !authority.draft.checks.iter().any(|c| c == check_id) {
            return Err(checks::CHECK_DENIED.to_string());
        }
        let matching_rows: Vec<&PolicyRow> = prepared
            .policy()
            .checks
            .iter()
            .filter(|r| r.id == check_id)
            .collect();
        if matching_rows.len() != 1 {
            return Err(checks::CHECK_DENIED.to_string());
        }
        let row = matching_rows[0];
        if !is_native_argv(&row.argv, self.profile.schema_version) {
            return Err(checks::UNSUPPORTED_CHECK_CAPABILITY.to_string());
        }
        let current_rev = match checks::workspace_revision(prepared) {
            Ok(r) => r,
            Err(e) => {
                self.poisoned = true;
                return Err(e);
            }
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_string());
        }
        let next_counter = match self.counter.checked_add(1) {
            Some(c) => c,
            None => {
                self.poisoned = true;
                return Err("counter overflow".to_string());
            }
        };
        self.counter = next_counter;
        let mut seed_input = String::new();
        seed_input.push_str(&self.profile.nonce_seed);
        seed_input.push(':');
        seed_input.push_str(&self.contract_digest);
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
        let host_stage_str = match self.profile.host_stage.to_str() {
            Some(s) => s,
            None => {
                self.poisoned = true;
                return Err("invalid host stage".to_string());
            }
        };
        let context = crate::oci_roles::Context {
            podman: &self.profile.podman,
            machine: &self.profile.machine,
            connection: &self.profile.connection,
            image: &self.profile.image,
            platform_digest: &self.profile.platform_digest,
            host_stage: host_stage_str,
            configured_stage: &self.profile.configured_stage,
            canonical_stage: &self.profile.canonical_stage,
            share_tag: &self.profile.share_tag,
            host_uid: self.profile.host_uid,
            host_gid: self.profile.host_gid,
            guest_uid: self.profile.guest_uid,
            guest_gid: self.profile.guest_gid,
            container_gid: self.profile.container_gid,
            nonce: &nonce,
            contract_digest: &self.contract_digest,
            revision: &current_rev,
            check_id,
            timeout_seconds: row.timeout,
        };
        self.poisoned = true;
        let receipt = crate::model_cli_runtime::run_protected_check_native(
            prepared,
            &context,
            &self.profile,
            cancel,
        )?;
        self.poisoned = false;
        Ok(receipt)
    }
}
