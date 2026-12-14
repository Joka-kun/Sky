// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub const INVALID_REVIEW: &str = "INVALID_REVIEW";

pub struct Binding<'a> {
    pub contract_digest: &'a str,
    pub artifact_digest: &'a str,
    pub verified_revision: &'a str,
    pub checks_passed: bool,
    pub allowed_paths: &'a [&'a str],
}

fn is_valid_hex_64(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 64 {
        return false;
    }
    let mut i = 0;
    while i < 64 {
        let c = b[i];
        if !matches!(c, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
        i += 1;
    }
    true
}

fn is_valid_relative_path(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 512 {
        return false;
    }
    for c in s.chars() {
        if c.is_control() || c == ':' || c == '\\' {
            return false;
        }
    }
    let mut comp_count = 0;
    for comp in s.split('/') {
        if comp.is_empty() || comp.starts_with('.') {
            return false;
        }
        comp_count += 1;
    }
    comp_count > 0
}

fn is_valid_code(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() || b.len() > 64 {
        return false;
    }
    if !b[0].is_ascii_uppercase() {
        return false;
    }
    let mut i = 1;
    while i < b.len() {
        let c = b[i];
        if !matches!(c, b'A'..=b'Z' | b'0'..=b'9' | b'_') {
            return false;
        }
        i += 1;
    }
    true
}

pub fn validate(
    text: &str,
    expected: &Binding<'_>,
) -> Result<crate::json::JsonValue, &'static str> {
    if text.is_empty() || text.len() > 32768 {
        return Err(INVALID_REVIEW);
    }
    if expected.allowed_paths.len() > 64 {
        return Err(INVALID_REVIEW);
    }
    if expected.contract_digest.len() != 64
        || expected.artifact_digest.len() != 64
        || expected.verified_revision.len() != 64
    {
        return Err(INVALID_REVIEW);
    }

    for p in expected.allowed_paths {
        if p.is_empty() || p.len() > 512 {
            return Err(INVALID_REVIEW);
        }
    }

    if !is_valid_hex_64(expected.contract_digest)
        || !is_valid_hex_64(expected.artifact_digest)
        || !is_valid_hex_64(expected.verified_revision)
    {
        return Err(INVALID_REVIEW);
    }

    let mut idx1 = 0;
    while idx1 < expected.allowed_paths.len() {
        let p1 = expected.allowed_paths[idx1];
        if !is_valid_relative_path(p1) {
            return Err(INVALID_REVIEW);
        }
        let mut idx2 = idx1 + 1;
        while idx2 < expected.allowed_paths.len() {
            if p1 == expected.allowed_paths[idx2] {
                return Err(INVALID_REVIEW);
            }
            idx2 += 1;
        }
        idx1 += 1;
    }

    let parsed = crate::json::parse(text).map_err(|_| INVALID_REVIEW)?;
    let root_obj = parsed.as_object().ok_or(INVALID_REVIEW)?;
    if root_obj.len() != 6 {
        return Err(INVALID_REVIEW);
    }

    let mut verdict_val: Option<&str> = None;
    let mut summary_val: Option<&str> = None;
    let mut issues_val: Option<&Vec<crate::json::JsonValue>> = None;
    let mut contract_val: Option<&str> = None;
    let mut artifact_val: Option<&str> = None;
    let mut rev_val: Option<&str> = None;

    for (k, v) in root_obj {
        match k.as_str() {
            "verdict" => {
                if verdict_val.is_some() {
                    return Err(INVALID_REVIEW);
                }
                verdict_val = Some(v.as_str().ok_or(INVALID_REVIEW)?);
            }
            "summary" => {
                if summary_val.is_some() {
                    return Err(INVALID_REVIEW);
                }
                summary_val = Some(v.as_str().ok_or(INVALID_REVIEW)?);
            }
            "issues" => {
                if issues_val.is_some() {
                    return Err(INVALID_REVIEW);
                }
                issues_val = Some(v.as_array().ok_or(INVALID_REVIEW)?);
            }
            "contract_digest" => {
                if contract_val.is_some() {
                    return Err(INVALID_REVIEW);
                }
                contract_val = Some(v.as_str().ok_or(INVALID_REVIEW)?);
            }
            "artifact_digest" => {
                if artifact_val.is_some() {
                    return Err(INVALID_REVIEW);
                }
                artifact_val = Some(v.as_str().ok_or(INVALID_REVIEW)?);
            }
            "verified_revision" => {
                if rev_val.is_some() {
                    return Err(INVALID_REVIEW);
                }
                rev_val = Some(v.as_str().ok_or(INVALID_REVIEW)?);
            }
            _ => return Err(INVALID_REVIEW),
        }
    }

    let verdict = verdict_val.ok_or(INVALID_REVIEW)?;
    let summary = summary_val.ok_or(INVALID_REVIEW)?;
    let issues = issues_val.ok_or(INVALID_REVIEW)?;
    let contract_digest = contract_val.ok_or(INVALID_REVIEW)?;
    let artifact_digest = artifact_val.ok_or(INVALID_REVIEW)?;
    let verified_revision = rev_val.ok_or(INVALID_REVIEW)?;

    if contract_digest != expected.contract_digest
        || artifact_digest != expected.artifact_digest
        || verified_revision != expected.verified_revision
    {
        return Err(INVALID_REVIEW);
    }

    if summary.is_empty() || summary.len() > 2048 || summary.trim().is_empty() {
        return Err(INVALID_REVIEW);
    }

    if issues.len() > 16 {
        return Err(INVALID_REVIEW);
    }

    for item in issues {
        let row_obj = item.as_object().ok_or(INVALID_REVIEW)?;
        if row_obj.len() != 4 {
            return Err(INVALID_REVIEW);
        }

        let mut row_path: Option<&str> = None;
        let mut row_code: Option<&str> = None;
        let mut row_message: Option<&str> = None;
        let mut row_severity: Option<&str> = None;

        for (k, v) in row_obj {
            match k.as_str() {
                "path" => {
                    if row_path.is_some() {
                        return Err(INVALID_REVIEW);
                    }
                    row_path = Some(v.as_str().ok_or(INVALID_REVIEW)?);
                }
                "code" => {
                    if row_code.is_some() {
                        return Err(INVALID_REVIEW);
                    }
                    row_code = Some(v.as_str().ok_or(INVALID_REVIEW)?);
                }
                "message" => {
                    if row_message.is_some() {
                        return Err(INVALID_REVIEW);
                    }
                    row_message = Some(v.as_str().ok_or(INVALID_REVIEW)?);
                }
                "severity" => {
                    if row_severity.is_some() {
                        return Err(INVALID_REVIEW);
                    }
                    row_severity = Some(v.as_str().ok_or(INVALID_REVIEW)?);
                }
                _ => return Err(INVALID_REVIEW),
            }
        }

        let r_path = row_path.ok_or(INVALID_REVIEW)?;
        let r_code = row_code.ok_or(INVALID_REVIEW)?;
        let r_message = row_message.ok_or(INVALID_REVIEW)?;
        let r_severity = row_severity.ok_or(INVALID_REVIEW)?;

        if !is_valid_relative_path(r_path) {
            return Err(INVALID_REVIEW);
        }
        let mut in_allowed = false;
        for ap in expected.allowed_paths {
            if *ap == r_path {
                in_allowed = true;
                break;
            }
        }
        if !in_allowed {
            return Err(INVALID_REVIEW);
        }

        if !is_valid_code(r_code) {
            return Err(INVALID_REVIEW);
        }

        if r_message.is_empty() || r_message.len() > 1024 || r_message.trim().is_empty() {
            return Err(INVALID_REVIEW);
        }

        if r_severity != "error" && r_severity != "warning" && r_severity != "info" {
            return Err(INVALID_REVIEW);
        }
    }

    match verdict {
        "accept" => {
            if !expected.checks_passed || !issues.is_empty() {
                return Err(INVALID_REVIEW);
            }
        }
        "reject" => {}
        _ => return Err(INVALID_REVIEW),
    }

    let out = vec![
        (
            "verdict".to_string(),
            crate::json::JsonValue::String(verdict.to_string()),
        ),
        (
            "summary".to_string(),
            crate::json::JsonValue::String(summary.to_string()),
        ),
        (
            "issue_count".to_string(),
            crate::json::JsonValue::Number(issues.len().to_string()),
        ),
        (
            "advisory_only".to_string(),
            crate::json::JsonValue::Bool(true),
        ),
    ];

    Ok(crate::json::JsonValue::Object(out))
}

pub fn validate_verified(
    text: &str,
    producer: &crate::workspace::Prepared,
    package: &crate::artifacts::Package,
    review: &crate::independent_review::Review,
) -> Result<crate::json::JsonValue, &'static str> {
    if text.is_empty() || text.len() > 32768 {
        return Err(INVALID_REVIEW);
    }

    review
        .verify(producer, package)
        .map_err(|_| INVALID_REVIEW)?;

    let contract_digest = review
        .receipt()
        .get("contract_digest")
        .and_then(|v| v.as_str())
        .ok_or(INVALID_REVIEW)?;

    let artifact_digest = package.digest();
    let verified_revision = package.revision();

    let changes = package
        .manifest()
        .get("changes")
        .and_then(|v| v.as_array())
        .ok_or(INVALID_REVIEW)?;

    if changes.is_empty() || changes.len() > 64 {
        return Err(INVALID_REVIEW);
    }

    for item in changes {
        let obj = item.as_object().ok_or(INVALID_REVIEW)?;
        if obj.len() != 6 {
            return Err(INVALID_REVIEW);
        }
        let path_str = obj
            .iter()
            .find(|(k, _)| k == "path")
            .and_then(|(_, v)| v.as_str())
            .ok_or(INVALID_REVIEW)?;

        if path_str.is_empty() || path_str.len() > 512 {
            return Err(INVALID_REVIEW);
        }
    }

    let mut allowed_paths = Vec::with_capacity(changes.len());
    for item in changes {
        let obj = item.as_object().ok_or(INVALID_REVIEW)?;
        let path_str = obj
            .iter()
            .find(|(k, _)| k == "path")
            .and_then(|(_, v)| v.as_str())
            .ok_or(INVALID_REVIEW)?;
        allowed_paths.push(path_str);
    }

    let binding = Binding {
        contract_digest,
        artifact_digest,
        verified_revision,
        checks_passed: true,
        allowed_paths: &allowed_paths,
    };

    validate(text, &binding)
}
