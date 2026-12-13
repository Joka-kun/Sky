// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{Duration, JsonValue, thread};

pub(super) struct NativeRuntimeOwner<'borrow, 'root> {
    pub(super) supervisor: &'borrow mut crate::oci_probe::NativeCommandSupervisor<'root>,
    journal: &'borrow crate::native_fs::Root,
    digest: String,
    state_identity: String,
    pub(super) journal_failed: bool,
    pub(super) drain_uncertain_or_error: bool,
    locally_settled: bool,
    quarantine_persisted: bool,
    observation_records_written: usize,
}

impl<'borrow, 'root> NativeRuntimeOwner<'borrow, 'root> {
    fn validate_hex_64(s: &str) -> bool {
        if s.len() != 64 {
            return false;
        }
        for &b in s.as_bytes() {
            if !(b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
                return false;
            }
        }
        true
    }

    pub(super) fn new(
        supervisor: &'borrow mut crate::oci_probe::NativeCommandSupervisor<'root>,
        journal: &'borrow crate::native_fs::Root,
        digest: &str,
        state_identity: &str,
    ) -> Result<Self, &'static str> {
        if !Self::validate_hex_64(digest) || !Self::validate_hex_64(state_identity) {
            return Err("INVALID_INPUT");
        }

        Ok(NativeRuntimeOwner {
            supervisor,
            journal,
            digest: digest.to_string(),
            state_identity: state_identity.to_string(),
            journal_failed: false,
            drain_uncertain_or_error: false,
            locally_settled: false,
            quarantine_persisted: false,
            observation_records_written: 0,
        })
    }

    fn has_child(cap: Option<&crate::oci_probe::Capture>) -> usize {
        if let Some(c) = cap
            && c.unreaped_child.is_some()
        {
            return 1;
        }
        0
    }

    fn count_retained_children_in_entry(
        entry: &crate::oci_probe::NativeCommandEntry<'root>,
    ) -> usize {
        let cmd = match entry.command() {
            Some(c) => c,
            None => return 0,
        };
        let run_cap = cmd.capture();
        let mut count = 0;

        count += Self::has_child(run_cap.boot());

        if let Some(task_cap) = run_cap.task() {
            let creation = &task_cap.creation;
            count += Self::has_child(creation.boot_capture.as_ref());
            count += Self::has_child(creation.create_capture.as_ref());

            if let Some(safety_cleanup) = &task_cap.safety_cleanup {
                count += Self::has_child(safety_cleanup.boot_before.as_ref());
                count += Self::has_child(safety_cleanup.remove.as_ref());
                count += Self::has_child(safety_cleanup.exists.as_ref());
                count += Self::has_child(safety_cleanup.cgroup_absent.as_ref());
                count += Self::has_child(safety_cleanup.boot_after.as_ref());
            }

            if let Some(created_task) = &task_cap.task {
                if let Some(init) = &created_task.initialization {
                    count += Self::has_child(init.init_capture.as_ref());
                    count += Self::has_child(init.image_capture.as_ref());
                    count += Self::has_child(init.initialized_capture.as_ref());
                    count += Self::has_child(init.spec_capture.as_ref());
                    count += Self::has_child(init.boot_capture.as_ref());
                }

                if let Some(owned_attach) = &created_task.attach {
                    let attach = &owned_attach.attach;
                    if attach.gate.capture.unreaped_child.is_some() {
                        count += 1;
                    }
                    count += Self::has_child(attach.inspections[0].as_ref());
                    count += Self::has_child(attach.inspections[1].as_ref());
                    count += Self::has_child(attach.spec_capture.as_ref());
                    count += Self::has_child(attach.boot_capture.as_ref());
                }

                if let Some(cleanup) = &created_task.cleanup {
                    count += Self::has_child(cleanup.boot_before.as_ref());
                    count += Self::has_child(cleanup.remove.as_ref());
                    count += Self::has_child(cleanup.exists.as_ref());
                    count += Self::has_child(cleanup.cgroup_absent.as_ref());
                    count += Self::has_child(cleanup.boot_after.as_ref());
                }
            }
        }

        count
    }

    fn count_total_retained_children(&self) -> usize {
        let mut total = 0;
        for entry in self.supervisor.entries() {
            total += Self::count_retained_children_in_entry(entry);
        }
        total
    }

    fn sanitize_failure_code(code: Option<&'static str>) -> JsonValue {
        match code {
            None => JsonValue::Null,
            Some(s) => {
                if s.is_empty() || s.len() > 64 {
                    JsonValue::String("NATIVE_FAILURE_UNKNOWN".to_string())
                } else if s
                    .bytes()
                    .all(|b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                {
                    JsonValue::String(s.to_string())
                } else {
                    JsonValue::String("NATIVE_FAILURE_UNKNOWN".to_string())
                }
            }
        }
    }

    fn record_diagnostics_if_quarantined(&mut self) {
        let entries = self.supervisor.entries();
        let truncated = entries.len() > 64;
        let mut entry_records = Vec::new();

        for (idx, entry) in entries.iter().take(64).enumerate() {
            let mut record = Vec::new();
            record.push(("index".to_string(), JsonValue::Number(idx.to_string())));
            record.push((
                "nonce".to_string(),
                JsonValue::String(entry.nonce().to_string()),
            ));
            record.push((
                "entry_error".to_string(),
                Self::sanitize_failure_code(entry.error()),
            ));

            if let Some(cmd) = entry.command() {
                record.push((
                    "managed_error".to_string(),
                    Self::sanitize_failure_code(cmd.error()),
                ));

                let capture = cmd.capture();
                record.push((
                    "capture_error".to_string(),
                    Self::sanitize_failure_code(capture.error()),
                ));

                if let Some(task_cap) = capture.task() {
                    record.push((
                        "creation_error".to_string(),
                        Self::sanitize_failure_code(task_cap.creation.error),
                    ));
                    record.push((
                        "scope_error".to_string(),
                        Self::sanitize_failure_code(task_cap.scope_error),
                    ));
                    record.push((
                        "task_error".to_string(),
                        Self::sanitize_failure_code(task_cap.task_error),
                    ));
                    record.push((
                        "safety_cleanup_error".to_string(),
                        Self::sanitize_failure_code(task_cap.safety_cleanup_error),
                    ));

                    if let Some(created) = &task_cap.task {
                        record.push((
                            "initialization_error".to_string(),
                            Self::sanitize_failure_code(created.initialization_error),
                        ));
                        record.push((
                            "attach_error".to_string(),
                            Self::sanitize_failure_code(created.attach_error),
                        ));
                        record.push((
                            "cleanup_error".to_string(),
                            Self::sanitize_failure_code(created.cleanup_error),
                        ));
                    }
                }
            }

            entry_records.push(JsonValue::Object(record));
        }

        let root_obj = vec![
            (
                "schema_version".to_string(),
                JsonValue::Number("1".to_string()),
            ),
            ("execution_authority".to_string(), JsonValue::Bool(false)),
            ("vm_quiescence_proved".to_string(), JsonValue::Bool(false)),
            ("truncated".to_string(), JsonValue::Bool(truncated)),
            ("entries".to_string(), JsonValue::Array(entry_records)),
        ];

        let diag_val = JsonValue::Object(root_obj);
        let diag_str = crate::json::stringify(&diag_val);
        let expected_bytes = diag_str.as_bytes();
        let expected_sha256 = crate::sha256::hex(expected_bytes);

        let diag_seed = format!("native-failure-{}:{}", self.digest, self.state_identity);
        let diag_leaf_hash = crate::sha256::hex(diag_seed.as_bytes());
        let diag_leaf = format!("native-failure-{}.json", diag_leaf_hash);

        if self.journal.verify_visible_root().is_err() {
            self.journal_failed = true;
            return;
        }

        match self.journal.create(&diag_leaf, expected_bytes, 0o400) {
            Ok(snap) => {
                if snap.bytes != expected_bytes
                    || snap.sha256 != expected_sha256
                    || snap.mode & 0o7777 != 0o400
                {
                    self.journal_failed = true;
                    return;
                }
                if self.journal.verify_visible_root().is_err() {
                    self.journal_failed = true;
                    return;
                }
                match self.journal.read(&diag_leaf, expected_bytes.len() + 1) {
                    Ok(Some(read_snap)) => {
                        if read_snap.dev != snap.dev
                            || read_snap.inode != snap.inode
                            || read_snap.mode & 0o7777 != 0o400
                            || read_snap.bytes != expected_bytes
                            || read_snap.sha256 != expected_sha256
                        {
                            self.journal_failed = true;
                        }
                    }
                    _ => {
                        self.journal_failed = true;
                    }
                }
            }
            Err(_) => {
                let first_read = match self.journal.read(&diag_leaf, expected_bytes.len() + 1) {
                    Ok(Some(s)) => s,
                    _ => {
                        self.journal_failed = true;
                        return;
                    }
                };

                let second_read = match self.journal.read(&diag_leaf, expected_bytes.len() + 1) {
                    Ok(Some(s)) => s,
                    _ => {
                        self.journal_failed = true;
                        return;
                    }
                };

                if first_read.dev != second_read.dev
                    || first_read.inode != second_read.inode
                    || first_read.mode & 0o7777 != 0o400
                    || second_read.mode & 0o7777 != 0o400
                    || first_read.bytes != expected_bytes
                    || second_read.bytes != expected_bytes
                    || first_read.sha256 != expected_sha256
                    || second_read.sha256 != expected_sha256
                {
                    self.journal_failed = true;
                    return;
                }

                if self.journal.verify_visible_root().is_err() {
                    self.journal_failed = true;
                }
            }
        }
    }

    fn persist_quarantine_if_needed(&mut self, retained_count: usize) {
        if self.quarantine_persisted {
            return;
        }

        let needs_quarantine = self.supervisor.is_quarantined()
            || retained_count > 0
            || self.drain_uncertain_or_error
            || self.journal_failed;

        if !needs_quarantine {
            return;
        }

        self.record_diagnostics_if_quarantined();

        let expected_json = format!(
            "{{\"schema_version\":1,\"quarantined\":true,\"execution_authority\":false,\"vm_quiescence_proved\":false,\"contract_digest\":\"{}\"}}",
            self.digest
        );
        let expected_bytes = expected_json.as_bytes();
        let expected_sha256 = crate::sha256::hex(expected_bytes);

        if self.journal.verify_visible_root().is_err() {
            self.journal_failed = true;
            return;
        }

        match self
            .journal
            .create("native-quarantine.json", expected_bytes, 0o400)
        {
            Ok(snap) => {
                if snap.bytes != expected_bytes
                    || snap.sha256 != expected_sha256
                    || snap.mode & 0o7777 != 0o400
                {
                    self.journal_failed = true;
                    return;
                }
                if self.journal.verify_visible_root().is_err() {
                    self.journal_failed = true;
                    return;
                }
                match self
                    .journal
                    .read("native-quarantine.json", expected_bytes.len() + 1)
                {
                    Ok(Some(read_snap)) => {
                        if read_snap.dev != snap.dev
                            || read_snap.inode != snap.inode
                            || read_snap.mode & 0o7777 != 0o400
                            || read_snap.bytes != expected_bytes
                            || read_snap.sha256 != expected_sha256
                        {
                            self.journal_failed = true;
                            return;
                        }
                    }
                    _ => {
                        self.journal_failed = true;
                        return;
                    }
                }
                self.quarantine_persisted = true;
            }
            Err(_) => {
                let first_read = match self
                    .journal
                    .read("native-quarantine.json", expected_bytes.len() + 1)
                {
                    Ok(Some(s)) => s,
                    _ => {
                        self.journal_failed = true;
                        return;
                    }
                };

                let second_read = match self
                    .journal
                    .read("native-quarantine.json", expected_bytes.len() + 1)
                {
                    Ok(Some(s)) => s,
                    _ => {
                        self.journal_failed = true;
                        return;
                    }
                };

                if first_read.dev != second_read.dev
                    || first_read.inode != second_read.inode
                    || first_read.mode & 0o7777 != 0o400
                    || second_read.mode & 0o7777 != 0o400
                    || first_read.bytes != expected_bytes
                    || second_read.bytes != expected_bytes
                    || first_read.sha256 != expected_sha256
                    || second_read.sha256 != expected_sha256
                {
                    self.journal_failed = true;
                    return;
                }

                if self.journal.verify_visible_root().is_err() {
                    self.journal_failed = true;
                    return;
                }

                self.quarantine_persisted = true;
            }
        }
    }

    fn check_report_completeness(
        supervisor_entries: &[crate::oci_probe::NativeCommandEntry<'root>],
        obs: &crate::oci_probe::NativeSupervisorObservation,
        retained_count: usize,
    ) -> bool {
        let obs_entries = obs.entries();
        if obs_entries.len() != supervisor_entries.len() {
            return false;
        }

        let mut total_reaped_settlements = 0;

        for (idx, sup_entry) in supervisor_entries.iter().enumerate() {
            let obs_entry = match obs_entries.get(idx) {
                Some(e) => e,
                None => return false,
            };

            if obs_entry.index() != idx {
                return false;
            }
            if obs_entry.nonce() != sup_entry.nonce() {
                return false;
            }
            if obs_entry.deferred() {
                return false;
            }
            if obs_entry.error().is_some() {
                return false;
            }

            let cmd_obs = match obs_entry.command() {
                Some(c) => c,
                None => return false,
            };

            for &d in cmd_obs.deferred().iter() {
                if d {
                    return false;
                }
            }

            for err in cmd_obs.errors().iter() {
                if err.is_some() {
                    return false;
                }
            }

            for settlement in cmd_obs.slots().iter().flatten() {
                if !settlement.child_reaped() {
                    return false;
                }
                if settlement.error().is_some() {
                    return false;
                }
                if settlement.signals_before_reap() != 0 {
                    return false;
                }
                if settlement.signals_after_reap() != 0 {
                    return false;
                }
                total_reaped_settlements += 1;
            }
        }

        total_reaped_settlements == retained_count
    }

    fn record_observation(&mut self, obs: &crate::oci_probe::NativeSupervisorObservation) {
        if self.observation_records_written >= 64 {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"observation record limit reached\n",
            );
            return;
        }

        let counter = self.observation_records_written;
        self.observation_records_written += 1;

        let seed = format!(
            "{}{}{}{}",
            self.digest, "observation", self.state_identity, counter
        );
        let hash = crate::sha256::hex(seed.as_bytes());
        let leaf = format!("native-observation-{}.json", &hash[..32]);

        match crate::oci_probe::native_observation_record(obs, self.journal, &leaf) {
            Ok(_) => {}
            Err(_) => {
                self.journal_failed = true;
                self.drain_uncertain_or_error = true;
            }
        }
    }

    pub(super) fn finish(&mut self) {
        if self.locally_settled {
            return;
        }

        loop {
            let retained_count = self.count_total_retained_children();

            let settle_res = self
                .supervisor
                .settle_local_children(Duration::from_secs(10));
            if settle_res.is_err() {
                self.drain_uncertain_or_error = true;
            }

            let observe_res = self
                .supervisor
                .observe_local_children(Duration::from_secs(10));

            let mut fresh_report_complete = false;

            match observe_res {
                Ok(ref obs) => {
                    let admission_res = crate::oci_probe::native_observation_json(obs);
                    match admission_res {
                        Ok(_) => {
                            let complete = Self::check_report_completeness(
                                self.supervisor.entries(),
                                obs,
                                retained_count,
                            );

                            if !complete {
                                self.drain_uncertain_or_error = true;
                            } else {
                                fresh_report_complete = true;
                            }

                            self.record_observation(obs);
                        }
                        Err(_) => {
                            self.drain_uncertain_or_error = true;
                        }
                    }
                }
                Err(_) => {
                    self.drain_uncertain_or_error = true;
                }
            }

            self.persist_quarantine_if_needed(retained_count);

            if retained_count == 0 {
                self.locally_settled = true;
                return;
            }

            if fresh_report_complete {
                self.locally_settled = true;
                return;
            }

            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl<'borrow, 'root> Drop for NativeRuntimeOwner<'borrow, 'root> {
    fn drop(&mut self) {
        self.finish();
    }
}
