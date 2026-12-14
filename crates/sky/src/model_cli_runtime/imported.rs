// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! Replay whole-file edits through Sky's normal tool session. The external
//! process contributes data only. It cannot supply verification or a receipt.
use super::*;
use crate::json::{self, JsonValue as J};

fn dispatch(tools: &mut Tools, cancel: &AtomicBool, id: &str, name: &str, args: &J) -> J {
    let request = J::Object(vec![
        ("tool".into(), J::String(name.into())),
        ("id".into(), J::String(id.into())),
        ("arguments".into(), args.clone()),
    ]);
    tools.dispatch(&json::stringify(&request), cancel)
}

pub fn verify_import(
    project: &Path,
    sealed: &str,
    policy: &Policy,
    state: &Path,
    bytes: &[u8],
) -> Result<Outcome, &'static str> {
    let validated = envelope::validate(project, sealed, policy).map_err(|_| INVALID_INPUT)?;
    let patch = json::parse(std::str::from_utf8(bytes).map_err(|_| INVALID_INPUT)?)
        .map_err(|_| INVALID_INPUT)?;
    if patch.get("contract_sha256").and_then(J::as_str)
        != Some(&crate::sha256::hex(sealed.as_bytes()))
    {
        return Err("AGY_CONTRACT_CHANGED");
    }
    let edits = patch
        .get("changes")
        .and_then(J::as_array)
        .filter(|rows| !rows.is_empty())
        .ok_or(INVALID_INPUT)?;
    let ToolSession {
        mut tools,
        cancelled_flag,
        _guard,
    } = open_tools(project, sealed, policy, state)?;
    let root = Root::open(project).map_err(|_| INVALID_INPUT)?;
    for (i, edit) in edits.iter().enumerate() {
        let name = edit.get("path").and_then(J::as_str).ok_or(INVALID_INPUT)?;
        let content = edit
            .get("content")
            .and_then(J::as_str)
            .ok_or(INVALID_INPUT)?;
        let original = root
            .read(name, crate::candidate_delivery::MAX_FILE as usize)
            .map_err(|_| INVALID_INPUT)?;
        if original.as_ref().map(|f| f.sha256.as_str())
            != edit.get("before_sha256").and_then(J::as_str)
            || edit.get("after_sha256").and_then(J::as_str)
                != Some(&crate::sha256::hex(content.as_bytes()))
        {
            return Err("AGY_PATCH_CHANGED");
        }
        let mut args = vec![("path".into(), J::String(name.into()))];
        if original.is_some() {
            let read = dispatch(
                &mut tools,
                &cancelled_flag,
                &format!("read{i}"),
                "code_read",
                &J::Object(args.clone()),
            );
            if read.get("ok") != Some(&J::Bool(true)) {
                return Err("AGY_IMPORT_READ_FAILED");
            }
        }
        args.push(("content".into(), J::String(content.into())));
        let write = dispatch(
            &mut tools,
            &cancelled_flag,
            &format!("write{i}"),
            "code_write",
            &J::Object(args),
        );
        if write.get("ok") != Some(&J::Bool(true)) {
            return Err("AGY_IMPORT_WRITE_FAILED");
        }
    }
    let call = crate::stream_turn::ToolCall {
        index: 0,
        id: "verify".into(),
        name: "code_verify".into(),
        arguments: J::Object(vec![("complete".into(), J::Bool(true))]),
    };
    let verification = dispatch(
        &mut tools,
        &cancelled_flag,
        &call.id,
        &call.name,
        &call.arguments,
    );
    let turn = crate::one_turn::Outcome {
        rejected_tool_turn: None,
        content: None,
        reasoning_content: None,
        finish_reason: None,
        usage: None,
        error: None,
        tool_calls: vec![call],
        tool_results: vec![verification],
    };
    let passed = crate::model_completion::verified(&turn, &validated.draft.checks);
    let mut outcome = model_loop::Outcome {
        messages: J::Null,
        turns: vec![turn],
        error: (!passed).then(|| model_loop::TOOL_FAILED.to_owned()),
    };
    record_verification(&mut outcome, &tools, state, &validated.draft.checks);
    Ok(Outcome {
        outcome,
        tools_used: tools.used(),
        terminal: tools.is_terminal(),
    })
}
