// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::Capture;
use super::attach::{NATIVE_ATTACH_BOUNDS, NATIVE_OBSERVATION_SETTLEMENT_SLOTS};
use super::cleanup::INVALID_NATIVE_SCOPE;
use super::stage::NativeStagedRunCapture;
use super::supervisor::{
    CHILD_SETTLEMENT_PENDING, CHILD_WAIT_IO, NativeCommandSupervisor, NativeManagedCommand,
    NativePendingChildSettlement, native_pending_child_observe,
};

pub(crate) struct NativeCommandObservation {
    pub(super) slots: [Option<NativePendingChildSettlement>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
    pub(super) deferred: [bool; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
    pub(super) errors: [Option<&'static str>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
}

impl NativeCommandObservation {
    pub(crate) fn slots(
        &self,
    ) -> &[Option<NativePendingChildSettlement>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS] {
        &self.slots
    }

    pub(crate) fn deferred(&self) -> &[bool; NATIVE_OBSERVATION_SETTLEMENT_SLOTS] {
        &self.deferred
    }

    pub(crate) fn errors(&self) -> &[Option<&'static str>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS] {
        &self.errors
    }
}

pub(crate) struct NativeEntryObservation {
    pub(super) index: usize,
    pub(super) nonce: String,
    pub(super) command: Option<NativeCommandObservation>,
    pub(super) deferred: bool,
    pub(super) error: Option<&'static str>,
}

impl NativeEntryObservation {
    pub(crate) fn index(&self) -> usize {
        self.index
    }

    pub(crate) fn nonce(&self) -> &str {
        &self.nonce
    }

    pub(crate) fn command(&self) -> Option<&NativeCommandObservation> {
        self.command.as_ref()
    }

    pub(crate) fn deferred(&self) -> bool {
        self.deferred
    }

    pub(crate) fn error(&self) -> Option<&'static str> {
        self.error
    }
}

pub(crate) struct NativeSupervisorObservation {
    pub(super) entries: Vec<NativeEntryObservation>,
}

impl NativeSupervisorObservation {
    pub(crate) fn entries(&self) -> &[NativeEntryObservation] {
        &self.entries
    }
}

fn native_observation_slots<'borrow, 'root>(
    capture: &'borrow mut NativeStagedRunCapture<'root>,
) -> [Option<&'borrow mut Capture>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS] {
    let mut slots: [Option<&'borrow mut Capture>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS] =
        std::array::from_fn(|_| None);

    slots[0] = capture.boot.as_mut();

    if let Some(task) = capture.task.as_mut() {
        slots[1] = task.creation.boot_capture.as_mut();
        slots[2] = task.creation.create_capture.as_mut();

        if let Some(created_task) = task.task.as_mut() {
            if let Some(init) = created_task.initialization.as_mut() {
                slots[3] = init.init_capture.as_mut();
                slots[4] = init.image_capture.as_mut();
                slots[5] = init.initialized_capture.as_mut();
                slots[6] = init.spec_capture.as_mut();
                slots[7] = init.boot_capture.as_mut();
            }

            if let Some(owned_attach) = created_task.attach.as_mut() {
                let attach = &mut owned_attach.attach;
                slots[8] = Some(&mut attach.gate.capture);
                for (idx, inspection) in attach.inspections.iter_mut().enumerate() {
                    slots[9 + idx] = inspection.as_mut();
                }
                slots[25] = attach.spec_capture.as_mut();
                slots[26] = attach.boot_capture.as_mut();
            }

            if let Some(cleanup) = created_task.cleanup.as_mut() {
                slots[27] = cleanup.boot_before.as_mut();
                slots[28] = cleanup.remove.as_mut();
                slots[29] = cleanup.exists.as_mut();
                slots[30] = cleanup.cgroup_absent.as_mut();
                slots[31] = cleanup.boot_after.as_mut();
            }
        }

        if let Some(safety) = task.safety_cleanup.as_mut() {
            slots[32] = safety.boot_before.as_mut();
            slots[33] = safety.remove.as_mut();
            slots[34] = safety.exists.as_mut();
            slots[35] = safety.cgroup_absent.as_mut();
            slots[36] = safety.boot_after.as_mut();
        }
    }

    slots
}

pub(super) fn validate_capture_slots(
    slots: &[Option<&mut Capture>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
) -> Result<bool, &'static str> {
    let mut any_pending_child = false;
    for slot in slots.iter() {
        if let Some(cap) = slot.as_ref() {
            if cap.stdout.len() > 65536 || cap.stderr.len() > 65536 {
                return Err(NATIVE_ATTACH_BOUNDS);
            }
            if !cap.wall_seconds.is_finite() || cap.wall_seconds < 0.0 || cap.wall_seconds > 3600.0
            {
                return Err(NATIVE_ATTACH_BOUNDS);
            }
            if cap.unreaped_child.is_some() {
                if cap.child_reaped || cap.signals_after_reap != 0 {
                    return Err(INVALID_NATIVE_SCOPE);
                }
                any_pending_child = true;
            }
        }
    }
    Ok(any_pending_child)
}

impl<'root> NativeManagedCommand<'root> {
    pub(crate) fn observe_local_children(
        &mut self,
        total_budget: std::time::Duration,
    ) -> Result<NativeCommandObservation, &'static str> {
        let subsec = total_budget.subsec_nanos();
        let total_secs = total_budget.as_secs();
        if subsec != 0 || !(1..=10).contains(&total_secs) {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let any_pending_child = {
            let slots = native_observation_slots(&mut self.capture);
            validate_capture_slots(&slots)?
        };

        let mut report = NativeCommandObservation {
            slots: std::array::from_fn(|_| None),
            deferred: [false; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
            errors: [Option::None; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
        };

        if any_pending_child {
            self.quarantined = true;
            self.receipt = None;
            if self.error.is_none() {
                self.error = Some(INVALID_NATIVE_SCOPE);
            }
        }

        let start = std::time::Instant::now();
        let mut mut_slots = native_observation_slots(&mut self.capture);

        let mut defer_all_further = false;
        for (idx, slot) in mut_slots.iter_mut().enumerate() {
            let cap = match slot.as_mut() {
                Some(c) => c,
                None => continue,
            };

            if cap.unreaped_child.is_none() {
                continue;
            }

            if defer_all_further {
                report.deferred[idx] = true;
                continue;
            }

            let elapsed = start.elapsed();
            if elapsed >= total_budget {
                report.deferred[idx] = true;
                defer_all_further = true;
                continue;
            }

            let remaining_duration = total_budget - elapsed;
            let remaining_secs = remaining_duration.as_secs();
            if remaining_secs < 1 {
                report.deferred[idx] = true;
                defer_all_further = true;
                continue;
            }

            let budget_secs = if remaining_secs >= 2 {
                2
            } else {
                remaining_secs
            };
            let step_budget = std::time::Duration::from_secs(budget_secs);

            match native_pending_child_observe(cap, step_budget) {
                Ok(settlement) => {
                    report.slots[idx] = Some(settlement);
                }
                Err(err) => {
                    report.errors[idx] = Some(err);
                }
            }
        }

        Ok(report)
    }
}

fn is_valid_hex_nonce(nonce: &str) -> bool {
    if nonce.len() != 32 {
        return false;
    }
    for b in nonce.bytes() {
        if !(b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return false;
        }
    }
    true
}

impl<'root> NativeCommandSupervisor<'root> {
    pub(crate) fn observe_local_children(
        &mut self,
        total_budget: std::time::Duration,
    ) -> Result<NativeSupervisorObservation, &'static str> {
        let subsec = total_budget.subsec_nanos();
        let total_secs = total_budget.as_secs();
        if subsec != 0 || !(1..=10).contains(&total_secs) {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        if self.capacity != 0
            && (self.capacity < 1 || self.capacity > 64 || self.entries.len() > self.capacity)
        {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let entry_count = self.entries.len();

        for (i, entry) in self.entries.iter().enumerate() {
            let nonce = entry.nonce();
            if !is_valid_hex_nonce(nonce) {
                return Err(INVALID_NATIVE_SCOPE);
            }
            for other in self.entries.iter().skip(i + 1) {
                if nonce == other.nonce() {
                    return Err(INVALID_NATIVE_SCOPE);
                }
            }
            if entry.command.is_none() {
                return Err(INVALID_NATIVE_SCOPE);
            }
        }

        for entry in self.entries.iter_mut() {
            let cmd = match entry.command.as_mut() {
                Some(c) => c,
                None => return Err(INVALID_NATIVE_SCOPE),
            };
            let slots = native_observation_slots(&mut cmd.capture);
            validate_capture_slots(&slots)?;
        }

        let mut report_entries = Vec::new();
        if report_entries.try_reserve_exact(entry_count).is_err() {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        for (i, entry) in self.entries.iter().enumerate() {
            let mut nonce_copy = String::new();
            if nonce_copy.try_reserve_exact(32).is_err() {
                return Err(NATIVE_ATTACH_BOUNDS);
            }
            nonce_copy.push_str(entry.nonce());

            report_entries.push(NativeEntryObservation {
                index: i,
                nonce: nonce_copy,
                command: None,
                deferred: false,
                error: None,
            });
        }

        let start = std::time::Instant::now();

        let mut should_quarantine = self.quarantined;

        for (i, entry) in self.entries.iter_mut().enumerate() {
            if entry.error.is_some() {
                should_quarantine = true;
            }

            let cmd = match entry.command.as_mut() {
                Some(c) => c,
                None => return Err(INVALID_NATIVE_SCOPE),
            };

            if cmd.is_quarantined() {
                should_quarantine = true;
            }

            let elapsed = start.elapsed();
            let remaining_secs = if elapsed >= total_budget {
                0
            } else {
                (total_budget - elapsed).as_secs()
            };

            if remaining_secs < 1 {
                report_entries[i].deferred = true;
                report_entries[i].error = Some(CHILD_SETTLEMENT_PENDING);
                should_quarantine = true;
            } else {
                let step_secs = if remaining_secs >= 2 {
                    2
                } else {
                    remaining_secs
                };
                let step_budget = std::time::Duration::from_secs(step_secs);

                match cmd.observe_local_children(step_budget) {
                    Ok(cmd_obs) => {
                        if cmd.is_quarantined() {
                            should_quarantine = true;
                        }
                        report_entries[i].command = Some(cmd_obs);
                    }
                    Err(e) => {
                        should_quarantine = true;
                        report_entries[i].error = Some(e);
                    }
                }
            }
        }

        if should_quarantine {
            self.quarantined = true;
        }

        Ok(NativeSupervisorObservation {
            entries: report_entries,
        })
    }
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

fn validate_error_str(err: Option<&str>) -> Result<(), &'static str> {
    if let Some(e) = err {
        if e == NATIVE_ATTACH_BOUNDS
            || e == INVALID_NATIVE_SCOPE
            || e == CHILD_WAIT_IO
            || e == CHILD_SETTLEMENT_PENDING
        {
            Ok(())
        } else {
            Err(INVALID_NATIVE_SCOPE)
        }
    } else {
        Ok(())
    }
}

fn is_lowercase_hex_char(c: u8) -> bool {
    c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
}

fn validate_hex32(s: &str) -> Result<(), &'static str> {
    if s.len() != 32 {
        return Err(INVALID_NATIVE_SCOPE);
    }
    for b in s.as_bytes() {
        if !is_lowercase_hex_char(*b) {
            return Err(INVALID_NATIVE_SCOPE);
        }
    }
    Ok(())
}

pub(super) fn validate_observation_report(
    report: &NativeSupervisorObservation,
) -> Result<(), &'static str> {
    let mut i = 0;
    while i < report.entries.len() {
        let entry = &report.entries[i];
        if entry.index != i {
            return Err(INVALID_NATIVE_SCOPE);
        }
        validate_hex32(&entry.nonce)?;

        let mut j = 0;
        while j < i {
            if report.entries[j].nonce == entry.nonce {
                return Err(INVALID_NATIVE_SCOPE);
            }
            j += 1;
        }

        validate_error_str(entry.error)?;

        if entry.command.is_some() {
            if entry.deferred || entry.error.is_some() {
                return Err(INVALID_NATIVE_SCOPE);
            }
        } else {
            if !entry.deferred && entry.error.is_none() {
                return Err(INVALID_NATIVE_SCOPE);
            }
            if entry.deferred && entry.error != Some(CHILD_SETTLEMENT_PENDING) {
                return Err(INVALID_NATIVE_SCOPE);
            }
        }

        if let Some(cmd) = &entry.command {
            let mut s_idx = 0;
            while s_idx < NATIVE_OBSERVATION_SETTLEMENT_SLOTS {
                let slot_opt = &cmd.slots[s_idx];
                let is_deferred = cmd.deferred[s_idx];
                let err_opt = cmd.errors[s_idx];

                validate_error_str(err_opt)?;

                if slot_opt.is_some() && (is_deferred || err_opt.is_some()) {
                    return Err(INVALID_NATIVE_SCOPE);
                }
                if is_deferred && err_opt.is_some() {
                    return Err(INVALID_NATIVE_SCOPE);
                }

                if let Some(slot) = slot_opt {
                    if slot.execution_authority {
                        return Err(INVALID_NATIVE_SCOPE);
                    }
                    if slot.signals_before_reap != 0 || slot.signals_after_reap != 0 {
                        return Err(INVALID_NATIVE_SCOPE);
                    }
                    if slot.child_pid == 0 {
                        return Err(INVALID_NATIVE_SCOPE);
                    }
                    validate_error_str(slot.error)?;
                    if !slot.child_reaped {
                        if slot.exit_code.is_some() {
                            return Err(INVALID_NATIVE_SCOPE);
                        }
                    } else {
                        if slot.error.is_some() {
                            return Err(INVALID_NATIVE_SCOPE);
                        }
                    }
                }

                s_idx += 1;
            }
        }

        i += 1;
    }

    Ok(())
}

fn build_slot_json(slot: &NativePendingChildSettlement) -> crate::json::JsonValue {
    let fields = vec![
        (
            String::from("child_pid"),
            crate::json::JsonValue::Number(slot.child_pid.to_string()),
        ),
        (
            String::from("child_reaped"),
            crate::json::JsonValue::Bool(slot.child_reaped),
        ),
        (
            String::from("exit_code"),
            match slot.exit_code {
                Some(ec) => crate::json::JsonValue::Number(ec.to_string()),
                None => crate::json::JsonValue::Null,
            },
        ),
        (
            String::from("signals_before_reap"),
            crate::json::JsonValue::Number(String::from("0")),
        ),
        (
            String::from("signals_after_reap"),
            crate::json::JsonValue::Number(String::from("0")),
        ),
        (
            String::from("error"),
            match slot.error {
                Some(e) => crate::json::JsonValue::String(String::from(e)),
                None => crate::json::JsonValue::Null,
            },
        ),
        (
            String::from("execution_authority"),
            crate::json::JsonValue::Bool(false),
        ),
    ];
    crate::json::JsonValue::Object(fields)
}

fn build_command_json(cmd: &NativeCommandObservation) -> crate::json::JsonValue {
    let mut fields = Vec::new();
    fields.push((
        String::from("execution_authority"),
        crate::json::JsonValue::Bool(false),
    ));

    let mut slots_arr = Vec::new();
    for slot_opt in cmd.slots.iter() {
        match slot_opt {
            Some(slot) => slots_arr.push(build_slot_json(slot)),
            None => slots_arr.push(crate::json::JsonValue::Null),
        }
    }
    fields.push((
        String::from("slots"),
        crate::json::JsonValue::Array(slots_arr),
    ));

    let mut def_arr = Vec::new();
    for &d in cmd.deferred.iter() {
        def_arr.push(crate::json::JsonValue::Bool(d));
    }
    fields.push((
        String::from("deferred"),
        crate::json::JsonValue::Array(def_arr),
    ));

    let mut err_arr = Vec::new();
    for &e in cmd.errors.iter() {
        match e {
            Some(err_str) => err_arr.push(crate::json::JsonValue::String(String::from(err_str))),
            None => err_arr.push(crate::json::JsonValue::Null),
        }
    }
    fields.push((
        String::from("errors"),
        crate::json::JsonValue::Array(err_arr),
    ));

    crate::json::JsonValue::Object(fields)
}

fn build_entry_json(entry: &NativeEntryObservation) -> crate::json::JsonValue {
    let fields = vec![
        (
            String::from("index"),
            crate::json::JsonValue::Number(entry.index.to_string()),
        ),
        (
            String::from("nonce"),
            crate::json::JsonValue::String(entry.nonce.clone()),
        ),
        (
            String::from("deferred"),
            crate::json::JsonValue::Bool(entry.deferred),
        ),
        (
            String::from("error"),
            match entry.error {
                Some(e) => crate::json::JsonValue::String(String::from(e)),
                None => crate::json::JsonValue::Null,
            },
        ),
        (
            String::from("execution_authority"),
            crate::json::JsonValue::Bool(false),
        ),
        (
            String::from("command"),
            match &entry.command {
                Some(cmd) => build_command_json(cmd),
                None => crate::json::JsonValue::Null,
            },
        ),
    ];
    crate::json::JsonValue::Object(fields)
}

pub(crate) fn native_observation_json(
    report: &NativeSupervisorObservation,
) -> Result<String, &'static str> {
    validate_observation_report(report)?;

    let mut entries_arr = Vec::new();
    for entry in report.entries.iter() {
        entries_arr.push(build_entry_json(entry));
    }

    let root_fields = vec![
        (
            String::from("schema_version"),
            crate::json::JsonValue::Number(String::from("1")),
        ),
        (
            String::from("execution_authority"),
            crate::json::JsonValue::Bool(false),
        ),
        (
            String::from("vm_quiescence_proved"),
            crate::json::JsonValue::Bool(false),
        ),
        (
            String::from("entries"),
            crate::json::JsonValue::Array(entries_arr),
        ),
    ];

    let root_val = crate::json::JsonValue::Object(root_fields);
    let s = crate::json::stringify(&root_val);

    if s.len() > 524288 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    Ok(s)
}

fn validate_record_leaf(leaf: &str) -> Result<(), &'static str> {
    if leaf.len() != 56 {
        return Err(INVALID_NATIVE_SCOPE);
    }
    let bytes = leaf.as_bytes();
    let prefix = b"native-observation-";
    let suffix = b".json";

    let mut i = 0;
    while i < 19 {
        if bytes[i] != prefix[i] {
            return Err(INVALID_NATIVE_SCOPE);
        }
        i += 1;
    }

    while i < 51 {
        if !is_lowercase_hex_char(bytes[i]) {
            return Err(INVALID_NATIVE_SCOPE);
        }
        i += 1;
    }

    let mut j = 0;
    while j < 5 {
        if bytes[51 + j] != suffix[j] {
            return Err(INVALID_NATIVE_SCOPE);
        }
        j += 1;
    }

    Ok(())
}

pub(crate) fn native_observation_record(
    report: &NativeSupervisorObservation,
    journal: &crate::native_fs::Root,
    leaf: &str,
) -> Result<crate::native_fs::FileSnapshot, &'static str> {
    validate_record_leaf(leaf)?;
    let json_str = native_observation_json(report)?;

    if journal.verify_visible_root().is_err() {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let snapshot = match journal.create(leaf, json_str.as_bytes(), 0o400) {
        Ok(s) => s,
        Err(_) => return Err(INVALID_NATIVE_SCOPE),
    };

    let read_opt = match journal.read(leaf, 524288) {
        Ok(opt) => opt,
        Err(_) => return Err(INVALID_NATIVE_SCOPE),
    };

    let read_snap = match read_opt {
        Some(s) => s,
        None => return Err(INVALID_NATIVE_SCOPE),
    };

    if journal.verify_visible_root().is_err() {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if (snapshot.mode & 0o7777) != 0o400 {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if read_snap.bytes != json_str.as_bytes() {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if read_snap.bytes != snapshot.bytes
        || read_snap.sha256 != snapshot.sha256
        || read_snap.mode != snapshot.mode
        || read_snap.dev != snapshot.dev
        || read_snap.inode != snapshot.inode
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    Ok(snapshot)
}
