// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::json::JsonValue;
use crate::model_client::Deadline;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const UI_BOUNDS_EXCEEDED: &str = "UI_BOUNDS_EXCEEDED";
pub const INVALID_ARGUMENTS: &str = "INVALID_ARGUMENTS";
pub const UI_DENIED: &str = "UI_DENIED";
pub const UI_PERMISSION_DENIED: &str = "UI_PERMISSION_DENIED";
pub const UI_STALE: &str = "UI_STALE";
pub const UI_EXPIRED: &str = "UI_EXPIRED";
pub const UI_VERIFIED: &str = "UI_VERIFIED";
pub const UI_POSTCONDITION_UNVERIFIED: &str = "UI_POSTCONDITION_UNVERIFIED";

static GLOBAL_PERMIT_SEQ: AtomicU64 = AtomicU64::new(1);
static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);

fn check_execution(cancel: &AtomicBool, deadline: Deadline) -> Result<(), &'static str> {
    if cancel.load(Ordering::Acquire) {
        return Err("CANCELLED");
    }
    if std::time::Instant::now() >= deadline {
        return Err("BUDGET_EXHAUSTED");
    }
    Ok(())
}

fn next_global_permit_id() -> Result<u64, &'static str> {
    let mut curr = GLOBAL_PERMIT_SEQ.load(Ordering::Acquire);
    loop {
        if curr == 0 || curr == u64::MAX {
            let _ = GLOBAL_PERMIT_SEQ.compare_exchange(
                curr,
                u64::MAX,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            return Err(UI_DENIED);
        }
        let next = curr + 1;
        match GLOBAL_PERMIT_SEQ.compare_exchange_weak(
            curr,
            next,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(prev) => return Ok(prev),
            Err(actual) => curr = actual,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiKind {
    Browser,
    Computer,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    kind: UiKind,
    host: String,
    surface: String,
    destination: String,
    revision: u64,
    marker: String,
    refs: Vec<String>,
}

impl Snapshot {
    pub fn new(
        kind: UiKind,
        host: &str,
        surface: &str,
        destination: &str,
        revision: u64,
        marker: &str,
        refs: &[&str],
    ) -> Result<Snapshot, &'static str> {
        if refs.len() > 128 {
            return Err(UI_BOUNDS_EXCEEDED);
        }
        if host.len() > 128 || surface.len() > 128 || destination.len() > 2048 || marker.len() > 512
        {
            return Err(UI_BOUNDS_EXCEEDED);
        }
        let mut total: usize = host
            .len()
            .saturating_add(surface.len())
            .saturating_add(destination.len())
            .saturating_add(marker.len());
        for r in refs {
            if r.len() > 128 {
                return Err(UI_BOUNDS_EXCEEDED);
            }
            total = total.saturating_add(r.len());
        }
        if total > 16384 {
            return Err(UI_BOUNDS_EXCEEDED);
        }
        if revision == 0 {
            return Err(INVALID_ARGUMENTS);
        }
        if !valid_id(host) || !valid_id(surface) {
            return Err(INVALID_ARGUMENTS);
        }
        validate_destination(kind, destination)?;
        for i in 0..refs.len() {
            if !valid_id(refs[i]) {
                return Err(INVALID_ARGUMENTS);
            }
            for j in 0..i {
                if refs[i] == refs[j] {
                    return Err(INVALID_ARGUMENTS);
                }
            }
        }
        Ok(Snapshot {
            kind,
            host: host.to_string(),
            surface: surface.to_string(),
            destination: destination.to_string(),
            revision,
            marker: marker.to_string(),
            refs: refs.iter().map(|s| s.to_string()).collect(),
        })
    }

    pub fn kind(&self) -> UiKind {
        self.kind
    }
    pub fn host(&self) -> &str {
        &self.host
    }
    pub fn surface(&self) -> &str {
        &self.surface
    }
    pub fn destination(&self) -> &str {
        &self.destination
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn marker(&self) -> &str {
        &self.marker
    }
    pub fn contains_ref(&self, r: &str) -> bool {
        self.refs.iter().any(|item| item.as_str() == r)
    }
}

#[derive(Debug, Clone)]
pub struct OperatorGrant {
    kind: UiKind,
    host: String,
    surface: String,
    destinations: Vec<String>,
    actions: Vec<String>,
    marker: String,
    expires_at: u64,
}

impl OperatorGrant {
    pub fn parse(val: &JsonValue) -> Result<Self, &'static str> {
        let pairs = match val {
            JsonValue::Object(p) => p,
            _ => return Err(INVALID_ARGUMENTS),
        };
        if pairs.len() != 7 {
            return Err(if pairs.len() > 7 {
                UI_BOUNDS_EXCEEDED
            } else {
                INVALID_ARGUMENTS
            });
        }
        let mut total_str_bytes: usize = 0;
        let mut key_mask: u8 = 0;
        for (k, v) in pairs {
            if k.len() > 64 {
                return Err(UI_BOUNDS_EXCEEDED);
            }
            match k.as_str() {
                "kind" => {
                    if (key_mask & 1) != 0 {
                        return Err(INVALID_ARGUMENTS);
                    }
                    key_mask |= 1;
                    match v {
                        JsonValue::String(s) => {
                            if s.len() > 64 {
                                return Err(UI_BOUNDS_EXCEEDED);
                            }
                            total_str_bytes = total_str_bytes.saturating_add(s.len());
                        }
                        _ => return Err(INVALID_ARGUMENTS),
                    }
                }
                "host" => {
                    if (key_mask & 2) != 0 {
                        return Err(INVALID_ARGUMENTS);
                    }
                    key_mask |= 2;
                    match v {
                        JsonValue::String(s) => {
                            if s.len() > 128 {
                                return Err(UI_BOUNDS_EXCEEDED);
                            }
                            total_str_bytes = total_str_bytes.saturating_add(s.len());
                        }
                        _ => return Err(INVALID_ARGUMENTS),
                    }
                }
                "surface" => {
                    if (key_mask & 4) != 0 {
                        return Err(INVALID_ARGUMENTS);
                    }
                    key_mask |= 4;
                    match v {
                        JsonValue::String(s) => {
                            if s.len() > 128 {
                                return Err(UI_BOUNDS_EXCEEDED);
                            }
                            total_str_bytes = total_str_bytes.saturating_add(s.len());
                        }
                        _ => return Err(INVALID_ARGUMENTS),
                    }
                }
                "destinations" => {
                    if (key_mask & 8) != 0 {
                        return Err(INVALID_ARGUMENTS);
                    }
                    key_mask |= 8;
                    match v {
                        JsonValue::Array(arr) => {
                            if arr.is_empty() {
                                return Err(INVALID_ARGUMENTS);
                            }
                            if arr.len() > 16 {
                                return Err(UI_BOUNDS_EXCEEDED);
                            }
                            for item in arr {
                                match item {
                                    JsonValue::String(s) => {
                                        if s.len() > 2048 {
                                            return Err(UI_BOUNDS_EXCEEDED);
                                        }
                                        total_str_bytes = total_str_bytes.saturating_add(s.len());
                                    }
                                    _ => return Err(INVALID_ARGUMENTS),
                                }
                            }
                        }
                        _ => return Err(INVALID_ARGUMENTS),
                    }
                }
                "actions" => {
                    if (key_mask & 16) != 0 {
                        return Err(INVALID_ARGUMENTS);
                    }
                    key_mask |= 16;
                    match v {
                        JsonValue::Array(arr) => {
                            if arr.is_empty() {
                                return Err(INVALID_ARGUMENTS);
                            }
                            if arr.len() > 2 {
                                return Err(UI_BOUNDS_EXCEEDED);
                            }
                            for item in arr {
                                match item {
                                    JsonValue::String(s) => {
                                        if s.len() > 64 {
                                            return Err(UI_BOUNDS_EXCEEDED);
                                        }
                                        total_str_bytes = total_str_bytes.saturating_add(s.len());
                                    }
                                    _ => return Err(INVALID_ARGUMENTS),
                                }
                            }
                        }
                        _ => return Err(INVALID_ARGUMENTS),
                    }
                }
                "marker" => {
                    if (key_mask & 32) != 0 {
                        return Err(INVALID_ARGUMENTS);
                    }
                    key_mask |= 32;
                    match v {
                        JsonValue::String(s) => {
                            if s.len() > 512 {
                                return Err(UI_BOUNDS_EXCEEDED);
                            }
                            total_str_bytes = total_str_bytes.saturating_add(s.len());
                        }
                        _ => return Err(INVALID_ARGUMENTS),
                    }
                }
                "expires_at" => {
                    if (key_mask & 64) != 0 {
                        return Err(INVALID_ARGUMENTS);
                    }
                    key_mask |= 64;
                    match v {
                        JsonValue::Number(s) => {
                            if s.len() > 20 {
                                return Err(UI_BOUNDS_EXCEEDED);
                            }
                        }
                        _ => return Err(INVALID_ARGUMENTS),
                    }
                }
                _ => return Err(INVALID_ARGUMENTS),
            }
        }
        if key_mask != 127 {
            return Err(INVALID_ARGUMENTS);
        }
        if total_str_bytes > 16384 {
            return Err(UI_BOUNDS_EXCEEDED);
        }

        let mut kind_opt = None;
        let mut host_opt = None;
        let mut surface_opt = None;
        let mut dests_opt = None;
        let mut acts_opt = None;
        let mut marker_opt = None;
        let mut exp_opt = None;

        for (k, v) in pairs {
            match k.as_str() {
                "kind" => {
                    let s = match v {
                        JsonValue::String(s) => s.as_str(),
                        _ => unreachable!(),
                    };
                    let k_val = match s {
                        "browser" => UiKind::Browser,
                        "computer" => UiKind::Computer,
                        _ => return Err(INVALID_ARGUMENTS),
                    };
                    kind_opt = Some(k_val);
                }
                "host" => {
                    let s = match v {
                        JsonValue::String(s) => s.as_str(),
                        _ => unreachable!(),
                    };
                    if !valid_id(s) {
                        return Err(INVALID_ARGUMENTS);
                    }
                    host_opt = Some(s);
                }
                "surface" => {
                    let s = match v {
                        JsonValue::String(s) => s.as_str(),
                        _ => unreachable!(),
                    };
                    if !valid_id(s) {
                        return Err(INVALID_ARGUMENTS);
                    }
                    surface_opt = Some(s);
                }
                "destinations" => {
                    let arr = match v {
                        JsonValue::Array(a) => a,
                        _ => unreachable!(),
                    };
                    dests_opt = Some(arr);
                }
                "actions" => {
                    let arr = match v {
                        JsonValue::Array(a) => a,
                        _ => unreachable!(),
                    };
                    acts_opt = Some(arr);
                }
                "marker" => {
                    let s = match v {
                        JsonValue::String(s) => s.as_str(),
                        _ => unreachable!(),
                    };
                    marker_opt = Some(s);
                }
                "expires_at" => {
                    let s = match v {
                        JsonValue::Number(s) => s.as_str(),
                        _ => unreachable!(),
                    };
                    let exp = parse_lexical_u64(s)?;
                    exp_opt = Some(exp);
                }
                _ => unreachable!(),
            }
        }

        let kind = kind_opt.unwrap();
        let host = host_opt.unwrap();
        let surface = surface_opt.unwrap();
        let dests_arr = dests_opt.unwrap();
        let acts_arr = acts_opt.unwrap();
        let marker = marker_opt.unwrap();
        let expires_at = exp_opt.unwrap();

        for i in 0..dests_arr.len() {
            let d = match &dests_arr[i] {
                JsonValue::String(s) => s.as_str(),
                _ => unreachable!(),
            };
            validate_destination(kind, d)?;
            for previous in &dests_arr[..i] {
                let prev = match previous {
                    JsonValue::String(s) => s.as_str(),
                    _ => unreachable!(),
                };
                if d == prev {
                    return Err(INVALID_ARGUMENTS);
                }
            }
        }

        for i in 0..acts_arr.len() {
            let a = match &acts_arr[i] {
                JsonValue::String(s) => s.as_str(),
                _ => unreachable!(),
            };
            if a != "click" && a != "set_value" {
                return Err(INVALID_ARGUMENTS);
            }
            for previous in &acts_arr[..i] {
                let prev = match previous {
                    JsonValue::String(s) => s.as_str(),
                    _ => unreachable!(),
                };
                if a == prev {
                    return Err(INVALID_ARGUMENTS);
                }
            }
        }

        Ok(OperatorGrant {
            kind,
            host: host.to_string(),
            surface: surface.to_string(),
            destinations: dests_arr
                .iter()
                .map(|item| match item {
                    JsonValue::String(s) => s.clone(),
                    _ => unreachable!(),
                })
                .collect(),
            actions: acts_arr
                .iter()
                .map(|item| match item {
                    JsonValue::String(s) => s.clone(),
                    _ => unreachable!(),
                })
                .collect(),
            marker: marker.to_string(),
            expires_at,
        })
    }
}

pub trait Adapter {
    fn observe(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
    ) -> Result<Snapshot, &'static str>;
    fn act(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
        reference: &str,
        action: &str,
        value: Option<&str>,
    ) -> Result<bool, &'static str>;

    // Existing adapters remain source-compatible. A blocking backend must override
    // these methods to observe cancellation during its own IO, as BridgeAdapter does.
    fn observe_until(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
        cancel: &AtomicBool,
        deadline: Deadline,
    ) -> Result<Snapshot, &'static str> {
        check_execution(cancel, deadline)?;
        let result = self.observe(kind, host, surface);
        check_execution(cancel, deadline)?;
        result
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Preserve the public UI adapter and guard signatures for existing callers"
    )]
    fn act_until(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
        reference: &str,
        action: &str,
        value: Option<&str>,
        cancel: &AtomicBool,
        deadline: Deadline,
    ) -> Result<bool, &'static str> {
        check_execution(cancel, deadline)?;
        let result = self.act(kind, host, surface, reference, action, value);
        check_execution(cancel, deadline)?;
        result
    }
}

struct BoundedAdapter<'a> {
    inner: &'a mut dyn Adapter,
    cancel: &'a AtomicBool,
    deadline: Deadline,
}

impl Adapter for BoundedAdapter<'_> {
    fn observe(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
    ) -> Result<Snapshot, &'static str> {
        self.inner
            .observe_until(kind, host, surface, self.cancel, self.deadline)
    }
    fn act(
        &mut self,
        kind: UiKind,
        host: &str,
        surface: &str,
        reference: &str,
        action: &str,
        value: Option<&str>,
    ) -> Result<bool, &'static str> {
        self.inner.act_until(
            kind,
            host,
            surface,
            reference,
            action,
            value,
            self.cancel,
            self.deadline,
        )
    }
}

pub struct Outcome {
    pub clicked: bool,
    pub verified: bool,
    pub code: &'static str,
}

#[derive(Clone)]
struct BoundPermit {
    id: u64,
    kind: UiKind,
    host: String,
    surface: String,
    initial_destination: String,
    initial_revision: u64,
    initial_marker: String,
    target_destination: String,
    reference: String,
    action: String,
    value: Option<String>,
    post_marker: String,
    expires_at: u64,
}

pub struct Guard {
    grant: Option<OperatorGrant>,
    snapshot: Option<Snapshot>,
    permits: Vec<BoundPermit>,
}

impl Guard {
    pub fn new(grant: Option<OperatorGrant>) -> Self {
        Guard {
            grant,
            snapshot: None,
            permits: Vec::new(),
        }
    }

    pub fn observe(&mut self, snapshot: Snapshot) -> Result<(), &'static str> {
        let grant = match &self.grant {
            Some(g) => g,
            None => return Err(UI_DENIED),
        };
        if snapshot.kind != grant.kind
            || snapshot.host != grant.host
            || snapshot.surface != grant.surface
        {
            return Err(UI_DENIED);
        }
        self.permits.clear();
        self.snapshot = Some(snapshot);
        Ok(())
    }

    pub fn authorize(
        &mut self,
        kind: UiKind,
        args: &JsonValue,
        now: u64,
    ) -> Result<u64, &'static str> {
        let parsed = parse_validate_args(args)?;
        validate_destination(kind, parsed.destination)?;

        if self.permits.len() >= 16 {
            return Err(UI_BOUNDS_EXCEEDED);
        }

        let grant = match &self.grant {
            Some(g) => g,
            None => return Err(UI_DENIED),
        };

        if now >= grant.expires_at {
            return Err(UI_EXPIRED);
        }

        let snap = match &self.snapshot {
            Some(s) => s,
            None => return Err(UI_DENIED),
        };

        if snap.kind != kind || snap.host != parsed.host || snap.surface != parsed.surface {
            return Err(UI_DENIED);
        }
        if grant.kind != kind || grant.host != parsed.host || grant.surface != parsed.surface {
            return Err(UI_DENIED);
        }
        if !grant.actions.iter().any(|a| a == parsed.action) {
            return Err(UI_DENIED);
        }
        if !grant.destinations.iter().any(|d| d == parsed.destination) {
            return Err(UI_DENIED);
        }
        if !snap.contains_ref(parsed.reference) {
            return Err(UI_DENIED);
        }
        if parsed.revision != snap.revision {
            return Err(UI_STALE);
        }

        let permit_id = next_global_permit_id()?;

        self.permits.push(BoundPermit {
            id: permit_id,
            kind,
            host: parsed.host.to_string(),
            surface: parsed.surface.to_string(),
            initial_destination: snap.destination.clone(),
            initial_revision: snap.revision,
            initial_marker: snap.marker.clone(),
            target_destination: parsed.destination.to_string(),
            reference: parsed.reference.to_string(),
            action: parsed.action.to_string(),
            value: parsed.value.map(|v| v.to_string()),
            post_marker: grant.marker.clone(),
            expires_at: grant.expires_at,
        });

        Ok(permit_id)
    }

    pub fn execute(
        &mut self,
        permit: u64,
        kind: UiKind,
        args: &JsonValue,
        now: u64,
        adapter: &mut dyn Adapter,
    ) -> Result<Outcome, &'static str> {
        let parsed = parse_validate_args(args)?;
        validate_destination(kind, parsed.destination)?;

        let permit_idx = self
            .permits
            .iter()
            .position(|p| p.id == permit)
            .ok_or(UI_PERMISSION_DENIED)?;
        let bound = &self.permits[permit_idx];

        if now >= bound.expires_at {
            return Err(UI_EXPIRED);
        }

        if bound.kind != kind
            || bound.host != parsed.host
            || bound.surface != parsed.surface
            || bound.initial_revision != parsed.revision
            || bound.reference != parsed.reference
            || bound.action != parsed.action
            || bound.target_destination != parsed.destination
            || bound.value.as_deref() != parsed.value
        {
            return Err(UI_DENIED);
        }

        let snap = match &self.snapshot {
            Some(s) => s,
            None => return Err(UI_DENIED),
        };

        if snap.kind != bound.kind
            || snap.host != bound.host
            || snap.surface != bound.surface
            || snap.destination != bound.initial_destination
            || snap.revision != bound.initial_revision
            || snap.marker != bound.initial_marker
        {
            return Err(UI_DENIED);
        }

        let bound = self.permits.swap_remove(permit_idx);

        let pre_snap = adapter.observe(bound.kind, &bound.host, &bound.surface)?;
        if pre_snap.kind != bound.kind
            || pre_snap.host != bound.host
            || pre_snap.surface != bound.surface
        {
            return Err(UI_DENIED);
        }
        if pre_snap.revision != bound.initial_revision {
            return Err(UI_STALE);
        }
        if pre_snap.destination != bound.initial_destination
            || pre_snap.marker != bound.initial_marker
            || !pre_snap.contains_ref(&bound.reference)
        {
            return Err(UI_DENIED);
        }

        let act_res = adapter.act(
            bound.kind,
            &bound.host,
            &bound.surface,
            &bound.reference,
            &bound.action,
            bound.value.as_deref(),
        );

        let act_bool = act_res?;

        let post_res = adapter.observe(bound.kind, &bound.host, &bound.surface);

        if !act_bool {
            return Ok(Outcome {
                clicked: false,
                verified: false,
                code: UI_POSTCONDITION_UNVERIFIED,
            });
        }

        match post_res {
            Ok(post_snap) => {
                if post_snap.kind == bound.kind
                    && post_snap.host == bound.host
                    && post_snap.surface == bound.surface
                    && post_snap.revision > bound.initial_revision
                    && post_snap.destination == bound.target_destination
                    && post_snap.marker == bound.post_marker
                {
                    Ok(Outcome {
                        clicked: true,
                        verified: true,
                        code: UI_VERIFIED,
                    })
                } else {
                    Ok(Outcome {
                        clicked: true,
                        verified: false,
                        code: UI_POSTCONDITION_UNVERIFIED,
                    })
                }
            }
            Err(_) => Ok(Outcome {
                clicked: true,
                verified: false,
                code: UI_POSTCONDITION_UNVERIFIED,
            }),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Preserve the public UI adapter and guard signatures for existing callers"
    )]
    pub fn execute_until(
        &mut self,
        permit: u64,
        kind: UiKind,
        args: &JsonValue,
        now: u64,
        adapter: &mut dyn Adapter,
        cancel: &AtomicBool,
        deadline: Deadline,
    ) -> Result<Outcome, &'static str> {
        check_execution(cancel, deadline)?;
        let result = self.execute(
            permit,
            kind,
            args,
            now,
            &mut BoundedAdapter {
                inner: adapter,
                cancel,
                deadline,
            },
        );
        check_execution(cancel, deadline)?;
        result
    }
}

pub fn dispatch_unavailable(
    id: &str,
    kind: UiKind,
    args: &crate::json::JsonValue,
) -> crate::json::JsonValue {
    let parsed = match parse_validate_args(args) {
        Ok(p) => p,
        Err(code) => return crate::tool_protocol::error_response(Some(id), code),
    };
    if let Err(code) = validate_destination(kind, parsed.destination) {
        return crate::tool_protocol::error_response(Some(id), code);
    }
    crate::tool_protocol::error_response(Some(id), "UI_BACKEND_UNAVAILABLE")
}

pub const UI_OBSERVED: &str = "UI_OBSERVED";

pub struct UiSlot {
    grant: OperatorGrant,
    guard: Guard,
    adapter: Box<dyn Adapter>,
}

pub struct UiTools {
    browser: Option<UiSlot>,
    computer: Option<UiSlot>,
}

fn whitelist_code(code: &'static str) -> &'static str {
    match code {
        UI_BOUNDS_EXCEEDED
        | INVALID_ARGUMENTS
        | UI_DENIED
        | UI_PERMISSION_DENIED
        | UI_STALE
        | UI_EXPIRED
        | UI_VERIFIED
        | UI_POSTCONDITION_UNVERIFIED
        | UI_OBSERVED
        | "UI_BACKEND_UNAVAILABLE"
        | "CANCELLED"
        | "BUDGET_EXHAUSTED" => code,
        _ => UI_PERMISSION_DENIED,
    }
}

impl UiTools {
    pub fn new() -> Self {
        Self {
            browser: None,
            computer: None,
        }
    }

    pub fn enabled(&self, kind: UiKind) -> bool {
        match kind {
            UiKind::Browser => self.browser.is_some(),
            UiKind::Computer => self.computer.is_some(),
        }
    }

    pub fn attach(
        &mut self,
        kind: UiKind,
        grant: OperatorGrant,
        adapter: Box<dyn Adapter>,
    ) -> Result<(), &'static str> {
        if grant.kind != kind {
            return Err(UI_DENIED);
        }
        match kind {
            UiKind::Browser => {
                if self.browser.is_some() {
                    return Err(UI_DENIED);
                }
                let guard = Guard::new(Some(grant.clone()));
                self.browser = Some(UiSlot {
                    grant,
                    guard,
                    adapter,
                });
            }
            UiKind::Computer => {
                if self.computer.is_some() {
                    return Err(UI_DENIED);
                }
                let guard = Guard::new(Some(grant.clone()));
                self.computer = Some(UiSlot {
                    grant,
                    guard,
                    adapter,
                });
            }
        }
        Ok(())
    }

    pub fn dispatch(&mut self, id: &str, kind: UiKind, args: &JsonValue, now: u64) -> JsonValue {
        self.dispatch_until(id, kind, args, now, &NEVER_CANCELLED, Deadline::Unlimited)
    }

    pub fn dispatch_until(
        &mut self,
        id: &str,
        kind: UiKind,
        args: &JsonValue,
        now: u64,
        cancel: &AtomicBool,
        deadline: Deadline,
    ) -> JsonValue {
        if let Err(code) = crate::tool_call_id::validate(id) {
            return crate::tool_protocol::error_response(Some(id), whitelist_code(code));
        }
        if let Err(code) = validate_tool_arguments(kind, args) {
            return crate::tool_protocol::error_response(Some(id), whitelist_code(code));
        }
        if let Err(code) = check_execution(cancel, deadline) {
            return crate::tool_protocol::error_response(Some(id), code);
        }

        let slot = match kind {
            UiKind::Browser => match &mut self.browser {
                Some(s) => s,
                None => {
                    return crate::tool_protocol::error_response(
                        Some(id),
                        "UI_BACKEND_UNAVAILABLE",
                    );
                }
            },
            UiKind::Computer => match &mut self.computer {
                Some(s) => s,
                None => {
                    return crate::tool_protocol::error_response(
                        Some(id),
                        "UI_BACKEND_UNAVAILABLE",
                    );
                }
            },
        };

        let action = args.get("action").and_then(|v| v.as_str());
        if action == Some("observe") {
            let host = match args.get("host").and_then(|v| v.as_str()) {
                Some(h) => h,
                None => return crate::tool_protocol::error_response(Some(id), INVALID_ARGUMENTS),
            };
            let surface = match args.get("surface").and_then(|v| v.as_str()) {
                Some(s) => s,
                None => return crate::tool_protocol::error_response(Some(id), INVALID_ARGUMENTS),
            };

            if now >= slot.grant.expires_at {
                return crate::tool_protocol::error_response(Some(id), UI_EXPIRED);
            }
            if slot.grant.host != host || slot.grant.surface != surface {
                return crate::tool_protocol::error_response(Some(id), UI_PERMISSION_DENIED);
            }

            let snapshot = match slot
                .adapter
                .observe_until(kind, host, surface, cancel, deadline)
            {
                Ok(s) => s,
                Err(code) => {
                    return crate::tool_protocol::error_response(Some(id), whitelist_code(code));
                }
            };

            if let Err(code) = slot.guard.observe(snapshot.clone()) {
                return crate::tool_protocol::error_response(Some(id), whitelist_code(code));
            }

            let kind_str = match snapshot.kind {
                UiKind::Browser => "browser",
                UiKind::Computer => "computer",
            };
            let refs_json: Vec<JsonValue> = snapshot
                .refs
                .iter()
                .map(|r| JsonValue::String(r.clone()))
                .collect();
            let snapshot_obj = JsonValue::Object(vec![
                ("kind".to_string(), JsonValue::String(kind_str.to_string())),
                ("host".to_string(), JsonValue::String(snapshot.host)),
                ("surface".to_string(), JsonValue::String(snapshot.surface)),
                (
                    "destination".to_string(),
                    JsonValue::String(snapshot.destination),
                ),
                (
                    "revision".to_string(),
                    JsonValue::Number(snapshot.revision.to_string()),
                ),
                ("marker".to_string(), JsonValue::String(snapshot.marker)),
                ("refs".to_string(), JsonValue::Array(refs_json)),
            ]);

            JsonValue::Object(vec![
                ("id".to_string(), JsonValue::String(id.to_string())),
                ("ok".to_string(), JsonValue::Bool(true)),
                (
                    "code".to_string(),
                    JsonValue::String(UI_OBSERVED.to_string()),
                ),
                ("snapshot".to_string(), snapshot_obj),
            ])
        } else {
            let permit = match slot.guard.authorize(kind, args, now) {
                Ok(p) => p,
                Err(code) => {
                    return crate::tool_protocol::error_response(Some(id), whitelist_code(code));
                }
            };

            let outcome = match slot.guard.execute_until(
                permit,
                kind,
                args,
                now,
                &mut *slot.adapter,
                cancel,
                deadline,
            ) {
                Ok(o) => o,
                Err(code) => {
                    return crate::tool_protocol::error_response(Some(id), whitelist_code(code));
                }
            };

            if outcome.clicked && outcome.verified && outcome.code == UI_VERIFIED {
                let outcome_obj = JsonValue::Object(vec![
                    ("clicked".to_string(), JsonValue::Bool(true)),
                    ("verified".to_string(), JsonValue::Bool(true)),
                ]);
                JsonValue::Object(vec![
                    ("id".to_string(), JsonValue::String(id.to_string())),
                    ("ok".to_string(), JsonValue::Bool(true)),
                    (
                        "code".to_string(),
                        JsonValue::String(UI_VERIFIED.to_string()),
                    ),
                    ("outcome".to_string(), outcome_obj),
                ])
            } else {
                crate::tool_protocol::error_response(Some(id), whitelist_code(outcome.code))
            }
        }
    }
}

impl Default for UiTools {
    fn default() -> Self {
        Self::new()
    }
}

mod destination;
use destination::parse_lexical_u64;
use destination::valid_id;
use destination::validate_destination;

mod arguments;
use arguments::parse_validate_args;
pub use arguments::validate_tool_arguments;

mod results;
use results::validate_snapshot_val;
pub use results::validate_tool_result;

mod bridge;
pub use bridge::UiBridgeProfile;
pub use bridge::local_ui_exchange;
pub use bridge::local_ui_exchange_until;
