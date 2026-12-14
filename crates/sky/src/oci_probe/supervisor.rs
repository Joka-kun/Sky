// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::attach::{
    CANCELLED, NATIVE_ATTACH_BOUNDS, NATIVE_OBSERVATION_SETTLEMENT_SLOTS, check_argv_bounds,
    check_context_bounds,
};
use super::cleanup::INVALID_NATIVE_SCOPE;
use super::creation::validate_task_bounds;
use super::receipt::native_command_receipt_from_capture;
use super::stage::{
    NativeStageFile, NativeStagedRunCapture, NativeStagedRunRequest, check_root_meta,
    is_component_disjoint, native_stage_prepare, native_staged_run_collect,
    validate_raw_lexical_path,
};
use super::{Capture, valid_home};

pub(crate) struct NativePendingChildSettlement {
    pub(super) child_pid: u32,
    pub(super) child_reaped: bool,
    pub(super) exit_code: Option<i32>,
    pub(super) signals_before_reap: u32,
    pub(super) signals_after_reap: u32,
    pub(super) error: Option<&'static str>,
    pub(super) execution_authority: bool,
}

impl NativePendingChildSettlement {
    pub(crate) fn child_reaped(&self) -> bool {
        self.child_reaped
    }

    pub(crate) fn signals_before_reap(&self) -> u32 {
        self.signals_before_reap
    }

    pub(crate) fn signals_after_reap(&self) -> u32 {
        0
    }

    pub(crate) fn error(&self) -> Option<&'static str> {
        self.error
    }
}

pub(crate) fn native_pending_child_settle(
    capture: &mut Capture,
    budget: std::time::Duration,
) -> Result<NativePendingChildSettlement, &'static str> {
    const NATIVE_ATTACH_BOUNDS: &str = "NATIVE_ATTACH_BOUNDS";
    const INVALID_NATIVE_SCOPE: &str = "INVALID_NATIVE_SCOPE";
    const CHILD_WAIT_IO: &str = "CHILD_WAIT_IO";
    const CHILD_SIGNAL_IO: &str = "CHILD_SIGNAL_IO";
    const CHILD_SETTLEMENT_PENDING: &str = "CHILD_SETTLEMENT_PENDING";

    let subsec = budget.subsec_nanos();
    let secs = budget.as_secs();
    if subsec != 0 || !(1..=10).contains(&secs) {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if capture.stdout.len() > 65536 || capture.stderr.len() > 65536 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if !capture.wall_seconds.is_finite()
        || capture.wall_seconds < 0.0
        || capture.wall_seconds > 3600.0
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if capture.child_reaped || capture.signals_after_reap != 0 {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let child = match capture.unreaped_child.as_mut() {
        Some(c) => c,
        None => return Err(INVALID_NATIVE_SCOPE),
    };

    let started = std::time::Instant::now();
    let child_pid = child.id();

    let mut record = NativePendingChildSettlement {
        child_pid,
        child_reaped: false,
        exit_code: None,
        signals_before_reap: 0,
        signals_after_reap: 0,
        error: None,
        execution_authority: false,
    };

    match child.try_wait() {
        Ok(Some(status)) => {
            record.child_reaped = true;
            record.exit_code = status.code();
            return Ok(record);
        }
        Ok(None) => {}
        Err(_) => {
            record.error = Some(CHILD_WAIT_IO);
            return Ok(record);
        }
    }

    match child.kill() {
        Ok(()) => {
            record.signals_before_reap = 1;
        }
        Err(_) => {
            record.error = Some(CHILD_SIGNAL_IO);
            return Ok(record);
        }
    }

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                record.child_reaped = true;
                record.exit_code = status.code();
                return Ok(record);
            }
            Ok(None) => {}
            Err(_) => {
                record.error = Some(CHILD_WAIT_IO);
                return Ok(record);
            }
        }

        let elapsed = started.elapsed();
        if elapsed >= budget {
            record.error = Some(CHILD_SETTLEMENT_PENDING);
            return Ok(record);
        }

        let remaining = budget - elapsed;
        let sleep_duration = if remaining < std::time::Duration::from_millis(20) {
            remaining
        } else {
            std::time::Duration::from_millis(20)
        };
        std::thread::sleep(sleep_duration);
    }
}

// Sky by NEXCORE · Created by Teo / Copyright (c) 2026 Teo / SPDX-License-Identifier: MPL-2.0

pub(crate) struct NativeManagedCommand<'root> {
    pub(super) capture: NativeStagedRunCapture<'root>,
    pub(super) receipt: Option<crate::command::CommandReceipt>,
    pub(super) error: Option<&'static str>,
    pub(super) quarantined: bool,
    local_attempted: [bool; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
    local_settlements: [Option<NativePendingChildSettlement>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
    local_errors: [Option<&'static str>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
}

impl<'root> NativeManagedCommand<'root> {
    pub(crate) fn capture(&self) -> &NativeStagedRunCapture<'root> {
        &self.capture
    }

    pub(crate) fn receipt(&self) -> Option<&crate::command::CommandReceipt> {
        self.receipt.as_ref()
    }

    pub(crate) fn error(&self) -> Option<&'static str> {
        self.error
    }

    pub(crate) fn is_quarantined(&self) -> bool {
        self.quarantined
    }

    pub(crate) fn settle_local_children(
        &mut self,
        total_budget: std::time::Duration,
    ) -> Result<(), &'static str> {
        const NATIVE_ATTACH_BOUNDS: &str = "NATIVE_ATTACH_BOUNDS";
        const INVALID_NATIVE_SCOPE: &str = "INVALID_NATIVE_SCOPE";
        const CHILD_SETTLEMENT_PENDING: &str = "CHILD_SETTLEMENT_PENDING";

        let subsec = total_budget.subsec_nanos();
        let total_secs = total_budget.as_secs();
        if subsec != 0 || !(1..=10).contains(&total_secs) {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let start = std::time::Instant::now();

        // Enumerate slots and check bounds before any child effects or observations.
        // Fixed slot ordering 0..36:
        // 0: bootstrap.boot (capture.boot)
        // 1: creation.boot_capture
        // 2: creation.create_capture
        // 3..7: initialization init_capture, image_capture, initialized_capture, spec_capture, boot_capture
        // 8: attach.gate.capture
        // 9..24: inspections[0..16]
        // 25: attach.spec_capture
        // 26: attach.boot_capture
        // 27..31: task.cleanup boot_before, remove, exists, cgroup_absent, boot_after
        // 32..36: creation_task.safety_cleanup same five

        // Phase 1: validate bounds and scope validity for all present slots.
        // We write helper closure or iterative inspection on mutable borrows of capture slots.
        // Let's implement slot references inspection.
        let mut any_pending_child = false;

        // We can inspect all present slots in order.
        let (task_opt, boot_opt) = (&mut self.capture.task, &mut self.capture.boot);

        // Helper macro or loop? In pure Rust without macros, we can inspect each one directly.
        // Let's gather mutable references to captures in fixed order.
        // Notice we need safe mutable borrowing without multiple borrows.
        // With standard pattern matching:
        let mut slots: [Option<&mut Capture>; NATIVE_OBSERVATION_SETTLEMENT_SLOTS] =
            std::array::from_fn(|_| None);

        slots[0] = boot_opt.as_mut();

        if let Some(task) = task_opt.as_mut() {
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

        // Validate all present slots
        for slot in slots.iter() {
            if let Some(cap) = slot.as_ref() {
                if cap.stdout.len() > 65536 || cap.stderr.len() > 65536 {
                    return Err(NATIVE_ATTACH_BOUNDS);
                }
                if !cap.wall_seconds.is_finite()
                    || cap.wall_seconds < 0.0
                    || cap.wall_seconds > 3600.0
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

        // "For any original pending Child Some, BEFORE any child effect make quarantine true, clear cached receipt, and if original error None set INVALID_NATIVE_SCOPE."
        if any_pending_child {
            self.quarantined = true;
            self.receipt = None;
            if self.error.is_none() {
                self.error = Some(INVALID_NATIVE_SCOPE);
            }
        }

        // Process each slot
        for (idx, slot) in slots.iter_mut().enumerate() {
            let cap = match slot.take() {
                Some(c) => c,
                None => continue,
            };

            // Existing slots with Child None do not get a fake local settlement or attempted marker
            if cap.unreaped_child.is_none() {
                continue;
            }

            // Repeated teardown of already-attempted slots never signals/waits/replaces saved results; inspect nothing beyond admission metadata.
            if self.local_attempted[idx] {
                continue;
            }

            let elapsed = start.elapsed();
            if elapsed >= total_budget {
                self.local_errors[idx] = Some(CHILD_SETTLEMENT_PENDING);
                return Ok(());
            }

            let remaining_duration = total_budget - elapsed;
            let remaining_secs = remaining_duration.as_secs();

            if remaining_secs < 1 {
                self.local_errors[idx] = Some(CHILD_SETTLEMENT_PENDING);
                return Ok(());
            }

            let budget_secs = if remaining_secs >= 2 { 2 } else { 1 };
            let step_budget = std::time::Duration::from_secs(budget_secs);

            // For each new invocation clear its earlier deferred local_errors then save exact result.
            self.local_errors[idx] = None;
            self.local_attempted[idx] = true;

            match native_pending_child_settle(cap, step_budget) {
                Ok(settlement) => {
                    self.local_settlements[idx] = Some(settlement);
                }
                Err(err) => {
                    self.local_errors[idx] = Some(err);
                }
            }
        }

        Ok(())
    }
}

pub(crate) fn native_managed_command_from_capture<'root>(
    capture: NativeStagedRunCapture<'root>,
    home: &std::path::Path,
    context: &crate::oci_roles::Context<'_>,
    argv: &[&str],
    seccomp_digest: &str,
    attach_budget: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> NativeManagedCommand<'root> {
    let mut command = NativeManagedCommand {
        capture,
        receipt: None,
        error: None,
        quarantined: true,
        local_attempted: [false; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
        local_settlements: std::array::from_fn(|_| None),
        local_errors: [None; NATIVE_OBSERVATION_SETTLEMENT_SLOTS],
    };

    match native_command_receipt_from_capture(
        &command.capture,
        home,
        context,
        argv,
        seccomp_digest,
        attach_budget,
        cancel,
    ) {
        Ok(receipt) => {
            command.receipt = Some(receipt);
            command.quarantined = false;
        }
        Err(err) => {
            command.error = Some(err);
            command.quarantined = true;
        }
    }

    command
}

// Sky by NEXCORE · Created by Teo / Copyright (c) 2026 Teo / SPDX-License-Identifier: MPL-2.0

pub(crate) struct NativeCommandEntry<'root> {
    nonce: String,
    pub(super) command: Option<NativeManagedCommand<'root>>,
    pub(super) error: Option<&'static str>,
}

impl<'root> NativeCommandEntry<'root> {
    pub(crate) fn nonce(&self) -> &str {
        &self.nonce
    }

    pub(crate) fn command(&self) -> Option<&NativeManagedCommand<'root>> {
        self.command.as_ref()
    }

    pub(crate) fn error(&self) -> Option<&'static str> {
        self.error
    }
}

pub(crate) struct NativeCommandSupervisor<'root> {
    source: &'root crate::native_fs::Root,
    shared: &'root crate::native_fs::Root,
    journal: &'root crate::native_fs::Root,
    home: std::path::PathBuf,
    pub(super) entries: Vec<NativeCommandEntry<'root>>,
    pub(super) capacity: usize,
    pub(super) quarantined: bool,
}

impl<'root> NativeCommandSupervisor<'root> {
    pub(crate) fn open(
        source: &'root crate::native_fs::Root,
        shared: &'root crate::native_fs::Root,
        journal: &'root crate::native_fs::Root,
        home: &std::path::Path,
        capacity: usize,
    ) -> Result<Self, &'static str> {
        if capacity != 0 && !(1..=64).contains(&capacity) {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        validate_raw_lexical_path(home)?;
        if !valid_home(home) {
            return Err(INVALID_NATIVE_SCOPE);
        }

        validate_raw_lexical_path(&source.path)?;
        validate_raw_lexical_path(&shared.path)?;
        validate_raw_lexical_path(&journal.path)?;

        if source.verify_visible_root().is_err()
            || shared.verify_visible_root().is_err()
            || journal.verify_visible_root().is_err()
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if !is_component_disjoint(&source.path, &shared.path)
            || !is_component_disjoint(&source.path, &journal.path)
            || !is_component_disjoint(&shared.path, &journal.path)
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if (source.dev == shared.dev && source.inode == shared.inode)
            || (source.dev == journal.dev && source.inode == journal.inode)
            || (shared.dev == journal.dev && shared.inode == journal.inode)
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let mut entries = Vec::new();
        if entries.try_reserve_exact(capacity).is_err() {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        Ok(NativeCommandSupervisor {
            source,
            shared,
            journal,
            home: home.to_path_buf(),
            entries,
            capacity,
            quarantined: false,
        })
    }

    pub(crate) fn entries(&self) -> &[NativeCommandEntry<'root>] {
        &self.entries
    }

    pub(crate) fn is_quarantined(&self) -> bool {
        if self.quarantined {
            return true;
        }
        for entry in &self.entries {
            if entry.error.is_some() {
                return true;
            }
            match &entry.command {
                Some(cmd) => {
                    if cmd.is_quarantined() {
                        return true;
                    }
                }
                None => return true,
            }
        }
        false
    }

    pub(crate) fn run_selected(
        &mut self,
        row: &crate::sealed::PolicyRow,
        context: &crate::oci_roles::Context<'_>,
        files: &[NativeStageFile<'_>],
        seccomp_digest: &str,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<usize, &'static str> {
        if self.is_quarantined() {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if self.capacity != 0 && self.entries.len() >= self.capacity {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(CANCELLED);
        }

        if row.id != context.check_id {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if row.cwd != "." {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if row.timeout != context.timeout_seconds {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if row.timeout < 40 || row.timeout > 120 {
            return Err(INVALID_NATIVE_SCOPE);
        }
        if row.argv.is_empty() {
            return Err(INVALID_NATIVE_SCOPE);
        }

        let mapped_exec = match row.argv[0].as_str() {
            "cargo" | "/usr/local/cargo/bin/cargo"
                if context.image.starts_with("docker.io/library/rust@sha256:") =>
            {
                "/usr/local/cargo/bin/cargo"
            }
            "rustc" | "/usr/local/cargo/bin/rustc"
                if context.image.starts_with("docker.io/library/rust@sha256:") =>
            {
                "/usr/local/cargo/bin/rustc"
            }
            "python3" | "/usr/bin/python3" | "/usr/local/bin/python3"
                if context
                    .image
                    .starts_with("docker.io/library/python@sha256:") =>
            {
                "/usr/local/bin/python3"
            }
            "node" | "/usr/bin/node" | "/usr/local/bin/node"
                if context.image.starts_with("docker.io/library/node@sha256:") =>
            {
                "/usr/local/bin/node"
            }
            _ => return Err(INVALID_NATIVE_SCOPE),
        };

        for entry in &self.entries {
            if entry.nonce == context.nonce {
                return Err(INVALID_NATIVE_SCOPE);
            }
        }

        check_context_bounds(context)?;

        let mut normalized_argv_vec: Vec<&str> = Vec::with_capacity(row.argv.len());
        normalized_argv_vec.push(mapped_exec);
        for arg in &row.argv[1..] {
            normalized_argv_vec.push(arg.as_str());
        }
        let normalized_argv = normalized_argv_vec.as_slice();

        check_argv_bounds(normalized_argv)?;

        let attach_budget = std::time::Duration::from_secs(row.timeout - 5);
        validate_task_bounds(row.timeout, seccomp_digest, attach_budget)?;

        if crate::oci_roles::plan_with_budget(
            context,
            crate::oci_roles::Role::Create {
                argv: normalized_argv,
            },
        )
        .is_err()
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        validate_raw_lexical_path(&self.home)?;
        if !valid_home(&self.home) {
            return Err(INVALID_NATIVE_SCOPE);
        }

        validate_raw_lexical_path(&self.source.path)?;
        validate_raw_lexical_path(&self.shared.path)?;
        validate_raw_lexical_path(&self.journal.path)?;

        if self.source.verify_visible_root().is_err()
            || self.shared.verify_visible_root().is_err()
            || self.journal.verify_visible_root().is_err()
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        check_root_meta(self.source, context.host_uid, context.host_gid, false)?;
        check_root_meta(self.shared, context.host_uid, context.host_gid, true)?;
        check_root_meta(self.journal, context.host_uid, context.host_gid, true)?;

        if !is_component_disjoint(&self.source.path, &self.shared.path)
            || !is_component_disjoint(&self.source.path, &self.journal.path)
            || !is_component_disjoint(&self.shared.path, &self.journal.path)
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        if (self.source.dev == self.shared.dev && self.source.inode == self.shared.inode)
            || (self.source.dev == self.journal.dev && self.source.inode == self.journal.inode)
            || (self.shared.dev == self.journal.dev && self.shared.inode == self.journal.inode)
        {
            return Err(INVALID_NATIVE_SCOPE);
        }

        match self.shared.path.to_str() {
            Some(s) => {
                if s != context.host_stage {
                    return Err(INVALID_NATIVE_SCOPE);
                }
            }
            None => return Err(INVALID_NATIVE_SCOPE),
        }

        let _stage_guard = crate::native_stage_lock::acquire(self.shared, cancel)?;

        let owned_nonce = context.nonce.to_string();
        let entry_idx = self.entries.len();
        self.entries.push(NativeCommandEntry {
            nonce: owned_nonce,
            command: None,
            error: None,
        });
        self.quarantined = true;

        let entry_ref = match self.entries.last_mut() {
            Some(e) => e,
            None => return Err(INVALID_NATIVE_SCOPE),
        };

        let staged_snapshot = match native_stage_prepare(
            self.source,
            self.shared,
            &self.home,
            context,
            normalized_argv,
            files,
        ) {
            Ok(snap) => snap,
            Err(e) => {
                entry_ref.error = Some(e);
                self.quarantined = true;
                return Err(e);
            }
        };

        let run_req = NativeStagedRunRequest {
            journal: self.journal,
            home: &self.home,
            context,
            argv: normalized_argv,
            seccomp_digest,
            attach_budget,
            cancel,
        };

        let capture = native_staged_run_collect(staged_snapshot, &run_req);
        let managed_cmd = native_managed_command_from_capture(
            capture,
            &self.home,
            context,
            normalized_argv,
            seccomp_digest,
            attach_budget,
            cancel,
        );

        let cmd_error = managed_cmd.error();
        let cmd_quarantined = managed_cmd.is_quarantined();

        entry_ref.error = cmd_error;
        entry_ref.command = Some(managed_cmd);

        self.quarantined = !(cmd_error.is_none() && !cmd_quarantined);

        Ok(entry_idx)
    }

    pub(crate) fn settle_local_children(
        &mut self,
        total_budget: std::time::Duration,
    ) -> Result<(), &'static str> {
        let total_secs = total_budget.as_secs();
        if !(1..=10).contains(&total_secs) || total_budget.subsec_nanos() != 0 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }

        let start = std::time::Instant::now();

        for entry in &mut self.entries {
            if let Some(cmd) = &mut entry.command {
                let elapsed = start.elapsed();
                if elapsed >= total_budget {
                    self.quarantined = true;
                    return Ok(());
                }
                let remaining = total_budget - elapsed;
                let remaining_whole_secs = remaining.as_secs();
                if remaining_whole_secs < 1 {
                    self.quarantined = true;
                    return Ok(());
                }
                let step_secs = if remaining_whole_secs >= 2 { 2 } else { 1 };
                let step_budget = std::time::Duration::from_secs(step_secs);

                let res = cmd.settle_local_children(step_budget);
                if cmd.is_quarantined() {
                    self.quarantined = true;
                }
                match res {
                    Ok(()) => {
                        if entry.error.is_none()
                            && let Some(err) = cmd.error()
                        {
                            entry.error = Some(err);
                            self.quarantined = true;
                        }
                    }
                    Err(e) => {
                        self.quarantined = true;
                        if entry.error.is_none() {
                            entry.error = Some(e);
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub(super) const CHILD_WAIT_IO: &str = "CHILD_WAIT_IO";
pub(super) const CHILD_SETTLEMENT_PENDING: &str = "CHILD_SETTLEMENT_PENDING";

pub(crate) fn native_pending_child_observe(
    capture: &mut Capture,
    budget: std::time::Duration,
) -> Result<NativePendingChildSettlement, &'static str> {
    if budget.subsec_nanos() != 0 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let secs = budget.as_secs();
    if !(1..=10).contains(&secs) {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if capture.stdout.len() > 65536 || capture.stderr.len() > 65536 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if !capture.wall_seconds.is_finite()
        || capture.wall_seconds < 0.0
        || capture.wall_seconds > 3600.0
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if capture.child_reaped || capture.signals_after_reap != 0 {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let child = match capture.unreaped_child.as_mut() {
        Some(c) => c,
        None => return Err(INVALID_NATIVE_SCOPE),
    };

    let child_pid = child.id();
    let mut settlement = NativePendingChildSettlement {
        child_pid,
        child_reaped: false,
        exit_code: None,
        signals_before_reap: 0,
        signals_after_reap: 0,
        error: None,
        execution_authority: false,
    };

    let start = std::time::Instant::now();

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                settlement.child_reaped = true;
                settlement.exit_code = status.code();
                settlement.error = None;
                return Ok(settlement);
            }
            Ok(None) => {
                let elapsed = start.elapsed();
                if elapsed >= budget {
                    settlement.child_reaped = false;
                    settlement.exit_code = None;
                    settlement.error = Some(CHILD_SETTLEMENT_PENDING);
                    return Ok(settlement);
                }
                let remaining = budget - elapsed;
                let sleep_duration = if remaining < std::time::Duration::from_millis(20) {
                    remaining
                } else {
                    std::time::Duration::from_millis(20)
                };
                std::thread::sleep(sleep_duration);
            }
            Err(_) => {
                settlement.child_reaped = false;
                settlement.exit_code = None;
                settlement.error = Some(CHILD_WAIT_IO);
                return Ok(settlement);
            }
        }
    }
}
