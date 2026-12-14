// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "macos")]
use super::valid_home;
use super::{
    Capture, CaptureStatus, GateCapture, GuestRole, guest_probe, probe_container_inspect,
    probe_container_spec,
};

pub(crate) const NATIVE_ATTACH_BOUNDS: &str = "NATIVE_ATTACH_BOUNDS";
pub(crate) const INVALID_NATIVE_ATTACH: &str = "INVALID_NATIVE_ATTACH";
pub(crate) const STALE_NATIVE_ATTACH: &str = "STALE_NATIVE_ATTACH";
pub(crate) const CANCELLED: &str = "CANCELLED";
pub(crate) const UNSUPPORTED_PLATFORM: &str = "UNSUPPORTED_PLATFORM";

pub(crate) struct NativeAttachRequest<'a> {
    pub(crate) home: &'a std::path::Path,
    pub(crate) context: &'a crate::oci_roles::Context<'a>,
    pub(crate) initialized_expected: &'a crate::oci_vm::OciInitExpected<'a>,
    pub(crate) spec_expected: &'a crate::oci_vm::OciSpecExpected<'a>,
    pub(crate) cid: &'a str,
    pub(crate) argv: &'a [&'a str],
    pub(crate) collector_timeout: std::time::Duration,
    pub(crate) image_capture: &'a Capture,
    pub(crate) initialized_capture: &'a Capture,
    pub(crate) original_spec_capture: &'a Capture,
    pub(crate) original_boot_capture: &'a Capture,
    pub(crate) initialized: &'a crate::oci_vm::OciInitSnapshot,
    pub(crate) original_spec: &'a crate::oci_vm::OciSpecSnapshot,
    pub(crate) stored: &'a crate::oci_vm::StoredSnapshot,
    pub(crate) connected: &'a crate::oci_vm::ConnectedSnapshot,
    pub(crate) host: &'a crate::oci_vm::HostSnapshot,
    pub(crate) cancel: &'a std::sync::atomic::AtomicBool,
}

pub(super) fn check_argv_bounds(argv: &[&str]) -> Result<(), &'static str> {
    if argv.is_empty() || argv.len() > 32 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let mut sum: usize = 0;
    for arg in argv {
        if arg.is_empty() || arg.len() > 1024 {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        sum = sum.checked_add(arg.len()).ok_or(NATIVE_ATTACH_BOUNDS)?;
    }
    if sum > 8192 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    Ok(())
}

pub(super) fn check_context_bounds(
    context: &crate::oci_roles::Context<'_>,
) -> Result<(), &'static str> {
    if context.podman.is_empty()
        || context.podman.len() > 4096
        || context.host_stage.is_empty()
        || context.host_stage.len() > 4096
        || context.image.is_empty()
        || context.image.len() > 128
        || context.configured_stage.is_empty()
        || context.configured_stage.len() > 128
        || context.canonical_stage.is_empty()
        || context.canonical_stage.len() > 128
        || context.machine.is_empty()
        || context.machine.len() > 64
        || context.connection.is_empty()
        || context.connection.len() > 64
        || context.platform_digest.is_empty()
        || context.platform_digest.len() > 80
        || context.share_tag.is_empty()
        || context.share_tag.len() > 64
        || context.nonce.is_empty()
        || context.nonce.len() > 64
        || context.contract_digest.is_empty()
        || context.contract_digest.len() > 80
        || context.revision.is_empty()
        || context.revision.len() > 80
        || context.check_id.is_empty()
        || context.check_id.len() > 64
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    let fields = [
        context.podman,
        context.host_stage,
        context.image,
        context.configured_stage,
        context.canonical_stage,
        context.machine,
        context.connection,
        context.platform_digest,
        context.share_tag,
        context.nonce,
        context.contract_digest,
        context.revision,
        context.check_id,
    ];

    let mut total: usize = 0;
    for f in fields {
        total = total.checked_add(f.len()).ok_or(NATIVE_ATTACH_BOUNDS)?;
    }
    if total > 16384 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    Ok(())
}

pub(super) fn check_capture_bounds(c: &Capture) -> Result<(), &'static str> {
    if c.stdout.len() > 65536 || c.stderr.len() > 65536 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    Ok(())
}

pub(super) fn check_capture_metadata(c: &Capture) -> Result<(), &'static str> {
    if c.status != CaptureStatus::Completed {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if c.exit_code != Some(0) {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if !c.child_reaped || !c.pipes_closed || !c.output_complete {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if c.unreaped_child.is_some() {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if c.signals_before_reap != 0 || c.signals_after_reap != 0 {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if c.scope_cleanup_verified {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if !c.stderr.is_empty() {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if !c.wall_seconds.is_finite() || c.wall_seconds < 0.0 || c.wall_seconds > 10.0 {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if c.stdout.is_empty() {
        return Err(INVALID_NATIVE_ATTACH);
    }
    Ok(())
}

pub(super) fn check_boot_uuid(stdout: &[u8]) -> Result<(), &'static str> {
    let bytes = if stdout.len() == 37 {
        if stdout[36] != b'\n' {
            return Err(INVALID_NATIVE_ATTACH);
        }
        &stdout[..36]
    } else if stdout.len() == 36 {
        stdout
    } else {
        return Err(INVALID_NATIVE_ATTACH);
    };

    for (i, &b) in bytes.iter().enumerate() {
        if i == 8 || i == 13 || i == 18 || i == 23 {
            if b != b'-' {
                return Err(INVALID_NATIVE_ATTACH);
            }
        } else if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return Err(INVALID_NATIVE_ATTACH);
        }
    }
    Ok(())
}

// Sky by NEXCORE · Created by Teo
// Copyright 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub(crate) const INVALID_NATIVE_BARRIER: &str = "INVALID_NATIVE_BARRIER";

pub(crate) const NATIVE_ATTACH_INSPECTION_SLOTS: usize = 16;
pub(crate) const NATIVE_OBSERVATION_SETTLEMENT_SLOTS: usize = 21 + NATIVE_ATTACH_INSPECTION_SLOTS;

pub(crate) struct NativeAttachCapture {
    pub(crate) gate: GateCapture,
    pub(crate) inspections: [Option<Capture>; NATIVE_ATTACH_INSPECTION_SLOTS],
    pub(crate) spec_capture: Option<Capture>,
    pub(crate) boot_capture: Option<Capture>,
    pub(crate) running: Option<crate::oci_vm::OciRunningSnapshot>,
    pub(crate) fresh_host: crate::oci_vm::HostSnapshot,
    pub(crate) barrier_error: Option<&'static str>,
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub(super) fn cancellable_poll_delay(
    cancel: &std::sync::atomic::AtomicBool,
    deadline: std::time::Instant,
    delay: std::time::Duration,
) -> Result<(), &'static str> {
    let target = match std::time::Instant::now().checked_add(delay) {
        Some(t) => t,
        None => return Err(CANCELLED),
    };
    if target > deadline {
        return Err(CANCELLED);
    }
    while std::time::Instant::now() < target {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(CANCELLED);
        }
        let chunk = std::time::Duration::from_millis(5)
            .min(target.saturating_duration_since(std::time::Instant::now()));
        std::thread::sleep(chunk);
    }
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED);
    }
    Ok(())
}

fn poll_attach_running_inspect<F>(
    request: &NativeAttachRequest<'_>,
    inspections: &mut [Option<Capture>; NATIVE_ATTACH_INSPECTION_SLOTS],
    deadline: std::time::Instant,
    validate_initialized: F,
) -> Result<(usize, crate::oci_vm::OciRunningSnapshot), &'static str>
where
    F: Fn(&Capture) -> Result<crate::oci_vm::OciInitSnapshot, &'static str>,
{
    poll_attach_inspections(
        inspections,
        request.cancel,
        deadline,
        || probe_container_inspect(request.home, request.cid, request.cancel),
        |inspect| {
            crate::oci_vm::validate_running_container(
                request.initialized,
                request.initialized_capture,
                inspect,
                request.original_spec,
            )
        },
        |inspect| match validate_initialized(inspect) {
            Ok(snapshot) => snapshot.same_boundary(request.initialized),
            Err(_) => false,
        },
    )
}

// This core only observes the already-started container; it cannot start or execute it.
pub(super) fn poll_attach_inspections<P, R, I, T>(
    inspections: &mut [Option<Capture>; NATIVE_ATTACH_INSPECTION_SLOTS],
    cancel: &std::sync::atomic::AtomicBool,
    deadline: std::time::Instant,
    mut probe: P,
    validate_running: R,
    admit_initialized: I,
) -> Result<(usize, T), &'static str>
where
    P: FnMut() -> Result<Capture, &'static str>,
    R: Fn(&Capture) -> Result<T, &'static str>,
    I: Fn(&Capture) -> bool,
{
    fn barrier_budget(
        cancel: &std::sync::atomic::AtomicBool,
        deadline: std::time::Instant,
        minimum: std::time::Duration,
    ) -> Result<(), &'static str> {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(CANCELLED);
        }
        if deadline.saturating_duration_since(std::time::Instant::now()) < minimum {
            return Err(CANCELLED);
        }
        Ok(())
    }

    let mut backoff = std::time::Duration::from_millis(25);
    for (idx, inspection) in inspections.iter_mut().enumerate() {
        let min_budget = if idx == 0 {
            std::time::Duration::from_millis(34000)
        } else {
            std::time::Duration::from_millis(25750)
        };
        barrier_budget(cancel, deadline, min_budget)?;
        *inspection = Some(probe()?);
        barrier_budget(cancel, deadline, std::time::Duration::from_millis(1000))?;
        let inspect_ref = match inspection.as_ref() {
            Some(actual) => actual,
            None => return Err(INVALID_NATIVE_ATTACH),
        };
        check_capture_bounds(inspect_ref)?;
        check_capture_metadata(inspect_ref)?;

        match validate_running(inspect_ref) {
            Ok(snapshot) => return Ok((idx, snapshot)),
            Err(first_error) => {
                if !admit_initialized(inspect_ref) {
                    return Err(first_error);
                }
                if idx + 1 < NATIVE_ATTACH_INSPECTION_SLOTS {
                    cancellable_poll_delay(cancel, deadline, backoff)?;
                    backoff = (backoff * 2).min(std::time::Duration::from_millis(200));
                } else {
                    return Err(first_error);
                }
            }
        }
    }
    Err(INVALID_NATIVE_ATTACH)
}

// Native attach barrier collection. Nominal synchronous budgets: every probe
// 8250 ms, 1000 ms execution reserve. Each actual capture is stored into its
// caller-owned slot before any validation, so on every error the observations
// stay in the slots and only the scalar error is returned.

#[cfg(not(target_os = "macos"))]
pub(crate) fn native_attach_preflight_with_budget(
    _request: &NativeAttachRequest<'_>,
) -> Result<crate::oci_vm::HostSnapshot, &'static str> {
    Err(UNSUPPORTED_PLATFORM)
}

#[cfg(target_os = "macos")]
pub(crate) fn native_attach_preflight_with_budget(
    request: &NativeAttachRequest<'_>,
) -> Result<crate::oci_vm::HostSnapshot, &'static str> {
    let home_raw = request.home.as_os_str().as_encoded_bytes();
    if home_raw.is_empty() || home_raw.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if request.cid.is_empty() || request.cid.len() > 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    check_context_bounds(request.context)?;

    if request.spec_expected.cid.is_empty()
        || request.spec_expected.cid.len() > 64
        || request.spec_expected.nonce.is_empty()
        || request.spec_expected.nonce.len() > 32
        || request.spec_expected.seccomp_digest.is_empty()
        || request.spec_expected.seccomp_digest.len() > 64
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if request.initialized_expected.cid.is_empty()
        || request.initialized_expected.cid.len() > 64
        || request.initialized_expected.nonce.is_empty()
        || request.initialized_expected.nonce.len() > 32
        || request.initialized_expected.contract_digest.is_empty()
        || request.initialized_expected.contract_digest.len() > 64
        || request.initialized_expected.revision.is_empty()
        || request.initialized_expected.revision.len() > 64
        || request.initialized_expected.check_id.is_empty()
        || request.initialized_expected.check_id.len() > 64
        || request.initialized_expected.image.is_empty()
        || request.initialized_expected.image.len() > 128
        || request.initialized_expected.platform_digest.is_empty()
        || request.initialized_expected.platform_digest.len() > 71
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    check_argv_bounds(request.argv)?;
    check_argv_bounds(request.spec_expected.argv)?;
    check_argv_bounds(request.initialized_expected.argv)?;

    check_capture_bounds(request.image_capture)?;
    check_capture_bounds(request.initialized_capture)?;
    check_capture_bounds(request.original_spec_capture)?;
    check_capture_bounds(request.original_boot_capture)?;

    if request.original_boot_capture.stdout.len() > 37 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if !valid_home(request.home) {
        return Err(INVALID_NATIVE_ATTACH);
    }

    check_capture_metadata(request.image_capture)?;
    check_capture_metadata(request.initialized_capture)?;
    check_capture_metadata(request.original_spec_capture)?;
    check_capture_metadata(request.original_boot_capture)?;

    check_boot_uuid(&request.original_boot_capture.stdout)?;

    if request.collector_timeout.subsec_nanos() != 0 {
        return Err(INVALID_NATIVE_ATTACH);
    }
    let collector_secs = request.collector_timeout.as_secs();
    if !(35..=3600).contains(&collector_secs) {
        return Err(INVALID_NATIVE_ATTACH);
    }
    if collector_secs > request.context.timeout_seconds {
        return Err(INVALID_NATIVE_ATTACH);
    }

    if request.cid != request.spec_expected.cid
        || request.cid != request.initialized_expected.cid
        || request.context.nonce != request.spec_expected.nonce
        || request.context.nonce != request.initialized_expected.nonce
        || request.argv != request.spec_expected.argv
        || request.argv != request.initialized_expected.argv
        || request.initialized_expected.contract_digest != request.context.contract_digest
        || request.initialized_expected.revision != request.context.revision
        || request.initialized_expected.check_id != request.context.check_id
        || request.initialized_expected.image != request.context.image
        || request.initialized_expected.platform_digest != request.context.platform_digest
        || request.initialized_expected.timeout_seconds != request.context.timeout_seconds
    {
        return Err(INVALID_NATIVE_ATTACH);
    }

    if request.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED);
    }

    crate::oci_roles::plan_with_budget(
        request.context,
        crate::oci_roles::Role::Create { argv: request.argv },
    )
    .map_err(|_| INVALID_NATIVE_ATTACH)?;

    crate::oci_roles::plan_with_budget(
        request.context,
        crate::oci_roles::Role::StartAttach { cid: request.cid },
    )
    .map_err(|_| INVALID_NATIVE_ATTACH)?;

    let validated_spec =
        crate::oci_vm::validate_oci_spec(request.original_spec_capture, request.spec_expected)
            .map_err(|_| INVALID_NATIVE_ATTACH)?;

    if !validated_spec.same_boundary(request.original_spec) {
        return Err(INVALID_NATIVE_ATTACH);
    }

    let validated_init = crate::oci_vm::validate_initialized_container_with_budget(
        request.image_capture,
        request.initialized_capture,
        &validated_spec,
        request.initialized_expected,
    )
    .map_err(|_| INVALID_NATIVE_ATTACH)?;

    if !validated_init.same_boundary(request.initialized) {
        return Err(INVALID_NATIVE_ATTACH);
    }

    request
        .stored
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .connected
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;

    let host_expected = crate::oci_vm::HostExpected {
        host_stage: std::path::Path::new(request.context.host_stage),
        share_tag: request.context.share_tag,
        host_uid: request.context.host_uid,
        host_gid: request.context.host_gid,
    };

    let fresh_host = crate::oci_vm::read_host_constraints(request.home, &host_expected)
        .map_err(|_| INVALID_NATIVE_ATTACH)?;

    fresh_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .stored
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .connected
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;

    if request.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED);
    }

    Ok(fresh_host)
}

pub(crate) fn native_attach_barrier_validate_with_budget(
    request: &NativeAttachRequest<'_>,
    fresh_host: &crate::oci_vm::HostSnapshot,
    running: &Capture,
    current_spec: &Capture,
    current_boot: &Capture,
) -> Result<crate::oci_vm::OciRunningSnapshot, &'static str> {
    let home_raw = request.home.as_os_str().as_encoded_bytes();
    if home_raw.is_empty() || home_raw.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if request.cid.is_empty() || request.cid.len() > 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    check_context_bounds(request.context)?;

    if request.spec_expected.cid.is_empty()
        || request.spec_expected.cid.len() > 64
        || request.spec_expected.nonce.is_empty()
        || request.spec_expected.nonce.len() > 32
        || request.spec_expected.seccomp_digest.is_empty()
        || request.spec_expected.seccomp_digest.len() > 64
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    if request.initialized_expected.cid.is_empty()
        || request.initialized_expected.cid.len() > 64
        || request.initialized_expected.nonce.is_empty()
        || request.initialized_expected.nonce.len() > 32
        || request.initialized_expected.contract_digest.is_empty()
        || request.initialized_expected.contract_digest.len() > 64
        || request.initialized_expected.revision.is_empty()
        || request.initialized_expected.revision.len() > 64
        || request.initialized_expected.check_id.is_empty()
        || request.initialized_expected.check_id.len() > 64
        || request.initialized_expected.image.is_empty()
        || request.initialized_expected.image.len() > 128
        || request.initialized_expected.platform_digest.is_empty()
        || request.initialized_expected.platform_digest.len() > 71
    {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    check_argv_bounds(request.argv)?;
    check_argv_bounds(request.spec_expected.argv)?;
    check_argv_bounds(request.initialized_expected.argv)?;

    check_capture_bounds(request.image_capture)?;
    check_capture_bounds(request.initialized_capture)?;
    check_capture_bounds(request.original_spec_capture)?;
    check_capture_bounds(request.original_boot_capture)?;
    check_capture_bounds(running)?;
    check_capture_bounds(current_spec)?;
    check_capture_bounds(current_boot)?;

    if request.original_boot_capture.stdout.len() > 37 || current_boot.stdout.len() > 37 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }

    check_capture_metadata(running).map_err(|_| INVALID_NATIVE_BARRIER)?;
    check_capture_metadata(current_spec).map_err(|_| INVALID_NATIVE_BARRIER)?;
    check_capture_metadata(current_boot).map_err(|_| INVALID_NATIVE_BARRIER)?;

    check_boot_uuid(&request.original_boot_capture.stdout).map_err(|_| INVALID_NATIVE_BARRIER)?;
    check_boot_uuid(&current_boot.stdout).map_err(|_| INVALID_NATIVE_BARRIER)?;

    let orig_uuid = if request.original_boot_capture.stdout.len() == 37 {
        &request.original_boot_capture.stdout[..36]
    } else {
        &request.original_boot_capture.stdout[..]
    };
    let curr_uuid = if current_boot.stdout.len() == 37 {
        &current_boot.stdout[..36]
    } else {
        &current_boot.stdout[..]
    };
    if orig_uuid != curr_uuid {
        return Err(INVALID_NATIVE_BARRIER);
    }

    if request.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED);
    }

    let preflight_fresh_host = native_attach_preflight_with_budget(request)?;

    preflight_fresh_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    fresh_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .stored
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .connected
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;

    let validated_current_spec =
        crate::oci_vm::validate_oci_spec(current_spec, request.spec_expected)
            .map_err(|_| INVALID_NATIVE_BARRIER)?;

    if !validated_current_spec.same_boundary(request.original_spec) {
        return Err(INVALID_NATIVE_BARRIER);
    }

    let running_snapshot = crate::oci_vm::validate_running_container(
        request.initialized,
        request.initialized_capture,
        running,
        &validated_current_spec,
    )
    .map_err(|_| INVALID_NATIVE_BARRIER)?;

    preflight_fresh_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    fresh_host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .stored
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .connected
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;
    request
        .host
        .verify_current()
        .map_err(|_| STALE_NATIVE_ATTACH)?;

    if request.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(CANCELLED);
    }

    Ok(running_snapshot)
}

pub(crate) fn native_attach_barrier_collect_with_budget(
    request: &NativeAttachRequest<'_>,
    fresh_host: &crate::oci_vm::HostSnapshot,
    inspections: &mut [Option<Capture>; NATIVE_ATTACH_INSPECTION_SLOTS],
    spec_capture: &mut Option<Capture>,
    boot_capture: &mut Option<Capture>,
    running: &mut Option<crate::oci_vm::OciRunningSnapshot>,
    deadline: std::time::Instant,
) -> Result<(), &'static str> {
    fn barrier_budget(
        cancel: &std::sync::atomic::AtomicBool,
        deadline: std::time::Instant,
        minimum: std::time::Duration,
    ) -> Result<(), &'static str> {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(CANCELLED);
        }
        if deadline.saturating_duration_since(std::time::Instant::now()) < minimum {
            return Err(CANCELLED);
        }
        Ok(())
    }

    let (running_idx, retained_running) =
        poll_attach_running_inspect(request, inspections, deadline, |inspect_ref| {
            crate::oci_vm::validate_initialized_container_with_budget(
                request.image_capture,
                inspect_ref,
                request.original_spec,
                request.initialized_expected,
            )
        })?;
    let running_inspect = match inspections[running_idx].as_ref() {
        Some(actual) => actual,
        None => return Err(INVALID_NATIVE_ATTACH),
    };

    // Spec probe: 17500 ms must remain before probing.
    barrier_budget(
        request.cancel,
        deadline,
        std::time::Duration::from_millis(17500),
    )?;
    let spec_actual = probe_container_spec(request.home, request.cid, request.cancel)?;
    *spec_capture = Some(spec_actual);
    barrier_budget(
        request.cancel,
        deadline,
        std::time::Duration::from_millis(1000),
    )?;
    let actual_spec = match spec_capture.as_ref() {
        Some(actual) => actual,
        None => return Err(INVALID_NATIVE_ATTACH),
    };
    check_capture_bounds(actual_spec)?;
    check_capture_metadata(actual_spec)?;
    let spec_observed = crate::oci_vm::validate_oci_spec(actual_spec, request.spec_expected)?;
    if !spec_observed.same_boundary(request.original_spec) {
        return Err(STALE_NATIVE_ATTACH);
    }

    // Boot probe: 9250 ms must remain before probing.
    barrier_budget(
        request.cancel,
        deadline,
        std::time::Duration::from_millis(9250),
    )?;
    let boot_actual = guest_probe(request.home, GuestRole::BootId, request.cancel)?;
    *boot_capture = Some(boot_actual);
    barrier_budget(
        request.cancel,
        deadline,
        std::time::Duration::from_millis(1000),
    )?;
    let actual_boot = match boot_capture.as_ref() {
        Some(actual) => actual,
        None => return Err(INVALID_NATIVE_ATTACH),
    };

    let validated = native_attach_barrier_validate_with_budget(
        request,
        fresh_host,
        running_inspect,
        actual_spec,
        actual_boot,
    )?;
    *running = Some(validated);

    // The probe-phase running snapshot stays retained through the barrier
    // flow; the barrier-validated snapshot above is the authoritative result.
    let _ = retained_running;

    // Final recheck immediately before Ok.
    fresh_host.verify_current()?;
    request.stored.verify_current()?;
    request.connected.verify_current()?;
    request.host.verify_current()?;
    barrier_budget(
        request.cancel,
        deadline,
        std::time::Duration::from_millis(1000),
    )?;
    Ok(())
}
