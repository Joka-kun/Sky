// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::accessibility::{
    AttrCache, OpCtx, Rect, RetainedCf, SubroleClass, SubroleRead, ax_begin, copy_attr,
    copy_element_array_attr_opt, get_bool_attr, get_rect, get_string_attr, is_attr_settable,
    make_cfstring, read_subrole,
};
use super::{
    ComputerRole, MAX_CHILDREN_PER_NODE, MAX_CONTROLS, MAX_SHARED_BUDGET, MAX_TEXT_BYTES,
    MAX_TEXTS, MAX_TRAVERSAL_DEPTH, MAX_TRAVERSAL_VISITED, UiEngineCode, ffi, sha256,
};

pub(super) struct CapturedControl {
    pub(super) element: RetainedCf,
    pub(super) role: ComputerRole,
    pub(super) label: String,
    pub(super) value: Option<String>,
    pub(super) enabled: bool,
    pub(super) visible: bool,
    pub(super) secure: bool,
    pub(super) readonly: bool,
    pub(super) settable: bool,
}

pub(super) struct RetainedNode {
    pub(super) element: RetainedCf,
    pub(super) id: u64,
    pub(super) role: ComputerRole,
    pub(super) label: String,
    pub(super) value: Option<String>,
    pub(super) enabled: bool,
    pub(super) visible: bool,
    pub(super) secure: bool,
    pub(super) readonly: bool,
    pub(super) settable: bool,
    pub(super) value_sha256: Option<String>,
}

fn role_to_enum(role: &str) -> ComputerRole {
    match role {
        "AXButton" => ComputerRole::Button,
        "AXTextField" => ComputerRole::TextField,
        _ => ComputerRole::Other,
    }
}

fn is_structural_role(role: &str) -> bool {
    matches!(
        role,
        "AXGroup"
            | "AXUnknown"
            | "AXScrollArea"
            | "AXList"
            | "AXOutline"
            | "AXTable"
            | "AXRow"
            | "AXColumn"
            | "AXLayoutArea"
            | "AXLayoutItem"
            | "AXSplitGroup"
            | "AXToolbar"
            | "AXMenuBar"
            | "AXWindow"
            | "AXSheet"
            | "AXDrawer"
            | "AXPopover"
            | "AXBrowser"
            | "AXGrid"
            | "AXApplication"
            | "AXMenu"
            | "AXMenuItem"
            | "AXMenuBarItem"
    )
}

fn is_scroll_like_role(role: &str) -> bool {
    matches!(role, "AXScrollArea" | "AXList" | "AXOutline" | "AXTable")
}

pub(super) fn compute_value_sha256(v: &Option<String>) -> Option<String> {
    v.as_ref().map(|s| sha256::hex(s.as_bytes()))
}

pub(super) fn validate_element(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    pid: u32,
) -> Result<(), UiEngineCode> {
    ctx.check()?;
    if !el.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    ax_begin(ctx, el)?;
    let mut p: ffi::pid_t = 0;
    // SAFETY: el is live; p is a local out-parameter.
    let err = unsafe { ffi::AXUIElementGetPid(el.ptr(), &mut p) };
    ctx.check()?;
    if err != ffi::K_AX_ERROR_SUCCESS || (p as u32) != pid {
        return Err(UiEngineCode::Stale);
    }
    Ok(())
}

pub(super) fn control_and_label_visible(viewport: Rect, control: Rect, label: Rect) -> bool {
    viewport.contains(&control) && viewport.contains(&label)
}

fn validate_title_ui_element(
    ctx: OpCtx<'_>,
    pid: u32,
    pinned_window: &RetainedCf,
    tuie: &RetainedCf,
    attrs: &AttrCache,
    viewport: Rect,
    control: Rect,
) -> Result<bool, UiEngineCode> {
    if !tuie.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
        return Ok(false);
    }
    ax_begin(ctx, tuie)?;
    let mut p: ffi::pid_t = 0;
    // SAFETY: tuie is live; p is a local out-parameter.
    let err = unsafe { ffi::AXUIElementGetPid(tuie.ptr(), &mut p) };
    ctx.check()?;
    if err != ffi::K_AX_ERROR_SUCCESS || (p as u32) != pid {
        return Ok(false);
    }
    let tuie_window = match copy_attr(ctx, tuie, &attrs.window_name)? {
        Some(w) => w,
        None => return Ok(false),
    };
    if !tuie_window.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
        return Ok(false);
    }
    ctx.check()?;
    let mut tuie_pid: ffi::pid_t = 0;
    // SAFETY: tuie_window is a live AXUIElement we own; tuie_pid is local.
    let err = unsafe { ffi::AXUIElementGetPid(tuie_window.ptr(), &mut tuie_pid) };
    ctx.check()?;
    if err != ffi::K_AX_ERROR_SUCCESS || (tuie_pid as u32) != pid {
        return Ok(false);
    }
    if !tuie_window.equal(pinned_window) {
        return Ok(false);
    }
    let role = match get_string_attr(ctx, tuie, &attrs.role)? {
        Some(r) => r,
        None => return Ok(false),
    };
    if role != "AXStaticText" {
        return Ok(false);
    }
    let r = match get_rect(ctx, tuie, &attrs.position, &attrs.size)? {
        Some(r) => r,
        None => return Ok(false),
    };
    Ok(control_and_label_visible(viewport, control, r))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn traverse_node(
    ctx: OpCtx<'_>,
    pid: u32,
    pinned_window: &RetainedCf,
    el: &RetainedCf,
    depth: usize,
    clip: Rect,
    window_rect: Rect,
    attrs: &AttrCache,
    visited: &mut usize,
    seen: &mut Vec<RetainedCf>,
    controls: &mut Vec<CapturedControl>,
    texts: &mut Vec<String>,
    budget: &mut usize,
) -> Result<(), UiEngineCode> {
    if *visited >= MAX_TRAVERSAL_VISITED {
        return Err(UiEngineCode::BoundsExceeded);
    }
    if depth > MAX_TRAVERSAL_DEPTH {
        return Err(UiEngineCode::BoundsExceeded);
    }
    ctx.check()?;
    *visited += 1;

    // Validate CF type and pinned PID for EVERY AX element before reading its
    // attributes. The root is the pinned window itself (AXWindow may be absent
    // on a window); every non-root descendant must resolve its AXWindow to the
    // same pinned window before any label/role/value read.
    if depth == 0 {
        validate_element(ctx, el, pid)?;
        if !el.equal(pinned_window) {
            return Err(UiEngineCode::Stale);
        }
    } else {
        verify_element_belongs_to_window(ctx, el, pinned_window, pid)?;
    }

    // Cycle / repeated-node detection via CFEqual on retained refs.
    for s in seen.iter() {
        if s.equal(el) {
            return Err(UiEngineCode::Stale);
        }
    }
    // SAFETY: el is a borrowed CF object owned by the caller; we retain it.
    let cloned =
        unsafe { RetainedCf::from_borrowed(el.ptr()) }.ok_or(UiEngineCode::BackendUnavailable)?;
    seen.push(cloned);

    ax_begin(ctx, el)?;

    let role = get_string_attr(ctx, el, &attrs.role)?.unwrap_or_default();
    let subrole_read = read_subrole(ctx, el, attrs)?;
    let subrole_class = match subrole_read {
        SubroleRead::Present(c) => c,
        _ => SubroleClass::Ineligible,
    };
    // Role AXSecureTextField is secure even when the subrole is unsupported.
    let secure = subrole_class == SubroleClass::Secure || role == "AXSecureTextField";
    // Ordinary when the subrole attribute is unsupported (role alone is
    // sufficient), present empty, or present "AXUnknown". A noValue, unknown,
    // or custom subrole is ineligible; no read of AXValue follows for those.
    let ordinary_textfield_subrole = matches!(
        subrole_read,
        SubroleRead::AttributeUnsupported | SubroleRead::Present(SubroleClass::Ordinary)
    );

    // Narrow authority by excluding only system window-management buttons
    // whose subrole is PRESENT. Normal Next/other buttons, groups, app
    // content, and absent/unknown subroles are never pruned.
    if role == "AXButton" {
        match subrole_class {
            SubroleClass::CloseButton
            | SubroleClass::ZoomButton
            | SubroleClass::MinimizeButton
            | SubroleClass::FullScreenButton => return Ok(()),
            _ => {}
        }
    }

    // Geometry is required before exposing any descendant. Unknown geometry
    // prunes the subtree (no inherited-clip widening fallback).
    let r = match get_rect(ctx, el, &attrs.position, &attrs.size)? {
        Some(r) => r,
        None => return Ok(()),
    };
    let viewport = clip.intersect(&window_rect);
    let own_visible = viewport.contains(&r);

    // Label: AXTitle, then AXDescription; AXTitleUIElement only when it is a
    // non-editable AXStaticText belonging to the same pinned window and wholly
    // inside the current clip. Never fall back to the target's own current
    // AXValue as its label.
    let mut label = get_string_attr(ctx, el, &attrs.title)?.unwrap_or_default();
    if label.is_empty()
        && let Some(d) = get_string_attr(ctx, el, &attrs.description)?
    {
        label = d;
    }
    if label.is_empty()
        && let Some(tuie) = copy_attr(ctx, el, &attrs.title_ui_element)?
        && validate_title_ui_element(ctx, pid, pinned_window, &tuie, attrs, viewport, r)?
    {
        let mut t = get_string_attr(ctx, &tuie, &attrs.value)?.unwrap_or_default();
        if t.is_empty()
            && let Some(s) = get_string_attr(ctx, &tuie, &attrs.title)?
        {
            t = s;
        }
        label = t;
    }
    if label.len() > MAX_TEXT_BYTES {
        return Err(UiEngineCode::BoundsExceeded);
    }

    let enabled = get_bool_attr(ctx, el, &attrs.enabled)?.unwrap_or_default();

    let role_enum = role_to_enum(&role);

    // Read value ONLY for a visible, known-nonsecure ordinary text field.
    let value = if role == "AXTextField" && ordinary_textfield_subrole && !secure && own_visible {
        get_string_attr(ctx, el, &attrs.value)?
    } else {
        None
    };
    if let Some(v) = &value
        && v.len() > MAX_TEXT_BYTES
    {
        return Err(UiEngineCode::BoundsExceeded);
    }

    let settable = if role == "AXTextField" && ordinary_textfield_subrole && !secure && own_visible
    {
        is_attr_settable(ctx, el, &attrs.value)?
    } else {
        false
    };
    let readonly = role == "AXTextField" && !settable;

    // Static visible AXStaticText goes to `texts` only.
    if role == "AXStaticText"
        && own_visible
        && let Some(t) = get_string_attr(ctx, el, &attrs.value)?
        && !t.is_empty()
    {
        if t.len() > MAX_TEXT_BYTES {
            return Err(UiEngineCode::BoundsExceeded);
        }
        if texts.len() >= MAX_TEXTS {
            return Err(UiEngineCode::BoundsExceeded);
        }
        *budget = budget
            .checked_add(t.len())
            .ok_or(UiEngineCode::BoundsExceeded)?;
        if *budget > MAX_SHARED_BUDGET {
            return Err(UiEngineCode::BoundsExceeded);
        }
        texts.push(t);
    }

    // Collect controls (Button / TextField / Other), skipping structural
    // containers.
    if !is_structural_role(&role) {
        if controls.len() >= MAX_CONTROLS {
            return Err(UiEngineCode::BoundsExceeded);
        }
        *budget = budget
            .checked_add(label.len())
            .ok_or(UiEngineCode::BoundsExceeded)?;
        if let Some(v) = &value {
            *budget = budget
                .checked_add(v.len())
                .ok_or(UiEngineCode::BoundsExceeded)?;
        }
        if *budget > MAX_SHARED_BUDGET {
            return Err(UiEngineCode::BoundsExceeded);
        }
        // SAFETY: el is a borrowed CF object owned by the caller; we retain.
        let element = unsafe { RetainedCf::from_borrowed(el.ptr()) }
            .ok_or(UiEngineCode::BackendUnavailable)?;
        controls.push(CapturedControl {
            element,
            role: role_enum,
            label,
            value,
            enabled,
            visible: own_visible,
            secure,
            readonly,
            settable,
        });
    }

    ctx.check()?;

    // Prefer the visible-child subset. For scroll/list/outline/table, where
    // offscreen children matter, require that visible subset; never fall back
    // to AXChildren in that case.
    let vis = copy_element_array_attr_opt(ctx, el, &attrs.visible_children, MAX_CHILDREN_PER_NODE)?;
    let children: Vec<RetainedCf> = match vis {
        Some(v) => v,
        None => {
            if is_scroll_like_role(&role) {
                Vec::new()
            } else {
                copy_element_array_attr_opt(ctx, el, &attrs.children, MAX_CHILDREN_PER_NODE)?
                    .unwrap_or_default()
            }
        }
    };
    if children.len() > MAX_CHILDREN_PER_NODE {
        return Err(UiEngineCode::BoundsExceeded);
    }

    let child_clip = viewport.intersect(&r);
    for child in children.iter() {
        if !child.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
            return Err(UiEngineCode::BackendUnavailable);
        }
        traverse_node(
            ctx,
            pid,
            pinned_window,
            child,
            depth + 1,
            child_clip,
            window_rect,
            attrs,
            visited,
            seen,
            controls,
            texts,
            budget,
        )?;
    }
    Ok(())
}

pub(super) fn verify_element_belongs_to_window(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    window: &RetainedCf,
    pid: u32,
) -> Result<(), UiEngineCode> {
    validate_element(ctx, el, pid)?;
    let window_attr_name = make_cfstring("AXWindow")?;
    let el_window = match copy_attr(ctx, el, &window_attr_name)? {
        Some(w) => w,
        None => return Err(UiEngineCode::Stale),
    };
    if !el_window.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
        return Err(UiEngineCode::Stale);
    }
    validate_element(ctx, &el_window, pid)?;
    if !el_window.equal(window) {
        return Err(UiEngineCode::Stale);
    }
    Ok(())
}
