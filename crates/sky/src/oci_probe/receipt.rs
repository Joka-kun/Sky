// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::attach::{
    CANCELLED, INVALID_NATIVE_ATTACH, NATIVE_ATTACH_BOUNDS, NativeAttachRequest,
    STALE_NATIVE_ATTACH, check_argv_bounds, check_boot_uuid, check_capture_bounds,
    check_capture_metadata, check_context_bounds, native_attach_barrier_validate_with_budget,
};
use super::cleanup::{INVALID_NATIVE_SCOPE, native_scope_bind, native_scope_cleanup_validate};
use super::creation::{native_creation_attempt_verify, validate_task_bounds};
use super::scope::{
    NativeCreatedScopeRequest, native_created_scope_bind, native_created_scope_cleanup_validate,
};
use super::stage::{NativeStagedRunCapture, check_staged_run_currentness};
use super::{Capture, CaptureStatus, valid_home};

pub(crate) fn native_command_capture_to_receipt(
    capture: &Capture,
    attach_budget: std::time::Duration,
) -> Result<crate::command::CommandReceipt, &'static str> {
    // Before ANY allocation or output conversion, admit:
    // 1. integer attach_budget in 35..=3595 seconds, no subsecond part
    let budget_secs = attach_budget.as_secs();
    if attach_budget.subsec_nanos() != 0 || !(35..=3595).contains(&budget_secs) {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    // 2. each stdout/stderr <= 65536 bytes
    if capture.stdout.len() > 65536 || capture.stderr.len() > 65536 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    // 3. finite wall_seconds >= 0 and <= attach_budget.as_secs_f64() + 1.0
    if !capture.wall_seconds.is_finite()
        || capture.wall_seconds < 0.0
        || capture.wall_seconds > attach_budget.as_secs_f64() + 1.0
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    // 4. actual child_reaped and pipes_closed true; unreaped_child None; signals_after_reap=0; signals_before_reap <=1; scope_cleanup_verified false
    if !capture.child_reaped
        || !capture.pipes_closed
        || capture.unreaped_child.is_some()
        || capture.signals_after_reap != 0
        || capture.signals_before_reap > 1
        || capture.scope_cleanup_verified
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    // Status mapping and status-specific admission:
    // Invalid ownership checks apply even to Cancelled.
    let (timed_out, output_truncated) = match capture.status {
        CaptureStatus::Completed => {
            if !capture.output_complete || capture.signals_before_reap != 0 {
                return Err(INVALID_NATIVE_SCOPE);
            }
            (false, false)
        }
        CaptureStatus::TimedOut => {
            if capture.output_complete {
                return Err(INVALID_NATIVE_SCOPE);
            }
            (true, false)
        }
        CaptureStatus::OutputLimit => {
            if capture.output_complete
                || (capture.stdout.len() != 65536 && capture.stderr.len() != 65536)
            {
                return Err(INVALID_NATIVE_SCOPE);
            }
            (false, true)
        }
        CaptureStatus::Cancelled => {
            return Err(CANCELLED);
        }
        CaptureStatus::IoError | CaptureStatus::Uncertain => {
            return Err(INVALID_NATIVE_SCOPE);
        }
    };

    Ok(crate::command::CommandReceipt {
        exit_code: capture.exit_code,
        timed_out,
        wall_seconds: capture.wall_seconds,
        stdout: process_output(&capture.stdout),
        stderr: process_output(&capture.stderr),
        output_truncated,
    })
}

fn process_output(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).chars().take(12000).collect()
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

fn hex64(s: &str) -> bool {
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

pub(super) fn boot_uuid(out: &[u8]) -> Result<&[u8], &'static str> {
    check_boot_uuid(out)?;
    if out.len() == 37 {
        Ok(&out[..36])
    } else if out.len() == 36 {
        Ok(out)
    } else {
        Err(INVALID_NATIVE_ATTACH)
    }
}

fn chk_obs(c: &Capture) -> Result<(), &'static str> {
    check_capture_bounds(c)?;
    if !c.wall_seconds.is_finite() || c.wall_seconds < 0.0 || c.wall_seconds > 3600.0 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if c.unreaped_child.is_some()
        || !c.child_reaped
        || !c.pipes_closed
        || c.signals_after_reap != 0
        || c.scope_cleanup_verified
    {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if c.status == CaptureStatus::IoError
        || c.status == CaptureStatus::Uncertain
        || c.status == CaptureStatus::Cancelled
    {
        return Err(INVALID_NATIVE_SCOPE);
    }
    Ok(())
}

fn chk_fs_rec(
    n: &str,
    jp: &std::path::Path,
    sp: &std::path::Path,
    bu: &str,
    r: &crate::native_fs::FileSnapshot,
) -> Result<(), &'static str> {
    if n.is_empty() || n.len() > 256 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let j = jp.as_os_str().as_encoded_bytes();
    if j.is_empty() || j.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let s = sp.as_os_str().as_encoded_bytes();
    if s.is_empty() || s.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if bu.len() != 36 || r.bytes.is_empty() || r.bytes.len() > 65536 || r.sha256.len() != 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    Ok(())
}

fn validate_stage_snapshot(
    stg: &super::stage::NativeStageSnapshot<'_>,
) -> Result<(), &'static str> {
    let n_p = stg.selected_paths.len();
    if !(1..=1023).contains(&n_p)
        || stg.original_snapshots.len() != n_p
        || stg.copied_snapshots.len() != n_p
        || !hex64(&stg.content_digest)
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let mut sum_o: usize = 0;
    let mut sum_c: usize = 0;
    let mut prev_p: Option<&str> = None;
    for i in 0..n_p {
        let p = &stg.selected_paths[i];
        if p.is_empty() || p.len() > 1024 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        if let Some(pr) = prev_p
            && pr >= p.as_str()
        {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        prev_p = Some(p.as_str());

        let og = &stg.original_snapshots[i];
        let cp = &stg.copied_snapshots[i];
        if og.bytes.len() > 4194304 || cp.bytes.len() > 4194304 || og.mode > 0o777 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        sum_o = sum_o
            .checked_add(og.bytes.len())
            .ok_or(NATIVE_ATTACH_BOUNDS)?;
        sum_c = sum_c
            .checked_add(cp.bytes.len())
            .ok_or(NATIVE_ATTACH_BOUNDS)?;
    }
    if sum_o > 16777216 || sum_c > 16777216 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let files = stg
        .selected_paths
        .iter()
        .map(String::as_str)
        .zip(&stg.original_snapshots);
    if super::stage::selected_stage_digest(files) != stg.content_digest {
        return Err(INVALID_NATIVE_SCOPE);
    }
    Ok(())
}

pub(crate) fn native_command_receipt_from_capture(
    capture: &NativeStagedRunCapture<'_>,
    home: &std::path::Path,
    context: &crate::oci_roles::Context<'_>,
    argv: &[&str],
    seccomp_digest: &str,
    attach_budget: std::time::Duration,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<crate::command::CommandReceipt, &'static str> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CANCELLED);
    }

    check_context_bounds(context)?;
    check_argv_bounds(argv)?;
    validate_task_bounds(context.timeout_seconds, seccomp_digest, attach_budget)?;

    let home_enc = home.as_os_str().as_encoded_bytes();
    if home_enc.is_empty() || home_enc.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if !valid_home(home) {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if capture.error.is_some() || capture.pending_attempt.is_some() {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let stored = capture.stored.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let connected = capture.connected.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let host = capture.host.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let boot_bs = capture.boot.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let intent = capture.intent.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let attempt_record = capture
        .attempt_record
        .as_ref()
        .ok_or(INVALID_NATIVE_SCOPE)?;
    let outer = capture.task.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;

    if outer.creation.error.is_some()
        || outer.scope_error.is_some()
        || outer.task_error.is_some()
        || outer.safety_cleanup_error.is_some()
        || outer.recovered_scope.is_some()
        || outer.safety_cleanup.is_some()
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let task = outer.task.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    if task.initialization_error.is_some()
        || task.attach_error.is_some()
        || task.cleanup_error.is_some()
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let init = task.initialization.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let owned_att = task.attach.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let cleanup = task.cleanup.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;

    if !init.ready || init.error.is_some() {
        return Err(INVALID_NATIVE_SCOPE);
    }
    let init_host = init.fresh_host.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let init_spec = init.spec.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let init_snap = init.initialized.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let init_cap = init.init_capture.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let init_img = init.image_capture.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let init_init = init
        .initialized_capture
        .as_ref()
        .ok_or(INVALID_NATIVE_SCOPE)?;
    let init_spec_cap = init.spec_capture.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let init_boot_cap = init.boot_capture.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;

    let att = &owned_att.attach;
    if att.barrier_error.is_some()
        || att.gate.barrier_calls != 1
        || att.gate.gate_write_attempts != 1
        || !att.gate.gate_released
    {
        return Err(INVALID_NATIVE_SCOPE);
    }
    let att_run = att.running.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let att_spec = att.spec_capture.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let att_boot = att.boot_capture.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let sc_run = owned_att.scope.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let insp0 = att.inspections[0].as_ref().ok_or(INVALID_NATIVE_SCOPE)?;

    if !cleanup.cleanup_verified || cleanup.error.is_some() {
        return Err(INVALID_NATIVE_SCOPE);
    }
    let cl_host = cleanup.fresh_host.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let cl_bb = cleanup.boot_before.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let cl_rm = cleanup.remove.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let cl_ex = cleanup.exists.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let cl_cg = cleanup.cgroup_absent.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let cl_ba = cleanup.boot_after.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;

    let cr = &outer.creation;
    let cr_boot = cr.boot_capture.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let cr_cap = cr.create_capture.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
    let sc_cr = cr.scope.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;

    for c in [
        boot_bs,
        cr_boot,
        cr_cap,
        init_cap,
        init_img,
        init_init,
        init_spec_cap,
        init_boot_cap,
        &att.gate.capture,
        att_spec,
        att_boot,
        cl_bb,
        cl_ba,
        insp0,
        cl_rm,
        cl_ex,
        cl_cg,
    ] {
        chk_obs(c)?;
    }
    for insp in att.inspections[1..].iter().flatten() {
        chk_obs(insp)?;
    }

    chk_fs_rec(
        &intent.filename,
        &intent.journal_path,
        &intent.source_path,
        &intent.boot_uuid,
        &intent.record,
    )?;
    let ca = &cr.attempt;
    chk_fs_rec(
        &ca.filename,
        &ca.journal_path,
        &ca.source_path,
        &ca.boot_uuid,
        &ca.record,
    )?;
    if ca.intent_sha256.len() != 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if attempt_record.bytes.is_empty()
        || attempt_record.bytes.len() > 65536
        || attempt_record.sha256.len() != 64
        || attempt_record != &ca.record
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let bnd_sc = |cid: &str, nc: &str, cg: &str, bu: &str| -> Result<(), &'static str> {
        if cid.len() != 64 || nc.len() != 32 || cg.is_empty() || cg.len() > 256 || bu.len() != 36 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        Ok(())
    };
    bnd_sc(
        &sc_cr.cid,
        &sc_cr.nonce,
        &sc_cr.cgroup_path,
        &sc_cr.boot_uuid,
    )?;
    bnd_sc(
        &sc_run.cid,
        &sc_run.nonce,
        &sc_run.cgroup_path,
        &sc_run.boot_uuid,
    )?;

    let stg = &capture.stage;
    validate_stage_snapshot(stg)?;

    check_staged_run_currentness(
        stg,
        capture.journal,
        home,
        context,
        argv,
        super::stage::VmSnapshots {
            stored: Some(stored),
            connected: Some(connected),
            host: Some(host),
        },
    )?;
    cr.fresh_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    task.fresh_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    init_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    att.fresh_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    cl_host.verify_current().map_err(|_| STALE_NATIVE_ATTACH)?;

    native_creation_attempt_verify(
        super::creation::CreationRoots {
            journal: capture.journal,
            source: stg.source,
            home,
        },
        context,
        argv,
        boot_bs,
        intent,
        &cr.attempt,
        cancel,
    )?;

    let req_cr = NativeCreatedScopeRequest {
        home,
        context,
        argv,
        create_capture: cr_cap,
        boot_capture: cr_boot,
        stored,
        connected,
        host,
    };
    let reb_cr = native_created_scope_bind(&req_cr, &cr.fresh_host)?;
    if reb_cr.cid != sc_cr.cid
        || reb_cr.nonce != sc_cr.nonce
        || reb_cr.cgroup_path != sc_cr.cgroup_path
        || reb_cr.boot_uuid != sc_cr.boot_uuid
        || reb_cr.boundary_digest != sc_cr.boundary_digest
        || reb_cr.create_digest != sc_cr.create_digest
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let b_uuid = boot_uuid(&boot_bs.stdout)?;
    if sc_cr.boot_uuid.as_bytes() != b_uuid {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let init_exp = crate::oci_vm::OciInitExpected {
        cid: &reb_cr.cid,
        nonce: context.nonce,
        contract_digest: context.contract_digest,
        revision: context.revision,
        check_id: context.check_id,
        image: context.image,
        platform_digest: context.platform_digest,
        timeout_seconds: context.timeout_seconds,
        argv,
    };
    let spec_exp = crate::oci_vm::OciSpecExpected {
        cid: &reb_cr.cid,
        nonce: context.nonce,
        seccomp_digest,
        argv,
    };

    let reb_spec = crate::oci_vm::validate_oci_spec(init_spec_cap, &spec_exp)?;
    if !reb_spec.same_boundary(init_spec) {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let reb_init = crate::oci_vm::validate_initialized_container_with_budget(
        init_img, init_init, &reb_spec, &init_exp,
    )?;
    if !reb_init.same_boundary(init_snap) {
        return Err(INVALID_NATIVE_SCOPE);
    }

    for c in [
        init_cap,
        init_img,
        init_init,
        init_spec_cap,
        init_boot_cap,
        insp0,
        att_spec,
        att_boot,
        cl_bb,
    ] {
        check_capture_metadata(c)?;
    }
    for insp in att.inspections[1..].iter().flatten() {
        check_capture_metadata(insp)?;
    }

    let init_out_len = reb_cr.cid.len() + 1;
    if init_cap.stdout.len() != init_out_len
        || !init_cap.stdout.starts_with(reb_cr.cid.as_bytes())
        || init_cap.stdout[init_out_len - 1] != b'\n'
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let att_req = NativeAttachRequest {
        home,
        context,
        initialized_expected: &init_exp,
        spec_expected: &spec_exp,
        cid: &reb_cr.cid,
        argv,
        collector_timeout: attach_budget,
        image_capture: init_img,
        initialized_capture: init_init,
        original_spec_capture: init_spec_cap,
        original_boot_capture: init_boot_cap,
        initialized: init_snap,
        original_spec: init_spec,
        stored,
        connected,
        host,
        cancel,
    };

    let chosen_idx = att
        .inspections
        .iter()
        .rposition(|opt| opt.is_some())
        .ok_or(INVALID_NATIVE_SCOPE)?;
    for prev_opt in &att.inspections[..chosen_idx] {
        let prev_cap = prev_opt.as_ref().ok_or(INVALID_NATIVE_SCOPE)?;
        let intermediate_init = crate::oci_vm::validate_initialized_container_with_budget(
            init_img, prev_cap, &reb_spec, &init_exp,
        )?;
        if !intermediate_init.same_boundary(init_snap) {
            return Err(INVALID_NATIVE_SCOPE);
        }
    }
    let chosen = att.inspections[chosen_idx]
        .as_ref()
        .ok_or(INVALID_NATIVE_SCOPE)?;
    let reb_run = native_attach_barrier_validate_with_budget(
        &att_req,
        &att.fresh_host,
        chosen,
        att_spec,
        att_boot,
    )?;
    if !reb_run.same_boundary(att_run) {
        return Err(INVALID_NATIVE_SCOPE);
    }

    let reb_sc = native_scope_bind(&att_req, &att.fresh_host, chosen, att_spec, att_boot)?;
    if reb_sc.cid != sc_run.cid
        || reb_sc.nonce != sc_run.nonce
        || reb_sc.cgroup_path != sc_run.cgroup_path
        || reb_sc.boot_uuid != sc_run.boot_uuid
        || reb_sc.image_digest != sc_run.image_digest
        || reb_sc.initialized_digest != sc_run.initialized_digest
        || reb_sc.spec_digest != sc_run.spec_digest
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if reb_cr.cid != reb_sc.cid
        || reb_cr.nonce != reb_sc.nonce
        || reb_cr.cgroup_path != reb_sc.cgroup_path
        || reb_cr.boot_uuid != reb_sc.boot_uuid
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    if boot_uuid(&cl_bb.stdout)? != b_uuid
        || boot_uuid(&init_boot_cap.stdout)? != b_uuid
        || boot_uuid(&att_boot.stdout)? != b_uuid
        || boot_uuid(&cl_ba.stdout)? != b_uuid
    {
        return Err(INVALID_NATIVE_SCOPE);
    }

    native_created_scope_cleanup_validate(&reb_cr, cl_rm, cl_ex, cl_cg, cl_ba)?;
    native_scope_cleanup_validate(&reb_sc, cl_rm, cl_ex, cl_cg, cl_ba)?;

    check_staged_run_currentness(
        stg,
        capture.journal,
        home,
        context,
        argv,
        super::stage::VmSnapshots {
            stored: Some(stored),
            connected: Some(connected),
            host: Some(host),
        },
    )?;
    native_creation_attempt_verify(
        super::creation::CreationRoots {
            journal: capture.journal,
            source: stg.source,
            home,
        },
        context,
        argv,
        boot_bs,
        intent,
        &cr.attempt,
        cancel,
    )?;

    let receipt = native_command_capture_to_receipt(&att.gate.capture, attach_budget)?;

    check_staged_run_currentness(
        stg,
        capture.journal,
        home,
        context,
        argv,
        super::stage::VmSnapshots {
            stored: Some(stored),
            connected: Some(connected),
            host: Some(host),
        },
    )?;
    native_creation_attempt_verify(
        super::creation::CreationRoots {
            journal: capture.journal,
            source: stg.source,
            home,
        },
        context,
        argv,
        boot_bs,
        intent,
        &cr.attempt,
        cancel,
    )?;

    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CANCELLED);
    }

    Ok(receipt)
}
