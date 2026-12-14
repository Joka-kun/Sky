// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::attach::{
    CANCELLED, NATIVE_ATTACH_BOUNDS, NativeAttachRequest, UNSUPPORTED_PLATFORM, check_boot_uuid,
    check_capture_bounds,
};
use super::capture::collect_child;
use super::cleanup::{
    INVALID_NATIVE_SCOPE, NativeCleanupCapture, NativeOwnedAttachCapture,
    check_cleanup_capture_base, native_owned_attach_collect,
};
use super::scope::{
    NativeCreatedScopeBinding, NativeCreatedScopeRequest, native_created_cleanup_preflight,
    native_created_scope_cleanup_collect,
};
use super::{
    Capture, GuestRole, guest_probe, podman_command, probe_container_inspect, probe_container_spec,
    valid_home,
};

pub(crate) struct NativeInitializationRequest<'a> {
    pub(crate) created: &'a NativeCreatedScopeRequest<'a>,
    pub(crate) scope: &'a NativeCreatedScopeBinding,
    pub(crate) seccomp_digest: &'a str,
    pub(crate) cancel: &'a std::sync::atomic::AtomicBool,
}

pub(crate) struct NativeInitializationCapture {
    pub(crate) init_capture: Option<Capture>,
    pub(crate) image_capture: Option<Capture>,
    pub(crate) initialized_capture: Option<Capture>,
    pub(crate) spec_capture: Option<Capture>,
    pub(crate) boot_capture: Option<Capture>,
    pub(crate) spec: Option<crate::oci_vm::OciSpecSnapshot>,
    pub(crate) initialized: Option<crate::oci_vm::OciInitSnapshot>,
    pub(crate) fresh_host: Option<crate::oci_vm::HostSnapshot>,
    pub(crate) ready: bool,
    pub(crate) error: Option<&'static str>,
}

pub(crate) struct NativeInitializationPreflight {
    fresh_host: crate::oci_vm::HostSnapshot,
}

pub(crate) fn native_initialization_preflight(
    request: &NativeInitializationRequest<'_>,
) -> Result<NativeInitializationPreflight, &'static str> {
    if !cfg!(target_os = "macos") {
        return Err(UNSUPPORTED_PLATFORM);
    }

    if request.seccomp_digest.len() != 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    for &b in request.seccomp_digest.as_bytes() {
        if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
    }

    if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CANCELLED);
    }

    let cleanup_preflight = native_created_cleanup_preflight(request.created, request.scope)?;

    if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CANCELLED);
    }

    Ok(NativeInitializationPreflight {
        fresh_host: cleanup_preflight.fresh_host,
    })
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

fn execute_fixed_initialization_command(
    home: &std::path::Path,
    context: &crate::oci_roles::Context<'_>,
    cid: &str,
    initialize: bool,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Capture, &'static str> {
    if !cfg!(target_os = "macos") {
        return Err(UNSUPPORTED_PLATFORM);
    }
    let home_bytes = home.as_os_str().as_encoded_bytes();
    if home_bytes.is_empty() || home_bytes.len() > 4096 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if !valid_home(home) {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(CANCELLED);
    }
    let role = if initialize {
        crate::oci_roles::Role::Init { cid }
    } else {
        crate::oci_roles::Role::ImageInspect
    };
    let plan = crate::oci_roles::plan_with_budget(context, role)?;
    let expected_role_name = if initialize { "init" } else { "image-inspect" };
    if plan.role() != expected_role_name {
        return Err(INVALID_NATIVE_SCOPE);
    }
    if plan.execution_authority() {
        return Err(INVALID_NATIVE_SCOPE);
    }
    let planned_argv = plan.argv();
    if planned_argv.is_empty() || planned_argv[0] != "/opt/homebrew/bin/podman" {
        return Err(INVALID_NATIVE_SCOPE);
    }
    let args: Vec<&str> = planned_argv[1..].iter().map(String::as_str).collect();
    let mut command = podman_command(home, &args, cancel)?;
    command.env_clear();
    command.env("HOME", home);
    command.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    command.env("LANG", "C");
    command.current_dir(home);
    command.stdin(std::process::Stdio::null());
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());

    let child = command.spawn().map_err(|_| INVALID_NATIVE_SCOPE)?;
    Ok(collect_child(
        child,
        std::time::Duration::from_secs(8),
        cancel,
    ))
}

pub(crate) fn native_initialization_collect(
    request: &NativeInitializationRequest<'_>,
) -> Result<NativeInitializationCapture, &'static str> {
    if !cfg!(target_os = "macos") {
        return Err(UNSUPPORTED_PLATFORM);
    }
    let start_time = std::time::Instant::now();
    let deadline = start_time
        .checked_add(std::time::Duration::from_secs(45))
        .ok_or("TIMEOUT")?;

    let preflight = native_initialization_preflight(request)?;

    let mut result = NativeInitializationCapture {
        init_capture: None,
        image_capture: None,
        initialized_capture: None,
        spec_capture: None,
        boot_capture: None,
        spec: None,
        initialized: None,
        fresh_host: Some(preflight.fresh_host),
        ready: false,
        error: None,
    };

    macro_rules! fail {
        ($err:expr) => {{
            result.error = Some($err);
            return Ok(result);
        }};
    }

    let check_budget = |reserve_ms: u64| -> Result<(), &'static str> {
        if request.cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(CANCELLED);
        }
        let now = std::time::Instant::now();
        let remaining = deadline.checked_duration_since(now).ok_or("TIMEOUT")?;
        if remaining < std::time::Duration::from_millis(reserve_ms) {
            return Err("TIMEOUT");
        }
        Ok(())
    };

    let reserve_table: [u64; 5] = [42250, 34000, 25750, 17500, 9250];

    for (idx, reserve) in reserve_table.into_iter().enumerate() {
        if idx == 0 {
            if let Some(host) = result.fresh_host.as_ref() {
                if let Err(e) = host.verify_current() {
                    fail!(e);
                }
            } else {
                fail!(INVALID_NATIVE_SCOPE);
            }
            if let Err(e) = request.created.stored.verify_current() {
                fail!(e);
            }
            if let Err(e) = request.created.connected.verify_current() {
                fail!(e);
            }
            if let Err(e) = request.created.host.verify_current() {
                fail!(e);
            }
        }

        if let Err(e) = check_budget(reserve) {
            fail!(e);
        }

        let cmd_result = match idx {
            0 => execute_fixed_initialization_command(
                request.created.home,
                request.created.context,
                request.scope.cid.as_str(),
                true,
                request.cancel,
            ),
            1 => execute_fixed_initialization_command(
                request.created.home,
                request.created.context,
                request.scope.cid.as_str(),
                false,
                request.cancel,
            ),
            2 => probe_container_inspect(
                request.created.home,
                request.scope.cid.as_str(),
                request.cancel,
            ),
            3 => probe_container_spec(
                request.created.home,
                request.scope.cid.as_str(),
                request.cancel,
            ),
            4 => guest_probe(request.created.home, GuestRole::BootId, request.cancel),
            _ => fail!(INVALID_NATIVE_SCOPE),
        };

        let cap = match cmd_result {
            Ok(c) => c,
            Err(e) => fail!(e),
        };

        let slot = match idx {
            0 => &mut result.init_capture,
            1 => &mut result.image_capture,
            2 => &mut result.initialized_capture,
            3 => &mut result.spec_capture,
            4 => &mut result.boot_capture,
            _ => fail!(INVALID_NATIVE_SCOPE),
        };
        *slot = Some(cap);

        if let Err(e) = check_budget(1000) {
            fail!(e);
        }

        let slot_ref = match slot.as_ref() {
            Some(c) => c,
            None => fail!(INVALID_NATIVE_SCOPE),
        };

        if let Err(e) = check_capture_bounds(slot_ref) {
            fail!(e);
        }
        if let Err(e) = check_cleanup_capture_base(slot_ref) {
            fail!(e);
        }
        if slot_ref.exit_code != Some(0) {
            fail!(INVALID_NATIVE_SCOPE);
        }

        if idx == 0 {
            if slot_ref.stdout.len() != 65 {
                fail!(INVALID_NATIVE_SCOPE);
            }
            let expected_bytes = format!("{}\n", request.scope.cid);
            if slot_ref.stdout.as_slice() != expected_bytes.as_bytes() {
                fail!(INVALID_NATIVE_SCOPE);
            }
        } else if idx == 4 && slot_ref.stdout.len() > 37 {
            fail!(INVALID_NATIVE_SCOPE);
        }
    }

    let actual_boot_cap = match result.boot_capture.as_ref() {
        Some(c) => c,
        None => fail!(INVALID_NATIVE_SCOPE),
    };
    if let Err(e) = check_boot_uuid(&actual_boot_cap.stdout) {
        fail!(e);
    }
    let actual_boot_uuid_bytes = if actual_boot_cap.stdout.len() == 37 {
        &actual_boot_cap.stdout[..36]
    } else {
        actual_boot_cap.stdout.as_slice()
    };
    if actual_boot_uuid_bytes != request.scope.boot_uuid.as_bytes() {
        fail!(INVALID_NATIVE_SCOPE);
    }

    let spec_expected = crate::oci_vm::OciSpecExpected {
        cid: &request.scope.cid,
        nonce: request.created.context.nonce,
        seccomp_digest: request.seccomp_digest,
        argv: request.created.argv,
    };
    let actual_spec_cap = match result.spec_capture.as_ref() {
        Some(c) => c,
        None => fail!(INVALID_NATIVE_SCOPE),
    };
    let validated_spec = match crate::oci_vm::validate_oci_spec(actual_spec_cap, &spec_expected) {
        Ok(s) => s,
        Err(e) => fail!(e),
    };
    result.spec = Some(validated_spec);

    let retained_spec = match result.spec.as_ref() {
        Some(s) => s,
        None => fail!(INVALID_NATIVE_SCOPE),
    };

    let init_expected = crate::oci_vm::OciInitExpected {
        cid: &request.scope.cid,
        nonce: request.created.context.nonce,
        contract_digest: request.created.context.contract_digest,
        revision: request.created.context.revision,
        check_id: request.created.context.check_id,
        image: request.created.context.image,
        platform_digest: request.created.context.platform_digest,
        timeout_seconds: request.created.context.timeout_seconds,
        argv: request.created.argv,
    };

    let actual_image_cap = match result.image_capture.as_ref() {
        Some(c) => c,
        None => fail!(INVALID_NATIVE_SCOPE),
    };
    let actual_initialized_cap = match result.initialized_capture.as_ref() {
        Some(c) => c,
        None => fail!(INVALID_NATIVE_SCOPE),
    };

    let validated_init = match crate::oci_vm::validate_initialized_container_with_budget(
        actual_image_cap,
        actual_initialized_cap,
        retained_spec,
        &init_expected,
    ) {
        Ok(i) => i,
        Err(e) => fail!(e),
    };
    result.initialized = Some(validated_init);

    if let Err(e) = request.created.stored.verify_current() {
        fail!(e);
    }
    if let Err(e) = request.created.connected.verify_current() {
        fail!(e);
    }
    if let Err(e) = request.created.host.verify_current() {
        fail!(e);
    }
    if let Some(host) = result.fresh_host.as_ref() {
        if let Err(e) = host.verify_current() {
            fail!(e);
        }
    } else {
        fail!(INVALID_NATIVE_SCOPE);
    }

    if let Err(e) = check_budget(1000) {
        fail!(e);
    }

    result.ready = true;
    result.error = None;
    Ok(result)
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub(crate) struct NativeCreatedTaskCapture {
    pub(crate) fresh_host: crate::oci_vm::HostSnapshot,
    pub(crate) initialization: Option<NativeInitializationCapture>,
    pub(crate) attach: Option<NativeOwnedAttachCapture>,
    pub(crate) cleanup: Option<NativeCleanupCapture>,
    pub(crate) initialization_error: Option<&'static str>,
    pub(crate) attach_error: Option<&'static str>,
    pub(crate) cleanup_error: Option<&'static str>,
}

// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub(crate) fn native_created_task_collect_with_watchdog(
    request: &NativeInitializationRequest<'_>,
    attach_budget: std::time::Duration,
) -> Result<NativeCreatedTaskCapture, &'static str> {
    if !cfg!(target_os = "macos") {
        return Err(UNSUPPORTED_PLATFORM);
    }
    let timeout_seconds = request.created.context.timeout_seconds;
    if !(40..=3600).contains(&timeout_seconds) {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if attach_budget.subsec_nanos() != 0 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let attach_secs = attach_budget.as_secs();
    if !(35..=3595).contains(&attach_secs) {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    if attach_secs > timeout_seconds - 5 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let digest_bytes = request.seccomp_digest.as_bytes();
    if digest_bytes.len() != 64 {
        return Err(NATIVE_ATTACH_BOUNDS);
    }
    let mut idx = 0;
    while idx < 64 {
        let b = digest_bytes[idx];
        if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return Err(NATIVE_ATTACH_BOUNDS);
        }
        idx += 1;
    }

    let preflight = native_created_cleanup_preflight(request.created, request.scope)?;

    let mut result = NativeCreatedTaskCapture {
        fresh_host: preflight.fresh_host,
        initialization: None,
        attach: None,
        cleanup: None,
        initialization_error: None,
        attach_error: None,
        cleanup_error: None,
    };

    let init_res = native_initialization_collect(request);
    let proceed_to_attach = match init_res {
        Ok(init_capture) => {
            result.initialization = Some(init_capture);
            match result.initialization.as_ref() {
                Some(retained_init) => {
                    if !retained_init.ready || retained_init.error.is_some() {
                        result.initialization_error = match retained_init.error {
                            Some(err) => Some(err),
                            None => Some(INVALID_NATIVE_SCOPE),
                        };
                        false
                    } else {
                        true
                    }
                }
                None => false,
            }
        }
        Err(err) => {
            result.initialization_error = Some(err);
            false
        }
    };

    if proceed_to_attach {
        let attach_res = (|| -> Result<NativeOwnedAttachCapture, &'static str> {
            let init_borrowed = match result.initialization.as_ref() {
                Some(i) => i,
                None => return Err(INVALID_NATIVE_SCOPE),
            };
            let image = match init_borrowed.image_capture.as_ref() {
                Some(c) => c,
                None => return Err(INVALID_NATIVE_SCOPE),
            };
            let inspection = match init_borrowed.initialized_capture.as_ref() {
                Some(c) => c,
                None => return Err(INVALID_NATIVE_SCOPE),
            };
            let spec = match init_borrowed.spec_capture.as_ref() {
                Some(c) => c,
                None => return Err(INVALID_NATIVE_SCOPE),
            };
            let boot = match init_borrowed.boot_capture.as_ref() {
                Some(c) => c,
                None => return Err(INVALID_NATIVE_SCOPE),
            };
            let spec_snapshot = match init_borrowed.spec.as_ref() {
                Some(s) => s,
                None => return Err(INVALID_NATIVE_SCOPE),
            };
            let initialized_snapshot = match init_borrowed.initialized.as_ref() {
                Some(s) => s,
                None => return Err(INVALID_NATIVE_SCOPE),
            };
            let ctx = request.created.context;
            let cid = request.scope.cid();
            let expected = crate::oci_vm::OciInitExpected {
                cid,
                nonce: ctx.nonce,
                contract_digest: ctx.contract_digest,
                revision: ctx.revision,
                check_id: ctx.check_id,
                image: ctx.image,
                platform_digest: ctx.platform_digest,
                timeout_seconds: ctx.timeout_seconds,
                argv: request.created.argv,
            };
            let spec_expected = crate::oci_vm::OciSpecExpected {
                cid,
                nonce: ctx.nonce,
                seccomp_digest: request.seccomp_digest,
                argv: request.created.argv,
            };
            let attach_req = NativeAttachRequest {
                home: request.created.home,
                context: ctx,
                initialized_expected: &expected,
                spec_expected: &spec_expected,
                cid,
                argv: request.created.argv,
                collector_timeout: attach_budget,
                image_capture: image,
                initialized_capture: inspection,
                original_spec_capture: spec,
                original_boot_capture: boot,
                initialized: initialized_snapshot,
                original_spec: spec_snapshot,
                stored: request.created.stored,
                connected: request.created.connected,
                host: request.created.host,
                cancel: request.cancel,
            };
            native_owned_attach_collect(&attach_req)
        })();

        match attach_res {
            Ok(owned_attach) => {
                result.attach = Some(owned_attach);
                result.attach_error = match result.attach.as_ref() {
                    Some(retained_attach) => retained_attach.attach.barrier_error,
                    None => None,
                };
            }
            Err(err) => {
                result.attach_error = Some(err);
            }
        }
    }

    let cleanup_res = native_created_scope_cleanup_collect(request.created, request.scope);
    match cleanup_res {
        Ok(cleanup_capture) => {
            result.cleanup = Some(cleanup_capture);
            result.cleanup_error = match result.cleanup.as_ref() {
                Some(retained_cleanup) => match retained_cleanup.error {
                    Some(err) => Some(err),
                    None => {
                        if !retained_cleanup.cleanup_verified {
                            Some(INVALID_NATIVE_SCOPE)
                        } else {
                            None
                        }
                    }
                },
                None => None,
            };
        }
        Err(err) => {
            result.cleanup_error = Some(err);
        }
    }

    Ok(result)
}
