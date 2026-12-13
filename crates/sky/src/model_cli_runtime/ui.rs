// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use super::{INVALID_INPUT, Path, Root, Tools};

fn ui_runtime_validate_canonical_path(path_str: &str) -> Result<(&Path, &str), &'static str> {
    if path_str.is_empty() || path_str.len() > 4096 {
        return Err(INVALID_INPUT);
    }
    if path_str.chars().any(|c| c.is_control()) {
        return Err(INVALID_INPUT);
    }
    let segments: Vec<&str> = path_str.split('/').collect();
    if segments.len() < 2 || !segments[0].is_empty() {
        return Err(INVALID_INPUT);
    }
    for seg in &segments[1..] {
        if seg.is_empty() || *seg == "." || *seg == ".." {
            return Err(INVALID_INPUT);
        }
    }
    let p = Path::new(path_str);
    let parent = p.parent().ok_or(INVALID_INPUT)?;
    let leaf = p
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(INVALID_INPUT)?;
    Ok((parent, leaf))
}

fn ui_runtime_load_profiles() -> Result<Vec<crate::ui_guard::UiBridgeProfile>, &'static str> {
    let path_str = match std::env::var("SKY_UI_PROFILE") {
        Ok(v) => v,
        Err(std::env::VarError::NotPresent) => return Ok(Vec::new()),
        Err(std::env::VarError::NotUnicode(_)) => return Err(INVALID_INPUT),
    };
    let (parent, leaf) = ui_runtime_validate_canonical_path(&path_str)?;
    let root = Root::open(parent).map_err(|_| INVALID_INPUT)?;
    root.verify_visible_root().map_err(|_| INVALID_INPUT)?;
    let snapshot1 =
        crate::model_cli_input::read_public_input(&root, leaf, 16384).map_err(|_| INVALID_INPUT)?;
    let text = std::str::from_utf8(&snapshot1.bytes).map_err(|_| INVALID_INPUT)?;
    let json = crate::json::parse(text).map_err(|_| INVALID_INPUT)?;
    let arr = json.as_array().ok_or(INVALID_INPUT)?;
    if arr.is_empty() || arr.len() > 2 {
        return Err(INVALID_INPUT);
    }
    let mut profiles = Vec::with_capacity(arr.len());
    for item in arr {
        let prof = crate::ui_guard::UiBridgeProfile::parse(item).map_err(|_| INVALID_INPUT)?;
        profiles.push(prof);
    }
    if profiles.len() == 2 && profiles[0].kind() == profiles[1].kind() {
        return Err(INVALID_INPUT);
    }
    root.verify_visible_root().map_err(|_| INVALID_INPUT)?;
    let snapshot2 =
        crate::model_cli_input::read_public_input(&root, leaf, 16384).map_err(|_| INVALID_INPUT)?;
    if snapshot1 != snapshot2 {
        return Err(INVALID_INPUT);
    }
    Ok(profiles)
}

type UiAttachment = (
    crate::ui_guard::UiKind,
    crate::ui_guard::OperatorGrant,
    Box<dyn crate::ui_guard::Adapter>,
);

pub(super) fn ui_runtime_load_and_attach() -> Result<Vec<UiAttachment>, &'static str> {
    let profiles = ui_runtime_load_profiles()?;
    let mut attachments = Vec::with_capacity(profiles.len());
    for prof in profiles {
        let env_var = prof.auth_environment();
        let token = std::env::var(env_var).map_err(|_| INVALID_INPUT)?;
        let attached = prof.attach(&token)?;
        attachments.push(attached);
    }
    Ok(attachments)
}

pub(super) fn ui_runtime_install_adapters(
    tools: &mut Tools<'_, '_>,
    adapters: Vec<(
        crate::ui_guard::UiKind,
        crate::ui_guard::OperatorGrant,
        Box<dyn crate::ui_guard::Adapter>,
    )>,
) -> Result<(), &'static str> {
    for (kind, grant, adapter) in adapters {
        tools
            .attach_ui(kind, grant, adapter)
            .map_err(|_| INVALID_INPUT)?;
    }
    Ok(())
}
