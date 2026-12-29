// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{
    AtomicBool, Instant, MAX_ACTION_NAMES, MAX_TEXT_BYTES, MAX_UTF16_UNITS, Ordering, UiEngineCode,
    ffi,
};

pub(super) struct RetainedCf {
    ptr: ffi::CFTypeRef,
}

impl RetainedCf {
    /// SAFETY: `ptr` must be a CF value already owned by the caller (Create
    /// Rule or a previous retain), or null.
    pub(super) unsafe fn from_owned(ptr: ffi::CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(RetainedCf { ptr })
        }
    }

    /// SAFETY: `ptr` must be a valid CF value (borrowed reference).
    pub(super) unsafe fn from_borrowed(ptr: ffi::CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: caller guarantees the pointer is a valid CF object; the
        // returned pointer is a retained, owned reference we now own.
        let r = unsafe { ffi::CFRetain(ptr) };
        if r.is_null() {
            None
        } else {
            Some(RetainedCf { ptr: r })
        }
    }

    pub(super) fn ptr(&self) -> ffi::CFTypeRef {
        self.ptr
    }

    fn kind(&self) -> ffi::CFTypeID {
        // SAFETY: `self.ptr` is a live CF object we own.
        unsafe { ffi::CFGetTypeID(self.ptr) }
    }

    pub(super) fn is_kind(&self, tid: ffi::CFTypeID) -> bool {
        self.kind() == tid
    }

    pub(super) fn equal(&self, other: &RetainedCf) -> bool {
        // SAFETY: both pointers are live CF objects we own.
        unsafe { ffi::CFEqual(self.ptr, other.ptr) != 0 }
    }
}

impl Drop for RetainedCf {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is a non-null CF object we own and have not
        // released yet. There is exactly one release per RetainedCf.
        unsafe {
            ffi::CFRelease(self.ptr);
        }
    }
}

pub(super) fn make_cfstring(s: &str) -> Result<RetainedCf, UiEngineCode> {
    let bytes = s.as_bytes();
    if bytes.len() > MAX_TEXT_BYTES {
        return Err(UiEngineCode::BoundsExceeded);
    }
    // SAFETY: inputs are local, non-null, correctly typed.
    let ptr = unsafe {
        ffi::CFStringCreateWithBytes(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as ffi::CFIndex,
            ffi::CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    // SAFETY: CFStringCreateWithBytes follows the Create Rule; on success we
    // own the returned reference and will release it via RetainedCf.
    unsafe { RetainedCf::from_owned(ptr) }.ok_or(UiEngineCode::BackendUnavailable)
}

fn set_ax_timeout_raw(el: &RetainedCf, deadline: Instant) -> Result<(), UiEngineCode> {
    let now = Instant::now();
    if now >= deadline {
        return Err(UiEngineCode::Expired);
    }
    let secs = (deadline - now).as_secs_f64();
    if !secs.is_finite() || secs <= 0.0 {
        return Err(UiEngineCode::Expired);
    }
    let secs = secs as f32;
    if !secs.is_finite() || secs <= 0.0 {
        return Err(UiEngineCode::Expired);
    }
    // SAFETY: `el` is a live AXUIElementRef we own; secs is strictly positive.
    let err = unsafe { ffi::AXUIElementSetMessagingTimeout(el.ptr(), secs) };
    if err != ffi::K_AX_ERROR_SUCCESS {
        return Err(UiEngineCode::BackendUnavailable);
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct OpCtx<'a> {
    pub(super) deadline: Instant,
    pub(super) cancel: &'a AtomicBool,
}

impl<'a> OpCtx<'a> {
    pub(super) fn check(&self) -> Result<(), UiEngineCode> {
        if self.cancel.load(Ordering::SeqCst) || Instant::now() >= self.deadline {
            Err(UiEngineCode::Expired)
        } else {
            Ok(())
        }
    }
}

pub(super) fn map_ax_err(e: ffi::AXError) -> UiEngineCode {
    match e {
        ffi::K_AX_ERROR_INVALIDUIELEMENT => UiEngineCode::Stale,
        ffi::K_AX_ERROR_APIDISABLED => UiEngineCode::PermissionDenied,
        _ => UiEngineCode::BackendUnavailable,
    }
}

/// Set the AX messaging timeout for exactly this validated object to the
/// positive remaining original deadline; check the context before and after.
pub(super) fn ax_begin(ctx: OpCtx<'_>, el: &RetainedCf) -> Result<(), UiEngineCode> {
    ctx.check()?;
    if !el.is_kind(unsafe { ffi::AXUIElementGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    set_ax_timeout_raw(el, ctx.deadline)?;
    ctx.check()
}

pub(super) fn copy_attr(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    attr: &RetainedCf,
) -> Result<Option<RetainedCf>, UiEngineCode> {
    if !attr.is_kind(unsafe { ffi::CFStringGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    ax_begin(ctx, el)?;
    let mut out: ffi::CFTypeRef = std::ptr::null();
    // SAFETY: el, attr are live; out is a local out-parameter. Any non-null
    // result, on success or error, is a Create-Rule reference we own.
    let err = unsafe { ffi::AXUIElementCopyAttributeValue(el.ptr(), attr.ptr(), &mut out) };
    // SAFETY: on success the Create Rule transferred ownership of `out` to
    // us; on error a non-null out is still an owned reference to release.
    let owned = unsafe { RetainedCf::from_owned(out) };
    ctx.check()?;
    if err == ffi::K_AX_ERROR_ATTRIBUTE_UNSUPPORTED || err == ffi::K_AX_ERROR_NOVALUE {
        return Ok(None);
    }
    if err != ffi::K_AX_ERROR_SUCCESS {
        return Err(map_ax_err(err));
    }
    owned.map(Some).ok_or(UiEngineCode::BackendUnavailable)
}

pub(super) fn get_bool_attr(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    attr: &RetainedCf,
) -> Result<Option<bool>, UiEngineCode> {
    let v = match copy_attr(ctx, el, attr)? {
        Some(v) => v,
        None => return Ok(None),
    };
    if !v.is_kind(unsafe { ffi::CFBooleanGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    // SAFETY: v is a CFBoolean we own.
    let b = unsafe { ffi::CFBooleanGetValue(v.ptr()) };
    Ok(Some(b != 0))
}

fn cfstring_to_string(ctx: OpCtx<'_>, s: &RetainedCf) -> Result<String, UiEngineCode> {
    ctx.check()?;
    if !s.is_kind(unsafe { ffi::CFStringGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    // SAFETY: s is a CFString we own.
    let len = unsafe { ffi::CFStringGetLength(s.ptr()) };
    ctx.check()?;
    if len < 0 {
        return Err(UiEngineCode::BackendUnavailable);
    }
    if len as usize > MAX_UTF16_UNITS {
        return Err(UiEngineCode::BoundsExceeded);
    }
    if len == 0 {
        return Ok(String::new());
    }
    let range = ffi::CFRange {
        location: 0,
        length: len,
    };
    let mut buf = vec![0u8; MAX_TEXT_BYTES];
    let mut used: ffi::CFIndex = 0;
    // SAFETY: buf is a caller-owned buffer of MAX_TEXT_BYTES; used is local.
    let got = unsafe {
        ffi::CFStringGetBytes(
            s.ptr(),
            range,
            ffi::CF_STRING_ENCODING_UTF8,
            0,
            0,
            buf.as_mut_ptr(),
            MAX_TEXT_BYTES as ffi::CFIndex,
            &mut used,
        )
    };
    ctx.check()?;
    if got != len {
        // Partial conversion: the output buffer was too small.
        return Err(UiEngineCode::BoundsExceeded);
    }
    if used < 0 || used as usize > MAX_TEXT_BYTES {
        return Err(UiEngineCode::BoundsExceeded);
    }
    buf.truncate(used as usize);
    String::from_utf8(buf).map_err(|_| UiEngineCode::BackendUnavailable)
}

pub(super) fn get_string_attr(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    attr: &RetainedCf,
) -> Result<Option<String>, UiEngineCode> {
    let v = match copy_attr(ctx, el, attr)? {
        Some(v) => v,
        None => return Ok(None),
    };
    if !v.is_kind(unsafe { ffi::CFStringGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    Ok(Some(cfstring_to_string(ctx, &v)?))
}

/// Classification of a successfully-read subrole string. Only these exact
/// strings are recognized; any other string is ineligible.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SubroleClass {
    Ordinary,
    Secure,
    CloseButton,
    ZoomButton,
    MinimizeButton,
    FullScreenButton,
    Ineligible,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SubroleRead {
    /// AXErrorAttributeUnsupported: subrole is absent, so the role alone is
    /// sufficient and the node is ordinary-compatible.
    AttributeUnsupported,
    /// Subrole attribute present with a recognized or unrecognized string.
    Present(SubroleClass),
    /// AXErrorNoValue: ineligible.
    NoValue,
}

fn classify_subrole_string(s: &str) -> SubroleClass {
    match s {
        "" | "AXUnknown" => SubroleClass::Ordinary,
        "AXSecureTextField" => SubroleClass::Secure,
        "AXCloseButton" => SubroleClass::CloseButton,
        "AXZoomButton" => SubroleClass::ZoomButton,
        "AXMinimizeButton" => SubroleClass::MinimizeButton,
        "AXFullScreenButton" => SubroleClass::FullScreenButton,
        _ => SubroleClass::Ineligible,
    }
}

/// Status-aware AXSubrole reader: distinguishes AttributeUnsupported (ordinary
/// compatible) from NoValue (ineligible), a present but unknown string
/// (ineligible), and malformed values / operational errors (fail closed). The
/// generic copy_attr path collapses Unsupported and NoValue into None, so this
/// dedicated reader is required; existing copy_attr callers are unchanged.
pub(super) fn read_subrole(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    attrs: &AttrCache,
) -> Result<SubroleRead, UiEngineCode> {
    if !attrs.subrole.is_kind(unsafe { ffi::CFStringGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    ax_begin(ctx, el)?;
    let mut out: ffi::CFTypeRef = std::ptr::null();
    // SAFETY: el and attrs.subrole are live; out is a local out-parameter.
    let err =
        unsafe { ffi::AXUIElementCopyAttributeValue(el.ptr(), attrs.subrole.ptr(), &mut out) };
    // SAFETY: any non-null result, on success or error, is a Create-Rule
    // reference we own; wrap it in RAII before any check/error branch.
    let owned = unsafe { RetainedCf::from_owned(out) };
    ctx.check()?;
    if err == ffi::K_AX_ERROR_ATTRIBUTE_UNSUPPORTED {
        // An Unsupported error must not carry a contradictory value.
        if owned.is_some() {
            return Err(UiEngineCode::BackendUnavailable);
        }
        return Ok(SubroleRead::AttributeUnsupported);
    }
    if err == ffi::K_AX_ERROR_NOVALUE {
        if owned.is_some() {
            return Err(UiEngineCode::BackendUnavailable);
        }
        return Ok(SubroleRead::NoValue);
    }
    if err != ffi::K_AX_ERROR_SUCCESS {
        // Operational error: fail closed. `owned` is released on drop.
        return Err(map_ax_err(err));
    }
    let v = owned.ok_or(UiEngineCode::BackendUnavailable)?;
    if !v.is_kind(unsafe { ffi::CFStringGetTypeID() }) {
        // Malformed (non-string) value: fail closed.
        return Err(UiEngineCode::BackendUnavailable);
    }
    let s = cfstring_to_string(ctx, &v)?;
    Ok(SubroleRead::Present(classify_subrole_string(&s)))
}

pub(super) fn is_attr_settable(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    attr: &RetainedCf,
) -> Result<bool, UiEngineCode> {
    if !attr.is_kind(unsafe { ffi::CFStringGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    ax_begin(ctx, el)?;
    let mut b: ffi::Boolean = 0;
    // SAFETY: el, attr are live; b is a local out-parameter.
    let err = unsafe { ffi::AXUIElementIsAttributeSettable(el.ptr(), attr.ptr(), &mut b) };
    ctx.check()?;
    if err == ffi::K_AX_ERROR_ATTRIBUTE_UNSUPPORTED || err == ffi::K_AX_ERROR_NOVALUE {
        return Ok(false);
    }
    if err != ffi::K_AX_ERROR_SUCCESS {
        return Err(map_ax_err(err));
    }
    Ok(b != 0)
}

#[derive(Clone, Copy)]
pub(super) struct Rect {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) w: f64,
    pub(super) h: f64,
}

impl Rect {
    fn is_finite_positive(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.w.is_finite()
            && self.h.is_finite()
            && self.w > 0.0
            && self.h > 0.0
            && self.x.abs() < 1.0e9
            && self.y.abs() < 1.0e9
            && self.w < 1.0e9
            && self.h < 1.0e9
    }
    pub(super) fn contains(&self, o: &Rect) -> bool {
        o.x >= self.x
            && o.y >= self.y
            && o.x + o.w <= self.x + self.w
            && o.y + o.h <= self.y + self.h
    }
    pub(super) fn intersect(&self, o: &Rect) -> Rect {
        let x1 = self.x.max(o.x);
        let y1 = self.y.max(o.y);
        let x2 = (self.x + self.w).min(o.x + o.w);
        let y2 = (self.y + self.h).min(o.y + o.h);
        Rect {
            x: x1,
            y: y1,
            w: (x2 - x1).max(0.0),
            h: (y2 - y1).max(0.0),
        }
    }
}

fn get_ax_point(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    attr: &RetainedCf,
) -> Result<Option<ffi::CGPoint>, UiEngineCode> {
    let v = match copy_attr(ctx, el, attr)? {
        Some(v) => v,
        None => return Ok(None),
    };
    if !v.is_kind(unsafe { ffi::AXValueGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    // SAFETY: v is an AXValue we own.
    let t = unsafe { ffi::AXValueGetType(v.ptr()) };
    if t != ffi::AX_VALUE_CGPOINT_TYPE {
        return Err(UiEngineCode::BackendUnavailable);
    }
    let mut p = ffi::CGPoint { x: 0.0, y: 0.0 };
    // SAFETY: p is a correctly sized, correctly aligned CGPoint.
    let ok = unsafe { ffi::AXValueGetValue(v.ptr(), t, &mut p as *mut _ as *mut _) };
    ctx.check()?;
    if ok == 0 {
        return Err(UiEngineCode::BackendUnavailable);
    }
    Ok(Some(p))
}

fn get_ax_size(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    attr: &RetainedCf,
) -> Result<Option<ffi::CGSize>, UiEngineCode> {
    let v = match copy_attr(ctx, el, attr)? {
        Some(v) => v,
        None => return Ok(None),
    };
    if !v.is_kind(unsafe { ffi::AXValueGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    // SAFETY: v is an AXValue we own.
    let t = unsafe { ffi::AXValueGetType(v.ptr()) };
    if t != ffi::AX_VALUE_CGSIZE_TYPE {
        return Err(UiEngineCode::BackendUnavailable);
    }
    let mut s = ffi::CGSize {
        width: 0.0,
        height: 0.0,
    };
    // SAFETY: s is a correctly sized, correctly aligned CGSize.
    let ok = unsafe { ffi::AXValueGetValue(v.ptr(), t, &mut s as *mut _ as *mut _) };
    ctx.check()?;
    if ok == 0 {
        return Err(UiEngineCode::BackendUnavailable);
    }
    Ok(Some(s))
}

pub(super) fn get_rect(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    pos_attr: &RetainedCf,
    size_attr: &RetainedCf,
) -> Result<Option<Rect>, UiEngineCode> {
    let p = match get_ax_point(ctx, el, pos_attr)? {
        Some(p) => p,
        None => return Ok(None),
    };
    let s = match get_ax_size(ctx, el, size_attr)? {
        Some(s) => s,
        None => return Ok(None),
    };
    let r = Rect {
        x: p.x,
        y: p.y,
        w: s.width,
        h: s.height,
    };
    if !r.is_finite_positive() {
        return Err(UiEngineCode::BackendUnavailable);
    }
    Ok(Some(r))
}

pub(super) fn copy_element_array_attr_opt(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
    attr: &RetainedCf,
    max_count: usize,
) -> Result<Option<Vec<RetainedCf>>, UiEngineCode> {
    if !attr.is_kind(unsafe { ffi::CFStringGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    ax_begin(ctx, el)?;
    let mut count: ffi::CFIndex = 0;
    // SAFETY: el, attr are live; count is a local out-parameter.
    let err = unsafe { ffi::AXUIElementGetAttributeValueCount(el.ptr(), attr.ptr(), &mut count) };
    ctx.check()?;
    if err == ffi::K_AX_ERROR_ATTRIBUTE_UNSUPPORTED || err == ffi::K_AX_ERROR_NOVALUE {
        return Ok(None);
    }
    if err != ffi::K_AX_ERROR_SUCCESS {
        return Err(map_ax_err(err));
    }
    if count < 0 {
        return Err(UiEngineCode::BackendUnavailable);
    }
    if count as usize > max_count {
        return Err(UiEngineCode::BoundsExceeded);
    }
    if count == 0 {
        return Ok(Some(Vec::new()));
    }
    ax_begin(ctx, el)?;
    let mut arr: ffi::CFArrayRef = std::ptr::null();
    // SAFETY: el, attr are live; arr is a local out-parameter; count is
    // bounded and positive.
    let err =
        unsafe { ffi::AXUIElementCopyAttributeValues(el.ptr(), attr.ptr(), 0, count, &mut arr) };
    // SAFETY: on success the Create Rule transferred ownership of `arr` to
    // us; on error a non-null arr is still an owned reference to release.
    let arr_owned = unsafe { RetainedCf::from_owned(arr) };
    ctx.check()?;
    if err != ffi::K_AX_ERROR_SUCCESS {
        return Err(map_ax_err(err));
    }
    let arr = arr_owned.ok_or(UiEngineCode::BackendUnavailable)?;
    if !arr.is_kind(unsafe { ffi::CFArrayGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    // SAFETY: arr is a CFArray we own.
    let real = unsafe { ffi::CFArrayGetCount(arr.ptr()) };
    if real != count {
        return Err(UiEngineCode::Stale);
    }
    let mut out: Vec<RetainedCf> = Vec::with_capacity(real as usize);
    for i in 0..real {
        ctx.check()?;
        // SAFETY: arr is a live CFArray we own; i is within bounds.
        let item = unsafe { ffi::CFArrayGetValueAtIndex(arr.ptr(), i) };
        if item.is_null() {
            return Err(UiEngineCode::BackendUnavailable);
        }
        // SAFETY: item is a borrowed CF value owned by the array we own.
        let r =
            unsafe { RetainedCf::from_borrowed(item) }.ok_or(UiEngineCode::BackendUnavailable)?;
        out.push(r);
    }
    Ok(Some(out))
}

pub(super) fn copy_action_names(
    ctx: OpCtx<'_>,
    el: &RetainedCf,
) -> Result<Vec<String>, UiEngineCode> {
    ax_begin(ctx, el)?;
    let mut arr: ffi::CFArrayRef = std::ptr::null();
    // SAFETY: el is live; arr is a local out-parameter.
    let err = unsafe { ffi::AXUIElementCopyActionNames(el.ptr(), &mut arr) };
    // SAFETY: on success the Create Rule transferred ownership of `arr` to
    // us; on error a non-null arr is still an owned reference to release.
    let arr_owned = unsafe { RetainedCf::from_owned(arr) };
    ctx.check()?;
    if err == ffi::K_AX_ERROR_ACTION_UNSUPPORTED || err == ffi::K_AX_ERROR_ATTRIBUTE_UNSUPPORTED {
        return Ok(Vec::new());
    }
    if err != ffi::K_AX_ERROR_SUCCESS {
        return Err(map_ax_err(err));
    }
    let arr = arr_owned.ok_or(UiEngineCode::BackendUnavailable)?;
    if !arr.is_kind(unsafe { ffi::CFArrayGetTypeID() }) {
        return Err(UiEngineCode::BackendUnavailable);
    }
    // SAFETY: arr is a CFArray we own.
    let n = unsafe { ffi::CFArrayGetCount(arr.ptr()) };
    if n < 0 {
        return Err(UiEngineCode::BackendUnavailable);
    }
    if n as usize > MAX_ACTION_NAMES {
        return Err(UiEngineCode::BoundsExceeded);
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        ctx.check()?;
        // SAFETY: arr is a live CFArray we own; i is within bounds.
        let item = unsafe { ffi::CFArrayGetValueAtIndex(arr.ptr(), i) };
        if item.is_null() {
            return Err(UiEngineCode::BackendUnavailable);
        }
        // SAFETY: item is a borrowed CF value owned by the array we own.
        let r =
            unsafe { RetainedCf::from_borrowed(item) }.ok_or(UiEngineCode::BackendUnavailable)?;
        if !r.is_kind(unsafe { ffi::CFStringGetTypeID() }) {
            return Err(UiEngineCode::BackendUnavailable);
        }
        let s = cfstring_to_string(ctx, &r)?;
        out.push(s);
    }
    Ok(out)
}

pub(super) struct AttrCache {
    pub(super) title: RetainedCf,
    pub(super) description: RetainedCf,
    pub(super) value: RetainedCf,
    pub(super) role: RetainedCf,
    pub(super) subrole: RetainedCf,
    pub(super) enabled: RetainedCf,
    pub(super) position: RetainedCf,
    pub(super) size: RetainedCf,
    pub(super) hidden: RetainedCf,
    pub(super) minimized: RetainedCf,
    pub(super) windows: RetainedCf,
    pub(super) children: RetainedCf,
    pub(super) visible_children: RetainedCf,
    pub(super) title_ui_element: RetainedCf,
    pub(super) window_name: RetainedCf,
}

impl AttrCache {
    pub(super) fn new() -> Result<Self, UiEngineCode> {
        Ok(AttrCache {
            title: make_cfstring("AXTitle")?,
            description: make_cfstring("AXDescription")?,
            value: make_cfstring("AXValue")?,
            role: make_cfstring("AXRole")?,
            subrole: make_cfstring("AXSubrole")?,
            enabled: make_cfstring("AXEnabled")?,
            position: make_cfstring("AXPosition")?,
            size: make_cfstring("AXSize")?,
            hidden: make_cfstring("AXHidden")?,
            minimized: make_cfstring("AXMinimized")?,
            windows: make_cfstring("AXWindows")?,
            children: make_cfstring("AXChildren")?,
            visible_children: make_cfstring("AXVisibleChildren")?,
            title_ui_element: make_cfstring("AXTitleUIElement")?,
            window_name: make_cfstring("AXWindow")?,
        })
    }
}

#[cfg(test)]
mod subrole_classification_tests {
    use super::*;

    #[test]
    fn empty_and_unknown_are_ordinary() {
        assert_eq!(classify_subrole_string(""), SubroleClass::Ordinary);
        assert_eq!(classify_subrole_string("AXUnknown"), SubroleClass::Ordinary);
    }

    #[test]
    fn secure_and_window_buttons_are_recognized() {
        assert_eq!(
            classify_subrole_string("AXSecureTextField"),
            SubroleClass::Secure
        );
        assert_eq!(
            classify_subrole_string("AXCloseButton"),
            SubroleClass::CloseButton
        );
        assert_eq!(
            classify_subrole_string("AXZoomButton"),
            SubroleClass::ZoomButton
        );
        assert_eq!(
            classify_subrole_string("AXMinimizeButton"),
            SubroleClass::MinimizeButton
        );
        assert_eq!(
            classify_subrole_string("AXFullScreenButton"),
            SubroleClass::FullScreenButton
        );
    }

    #[test]
    fn unknown_strings_are_ineligible() {
        assert_eq!(
            classify_subrole_string("AXCustomThing"),
            SubroleClass::Ineligible
        );
        assert_eq!(
            classify_subrole_string("AXNextButton"),
            SubroleClass::Ineligible
        );
    }
}
