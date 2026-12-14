// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::accessibility::{
    AttrCache, OpCtx, RetainedCf, ax_begin, copy_action_names, copy_element_array_attr_opt,
    get_bool_attr, get_rect, get_string_attr, make_cfstring, map_ax_err,
};
use super::tree::{
    CapturedControl, RetainedNode, compute_value_sha256, traverse_node, validate_element,
    verify_element_belongs_to_window,
};
use super::{
    AtomicBool, BindingData, Command, ComputerAction, ComputerCapture, ComputerNode, ComputerRole,
    Duration, MAX_ACTION_NAMES, MAX_JS_SAFE_ID, MAX_SHARED_BUDGET, MAX_VALUE_BYTES, MAX_WINDOWS,
    Ordering, ResMsg, UiEngineCode, WorkerParams, computer_capture_fingerprint, ffi,
};

struct ProcIdentity {
    pid: u32,
    executable: String,
    start_seconds: u64,
    start_microseconds: u64,
}

fn verify_process(ctx: OpCtx<'_>, id: &ProcIdentity) -> Result<(), UiEngineCode> {
    ctx.check()?;
    let p = id.pid as i32;
    let mut info = std::mem::MaybeUninit::<ffi::ProcBsdInfo>::zeroed();
    // SAFETY: info is a local, zeroed ProcBsdInfo sized exactly to the ABI; we
    // pass its pointer and the exact size to proc_pidinfo.
    let r = unsafe {
        ffi::proc_pidinfo(
            p,
            ffi::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr() as *mut _,
            ffi::PROC_BSDINFO_SIZE,
        )
    };
    ctx.check()?;
    if r != ffi::PROC_BSDINFO_SIZE {
        return Err(UiEngineCode::PermissionDenied);
    }
    // SAFETY: proc_pidinfo wrote the exact 136 bytes we requested.
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != id.pid {
        return Err(UiEngineCode::PermissionDenied);
    }
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { ffi::getuid() };
    if info.pbi_uid != uid {
        return Err(UiEngineCode::PermissionDenied);
    }
    if info.pbi_start_tvsec != id.start_seconds || info.pbi_start_tvusec != id.start_microseconds {
        return Err(UiEngineCode::PermissionDenied);
    }

    let mut buf = vec![0u8; ffi::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: buf is a local, 4096-byte buffer; proc_pidpath writes at most
    // PROC_PIDPATHINFO_MAXSIZE bytes.
    let r =
        unsafe { ffi::proc_pidpath(p, buf.as_mut_ptr() as *mut _, ffi::PROC_PIDPATHINFO_MAXSIZE) };
    ctx.check()?;
    if r <= 0 {
        return Err(UiEngineCode::PermissionDenied);
    }
    let len = r as usize;
    if len == 0 || len >= ffi::PROC_PIDPATHINFO_MAXSIZE as usize {
        return Err(UiEngineCode::PermissionDenied);
    }
    let end = buf[..len].iter().position(|&b| b == 0).unwrap_or(len);
    if end == 0 {
        return Err(UiEngineCode::PermissionDenied);
    }
    let s = std::str::from_utf8(&buf[..end]).map_err(|_| UiEngineCode::PermissionDenied)?;
    if s != id.executable {
        return Err(UiEngineCode::PermissionDenied);
    }
    Ok(())
}

pub(super) fn worker_main(
    rx: std::sync::mpsc::Receiver<Command>,
    tx: std::sync::mpsc::SyncSender<ResMsg>,
    cancel: std::sync::Arc<AtomicBool>,
    params: WorkerParams,
) {
    let mut state = match WorkerState::new(params) {
        Ok(s) => s,
        Err(_) => return,
    };
    let poll = Duration::from_millis(100);
    loop {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        match rx.recv_timeout(poll) {
            Ok(Command::Close) => break,
            Ok(Command::Capture { deadline }) => {
                let ctx = OpCtx {
                    deadline,
                    cancel: cancel.as_ref(),
                };
                let r = state.capture_public(ctx);
                let _ = tx.try_send(ResMsg::Capture(r));
            }
            Ok(Command::Act {
                binding,
                action,
                value,
                deadline,
            }) => {
                let ctx = OpCtx {
                    deadline,
                    cancel: cancel.as_ref(),
                };
                let r = state.do_act(binding, action, value, ctx);
                let _ = tx.try_send(ResMsg::Act(r));
            }
            Ok(Command::Revoke) => {
                state.granted = None;
                let _ = tx.try_send(ResMsg::Act(Err(UiEngineCode::Denied)));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // `state` drops here on the worker thread; every RetainedCf releases.
}

struct WorkerState {
    pid: u32,
    executable: String,
    start_seconds: u64,
    start_microseconds: u64,
    window_title: String,
    app_id: String,
    instance: String,
    window_scope: String,

    app: Option<RetainedCf>,
    window: Option<RetainedCf>,
    attrs: Option<AttrCache>,

    prev_nodes: Vec<RetainedNode>,
    next_id: u64,
    granted: Option<String>,
}

impl WorkerState {
    pub(super) fn new(p: WorkerParams) -> Result<Self, UiEngineCode> {
        Ok(WorkerState {
            pid: p.pid,
            executable: p.executable,
            start_seconds: p.start_seconds,
            start_microseconds: p.start_microseconds,
            window_title: p.window_title,
            app_id: p.app_id,
            instance: p.instance,
            window_scope: p.window_scope,
            app: None,
            window: None,
            attrs: None,
            prev_nodes: Vec::new(),
            next_id: 0,
            granted: None,
        })
    }

    fn identity(&self) -> ProcIdentity {
        ProcIdentity {
            pid: self.pid,
            executable: self.executable.clone(),
            start_seconds: self.start_seconds,
            start_microseconds: self.start_microseconds,
        }
    }

    fn ensure_attrs(&mut self) -> Result<(), UiEngineCode> {
        if self.attrs.is_none() {
            self.attrs = Some(AttrCache::new()?);
        }
        Ok(())
    }

    fn capture_public(&mut self, ctx: OpCtx<'_>) -> Result<ComputerCapture, UiEngineCode> {
        // Revoke any previous grant at the start; keep it revoked on failure.
        self.granted = None;
        let cap = self.do_capture_internal(ctx)?;
        let fp = computer_capture_fingerprint(&cap)?;
        self.granted = Some(fp);
        Ok(cap)
    }

    fn do_capture_internal(&mut self, ctx: OpCtx<'_>) -> Result<ComputerCapture, UiEngineCode> {
        ctx.check()?;

        // Proc identity must precede any target AX trust / tree work.
        let id_probe = self.identity();
        verify_process(ctx, &id_probe)?;
        ctx.check()?;

        let trusted = unsafe { ffi::AXIsProcessTrusted() };
        ctx.check()?;
        if trusted == 0 {
            return Err(UiEngineCode::PermissionDenied);
        }

        self.ensure_attrs()?;

        // Establish the app AXUIElement once, pinned to this exact pid.
        if self.app.is_none() {
            // SAFETY: AXUIElementCreateApplication follows the Create Rule for
            // the pinned pid; we own the returned reference even if a later
            // cancellation check fails.
            let ptr = unsafe { ffi::AXUIElementCreateApplication(self.pid as ffi::pid_t) };
            // SAFETY: on success the Create Rule transferred ownership to us.
            let app = unsafe { RetainedCf::from_owned(ptr) };
            ctx.check()?;
            let app = app.ok_or(UiEngineCode::BackendUnavailable)?;
            if !app.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
                return Err(UiEngineCode::BackendUnavailable);
            }
            ax_begin(ctx, &app)?;
            let mut p: ffi::pid_t = 0;
            // SAFETY: app is a live AXUIElement we own; p is local.
            let err = unsafe { ffi::AXUIElementGetPid(app.ptr(), &mut p) };
            ctx.check()?;
            if err != ffi::K_AX_ERROR_SUCCESS || (p as u32) != self.pid {
                return Err(UiEngineCode::PermissionDenied);
            }
            self.app = Some(app);
        }

        {
            let app_ref = self.app.as_ref().ok_or(UiEngineCode::BackendUnavailable)?;
            // SAFETY: app_ref is a retained AXUIElement.
            ax_begin(ctx, app_ref)?;
            let hidden = get_bool_attr(ctx, app_ref, &self.attrs.as_ref().unwrap().hidden)?;
            if hidden != Some(false) {
                return Err(UiEngineCode::PermissionDenied);
            }
        }
        ctx.check()?;

        // Pin / verify the target window by exact title and by CFEqual against
        // the retained window reference. Every window entry is bounded (<=32)
        // and its attributes are read only after PID/CF-type validation.
        if self.window.is_none() {
            let app_ref = self.app.as_ref().ok_or(UiEngineCode::BackendUnavailable)?;
            let attrs = self
                .attrs
                .as_ref()
                .ok_or(UiEngineCode::BackendUnavailable)?;
            let windows = copy_element_array_attr_opt(ctx, app_ref, &attrs.windows, MAX_WINDOWS)?
                .ok_or(UiEngineCode::PermissionDenied)?;
            let mut found: Option<RetainedCf> = None;
            let mut count = 0usize;
            for w in windows.iter() {
                ctx.check()?;
                if !w.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
                    return Err(UiEngineCode::BackendUnavailable);
                }
                validate_element(ctx, w, self.pid)?;
                let t = get_string_attr(ctx, w, &attrs.title)?.unwrap_or_default();
                if t == self.window_title {
                    count += 1;
                    if count == 1 {
                        // SAFETY: w is a borrowed CF object owned by the array
                        // that is still alive in scope.
                        found = unsafe { RetainedCf::from_borrowed(w.ptr()) };
                    }
                }
            }
            if count != 1 {
                return Err(UiEngineCode::PermissionDenied);
            }
            self.window = Some(found.ok_or(UiEngineCode::PermissionDenied)?);
        } else {
            let app_ref = self.app.as_ref().ok_or(UiEngineCode::BackendUnavailable)?;
            let attrs = self
                .attrs
                .as_ref()
                .ok_or(UiEngineCode::BackendUnavailable)?;
            let pinned = self.window.as_ref().ok_or(UiEngineCode::Stale)?;
            let windows = copy_element_array_attr_opt(ctx, app_ref, &attrs.windows, MAX_WINDOWS)?
                .ok_or(UiEngineCode::Stale)?;
            let mut title_count = 0usize;
            let mut found_same = false;
            for w in windows.iter() {
                ctx.check()?;
                if !w.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
                    return Err(UiEngineCode::BackendUnavailable);
                }
                validate_element(ctx, w, self.pid)?;
                let t = get_string_attr(ctx, w, &attrs.title)?.unwrap_or_default();
                if t == self.window_title {
                    title_count += 1;
                    if w.equal(pinned) {
                        found_same = true;
                    }
                }
            }
            if title_count != 1 || !found_same {
                return Err(UiEngineCode::Stale);
            }
        }

        let window_ref = self.window.as_ref().ok_or(UiEngineCode::Stale)?;
        ax_begin(ctx, window_ref)?;
        let minimized = get_bool_attr(
            ctx,
            window_ref,
            &self
                .attrs
                .as_ref()
                .ok_or(UiEngineCode::BackendUnavailable)?
                .minimized,
        )?;
        if minimized != Some(false) {
            return Err(UiEngineCode::PermissionDenied);
        }
        ctx.check()?;

        // Window rectangle is required for clipping.
        let window_rect = {
            let attrs = self
                .attrs
                .as_ref()
                .ok_or(UiEngineCode::BackendUnavailable)?;
            match get_rect(ctx, window_ref, &attrs.position, &attrs.size)? {
                Some(r) => r,
                None => return Err(UiEngineCode::PermissionDenied),
            }
        };

        let mut controls: Vec<CapturedControl> = Vec::new();
        let mut texts: Vec<String> = Vec::new();
        let mut visited: usize = 0;
        let mut seen: Vec<RetainedCf> = Vec::new();
        let mut budget: usize = 0;
        {
            let attrs = self
                .attrs
                .as_ref()
                .ok_or(UiEngineCode::BackendUnavailable)?;
            traverse_node(
                ctx,
                self.pid,
                window_ref,
                window_ref,
                0,
                window_rect,
                window_rect,
                attrs,
                &mut visited,
                &mut seen,
                &mut controls,
                &mut texts,
                &mut budget,
            )?;
        }
        drop(seen);

        ctx.check()?;

        // Preserve IDs across captures by matching retained native objects via
        // CFEqual. New native objects receive fresh, monotonically increasing
        // ids; ids are never reused for replaced objects.
        let mut new_nodes: Vec<RetainedNode> = Vec::with_capacity(controls.len());
        let mut next_id = self.next_id;
        for c in controls.into_iter() {
            let mut reuse: Option<u64> = None;
            for old in self.prev_nodes.iter() {
                if old.element.equal(&c.element) {
                    reuse = Some(old.id);
                    break;
                }
            }
            let id = match reuse {
                Some(v) => v,
                None => {
                    next_id = next_id.checked_add(1).ok_or(UiEngineCode::BoundsExceeded)?;
                    if next_id == 0 || next_id > MAX_JS_SAFE_ID {
                        return Err(UiEngineCode::BoundsExceeded);
                    }
                    next_id
                }
            };
            let value_sha256 = compute_value_sha256(&c.value);
            new_nodes.push(RetainedNode {
                element: c.element,
                id,
                role: c.role,
                label: c.label,
                value: c.value,
                enabled: c.enabled,
                visible: c.visible,
                secure: c.secure,
                readonly: c.readonly,
                settable: c.settable,
                value_sha256,
            });
        }

        // Charge identity strings against the shared budget before cloning
        // labels/values into the returned nodes.
        budget = budget
            .checked_add(self.app_id.len())
            .ok_or(UiEngineCode::BoundsExceeded)?;
        budget = budget
            .checked_add(self.instance.len())
            .ok_or(UiEngineCode::BoundsExceeded)?;
        budget = budget
            .checked_add(self.window_scope.len())
            .ok_or(UiEngineCode::BoundsExceeded)?;
        budget = budget
            .checked_add(self.window_title.len())
            .ok_or(UiEngineCode::BoundsExceeded)?;
        if budget > MAX_SHARED_BUDGET {
            return Err(UiEngineCode::BoundsExceeded);
        }

        let nodes: Vec<ComputerNode> = new_nodes
            .iter()
            .map(|n| ComputerNode {
                id: n.id,
                role: n.role,
                label: n.label.clone(),
                value: n.value.clone(),
                enabled: n.enabled,
                visible: n.visible,
                secure: n.secure,
                readonly: n.readonly,
                settable: n.settable,
            })
            .collect();

        // Final identity re-check before returning a fresh capture.
        verify_process(ctx, &self.identity())?;
        ctx.check()?;

        self.prev_nodes = new_nodes;
        self.next_id = next_id;

        Ok(ComputerCapture {
            app_id: self.app_id.clone(),
            window_title: self.window_title.clone(),
            instance: self.instance.clone(),
            window: self.window_scope.clone(),
            texts,
            nodes,
        })
    }

    fn do_act(
        &mut self,
        binding: BindingData,
        action: ComputerAction,
        value: Option<String>,
        ctx: OpCtx<'_>,
    ) -> Result<bool, UiEngineCode> {
        ctx.check()?;

        // Consume the worker-side grant BEFORE validation/IO so a malformed or
        // duplicate attempt cannot be retried without another fresh capture.
        let granted = match self.granted.take() {
            Some(g) => g,
            None => return Err(UiEngineCode::Denied),
        };
        if granted != binding.fingerprint {
            return Err(UiEngineCode::Denied);
        }

        if binding.app_id != self.app_id
            || binding.instance != self.instance
            || binding.window != self.window_scope
            || binding.window_title != self.window_title
        {
            return Err(UiEngineCode::Denied);
        }

        match action {
            ComputerAction::Click => {
                if value.is_some() {
                    return Err(UiEngineCode::Denied);
                }
            }
            ComputerAction::SetValue => {
                let v = match value.as_ref() {
                    Some(v) => v,
                    None => return Err(UiEngineCode::Denied),
                };
                if v.is_empty() || v.len() > MAX_VALUE_BYTES {
                    return Err(UiEngineCode::Denied);
                }
                for b in v.bytes() {
                    if b == b'\t' {
                        continue;
                    }
                    if b < 0x20 || b == 0x7F {
                        return Err(UiEngineCode::Denied);
                    }
                }
            }
        }

        ctx.check()?;

        // Proc identity BEFORE any target AX trust / tree work.
        verify_process(ctx, &self.identity())?;
        ctx.check()?;

        let trusted = unsafe { ffi::AXIsProcessTrusted() };
        ctx.check()?;
        if trusted == 0 {
            return Err(UiEngineCode::PermissionDenied);
        }

        // Fresh bounded capture + fingerprint check inside the worker.
        let fresh = self.do_capture_internal(ctx)?;
        let fresh_fp = computer_capture_fingerprint(&fresh)?;
        if fresh_fp != binding.fingerprint {
            return Err(UiEngineCode::Stale);
        }

        let target = match fresh.nodes.iter().find(|n| n.id == binding.node_id) {
            Some(n) => n,
            None => return Err(UiEngineCode::Stale),
        };
        let retained = match self.prev_nodes.iter().find(|n| n.id == binding.node_id) {
            Some(n) => n,
            None => return Err(UiEngineCode::Stale),
        };

        if retained.role != target.role {
            return Err(UiEngineCode::Stale);
        }
        if retained.value_sha256 != binding.value_sha256 {
            return Err(UiEngineCode::Stale);
        }

        match action {
            ComputerAction::Click => {
                if target.role != ComputerRole::Button {
                    return Err(UiEngineCode::Denied);
                }
            }
            ComputerAction::SetValue => {
                if target.role != ComputerRole::TextField {
                    return Err(UiEngineCode::Denied);
                }
                if target.secure {
                    return Err(UiEngineCode::Denied);
                }
                if !target.settable {
                    return Err(UiEngineCode::Denied);
                }
            }
        }
        if !target.enabled {
            return Err(UiEngineCode::Denied);
        }
        if target.secure {
            return Err(UiEngineCode::Denied);
        }
        if !target.visible {
            return Err(UiEngineCode::Denied);
        }

        let window_ref = self.window.as_ref().ok_or(UiEngineCode::Stale)?;
        let attrs = self
            .attrs
            .as_ref()
            .ok_or(UiEngineCode::BackendUnavailable)?;

        verify_element_belongs_to_window(ctx, &retained.element, window_ref, self.pid)?;

        ax_begin(ctx, window_ref)?;
        let minimized = get_bool_attr(ctx, window_ref, &attrs.minimized)?;
        if minimized != Some(false) {
            return Err(UiEngineCode::PermissionDenied);
        }

        validate_element(ctx, &retained.element, self.pid)?;

        // Re-verify process identity immediately before the sole mutating AX
        // call, catching PID reuse / exec.
        verify_process(ctx, &self.identity())?;
        ctx.check()?;

        match action {
            ComputerAction::Click => {
                let actions = copy_action_names(ctx, &retained.element)?;
                if actions.len() > MAX_ACTION_NAMES {
                    return Err(UiEngineCode::BoundsExceeded);
                }
                if !actions.iter().any(|a| a == "AXPress") {
                    return Err(UiEngineCode::Denied);
                }
                ctx.check()?;
                let press = make_cfstring("AXPress")?;
                ax_begin(ctx, &retained.element)?;
                verify_process(ctx, &self.identity())?;
                ctx.check()?;
                // SAFETY: retained.element is a live AXUIElement we own; press
                // is a live CFString we own. Exactly one AXPress is issued.
                let err =
                    unsafe { ffi::AXUIElementPerformAction(retained.element.ptr(), press.ptr()) };
                ctx.check()?;
                if err == ffi::K_AX_ERROR_SUCCESS {
                    Ok(true)
                } else {
                    Err(map_ax_err(err))
                }
            }
            ComputerAction::SetValue => {
                let v = value.as_ref().ok_or(UiEngineCode::Denied)?;
                let cfv = make_cfstring(v)?;
                ax_begin(ctx, &retained.element)?;
                verify_process(ctx, &self.identity())?;
                ctx.check()?;
                // SAFETY: retained.element is a live AXUIElement we own; attrs
                // .value is the exact pinned AXValue attribute name; cfv is a
                // live CFString we own. Exactly one set is issued.
                let err = unsafe {
                    ffi::AXUIElementSetAttributeValue(
                        retained.element.ptr(),
                        attrs.value.ptr(),
                        cfv.ptr(),
                    )
                };
                ctx.check()?;
                if err == ffi::K_AX_ERROR_SUCCESS {
                    Ok(true)
                } else {
                    Err(map_ax_err(err))
                }
            }
        }
    }
}
