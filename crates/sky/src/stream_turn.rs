// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0
use crate::json::{JsonValue, Parser};
use crate::sse::Event;
use std::collections::BTreeMap;
#[cfg(not(feature = "study-stream-budget"))]
pub const MAX_CUMULATIVE_EVENT_BYTES: usize = 1_048_576;
#[cfg(feature = "study-stream-budget")]
pub const MAX_CUMULATIVE_EVENT_BYTES: usize = 8_388_608;

pub const MAX_CONTENT_BYTES: usize = 256_000;
pub const MAX_TOOL_ARGUMENTS_BYTES: usize = 256_000;
pub const MAX_TOOL_ID_CHARS: usize = 128;
pub const MAX_TOOL_NAME_CHARS: usize = 64;
pub const MAX_TOOL_CALLS: usize = 32;

/// Only fixed provider codes have a status equivalent. Never interpret messages.
pub fn provider_error_status(code: &str) -> Option<u16> {
    match code {
        "invalid_api_key" => Some(401),
        "subscription_sharing_usage_unavailable" => Some(403),
        "rate_limit_exceeded"
        | "insufficient_quota"
        | "subscription_sharing_usage_limit_exceeded" => Some(429),
        _ => None,
    }
}

fn chat_error(error: &JsonValue) -> String {
    // The transport succeeded with HTTP 200. Preserve the error class
    // without reporting a synthetic upstream HTTP status.
    match error
        .get("code")
        .and_then(JsonValue::as_str)
        .and_then(provider_error_status)
    {
        Some(401 | 403) => crate::model_client::ERR_MODEL_AUTH_ERROR,
        Some(429) => crate::model_client::ERR_MODEL_RATE_LIMITED,
        _ => "MODEL_ERROR",
    }
    .into()
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub index: u64,
    pub id: String,
    pub name: String,
    pub arguments: JsonValue,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub content: String,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: String,
    pub usage: Option<JsonValue>,
}
#[derive(Debug, Clone, PartialEq)]
struct ToolAccumulator {
    id: String,
    name: String,
    arguments: String,
    had_type_function: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Assembler {
    content: String,
    reasoning_content: Option<String>,
    tool_accumulators: BTreeMap<u64, ToolAccumulator>,
    terminal_finish_reason: Option<String>,
    usage: Option<JsonValue>,
    cumulative_event_data_bytes: usize,
    received_done: bool,
    poisoned: bool,
}
impl Assembler {
    pub fn new() -> Assembler {
        Assembler {
            content: String::new(),
            reasoning_content: None,
            tool_accumulators: BTreeMap::new(),
            terminal_finish_reason: None,
            usage: None,
            cumulative_event_data_bytes: 0,
            received_done: false,
            poisoned: false,
        }
    }
    pub fn accept(&mut self, event: Event) -> Result<(), String> {
        if self.poisoned {
            return Err("ASSEMBLER_POISONED".to_string());
        }
        match self.accept_inner(event) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.poisoned = true;
                Err(e)
            }
        }
    }
    fn accept_inner(&mut self, event: Event) -> Result<(), String> {
        if self.received_done {
            return Err("EVENT_AFTER_DONE".to_string());
        }
        if event.event.as_deref() == Some("error") {
            let frame = crate::json::parse_model_event(&event.data).unwrap_or(JsonValue::Null);
            return Err(chat_error(frame.get("error").unwrap_or(&frame)));
        }
        if event.data == "[DONE]" {
            self.received_done = true;
            return Ok(());
        }
        let data_len = event.data.len();
        if self
            .cumulative_event_data_bytes
            .checked_add(data_len)
            .is_none_or(|v| v > MAX_CUMULATIVE_EVENT_BYTES)
        {
            return Err("CUMULATIVE_LIMIT_EXCEEDED".to_string());
        }
        self.cumulative_event_data_bytes += data_len;
        let json =
            crate::json::parse_model_event(&event.data).map_err(|_| "INVALID_JSON".to_string())?;
        let obj = json
            .as_object()
            .ok_or_else(|| "ROOT_NOT_OBJECT".to_string())?;
        if let Some(error) = json.get("error").filter(|v| **v != JsonValue::Null) {
            return Err(chat_error(error));
        }
        if json.get("type").and_then(JsonValue::as_str) == Some("error") {
            return Err(chat_error(&json));
        }
        let mut usage_val: Option<&JsonValue> = None;
        let mut choices_val: Option<&JsonValue> = None;
        for (k, v) in obj {
            match k.as_str() {
                "usage" => {
                    usage_val = Some(v);
                }
                "choices" => {
                    choices_val = Some(v);
                }
                _ => {}
            }
        }
        if let Some(u) = usage_val {
            self.process_usage(u)?;
        }
        let choices = match choices_val {
            Some(c) => c
                .as_array()
                .ok_or_else(|| "CHOICES_NOT_ARRAY".to_string())?,
            None => {
                return Err("MISSING_CHOICES".to_string());
            }
        };
        // A provider filter is terminal. Continue collecting usage trailers without
        // exposing partial content or invoking tools from this response.
        if matches!(
            self.terminal_finish_reason.as_deref(),
            Some("content_filter" | "refusal")
        ) {
            return Ok(());
        }
        if choices.is_empty() {
            if let Some(annotation) = json.get("prompt_filter_results") {
                let entries = annotation
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .ok_or("INVALID_FILTER_ANNOTATION")?;
                for entry in entries {
                    entry
                        .get("prompt_index")
                        .and_then(JsonValue::as_u64)
                        .ok_or("INVALID_FILTER_ANNOTATION")?;
                    let categories = entry
                        .get("content_filter_results")
                        .and_then(JsonValue::as_object)
                        .filter(|v| !v.is_empty())
                        .ok_or("INVALID_FILTER_ANNOTATION")?;
                    for (_, category) in categories {
                        if category
                            .get("filtered")
                            .and_then(JsonValue::as_bool)
                            .ok_or("INVALID_FILTER_ANNOTATION")?
                        {
                            self.terminal_finish_reason = Some("content_filter".into());
                        }
                    }
                }
                return Ok(());
            }
            if usage_val.is_some_and(|usage| usage != &JsonValue::Null)
                || json.get("model").and_then(JsonValue::as_str) == Some("keepalive")
            {
                return Ok(());
            }
            return Err("EMPTY_CHOICES_WITHOUT_USAGE".to_string());
        }
        if let Some(reason) = self.terminal_finish_reason.as_deref() {
            if Self::is_terminal_trailer(choices, reason, usage_val) {
                return Ok(());
            }
            return Err("CHOICE_AFTER_TERMINAL".into());
        }
        if choices.len() != 1 {
            return Err("INVALID_CHOICES_COUNT".to_string());
        }
        let choice = choices[0]
            .as_object()
            .ok_or_else(|| "CHOICE_NOT_OBJECT".to_string())?;
        let mut choice_index: Option<u64> = None;
        let mut delta_val: Option<&JsonValue> = None;
        let mut finish_reason_val: Option<&JsonValue> = None;
        for (k, v) in choice {
            match k.as_str() {
                "index" => {
                    let idx = v
                        .as_u64()
                        .ok_or_else(|| "INVALID_CHOICE_INDEX".to_string())?;
                    choice_index = Some(idx);
                }
                "delta" => {
                    delta_val = Some(v);
                }
                "finish_reason" => {
                    finish_reason_val = Some(v);
                }
                _ => {}
            }
        }
        if let Some(idx) = choice_index {
            if idx != 0 {
                return Err("NONZERO_CHOICE_INDEX".to_string());
            }
        } else {
            return Err("MISSING_CHOICE_INDEX".to_string());
        }
        if finish_reason_val.and_then(JsonValue::as_str) == Some("content_filter") {
            self.terminal_finish_reason = Some("content_filter".into());
            return Ok(());
        }
        if let Some(value) = delta_val
            .and_then(|delta| delta.get("refusal"))
            .filter(|v| *v != &JsonValue::Null)
            && !value.as_str().ok_or("INVALID_REFUSAL")?.is_empty()
        {
            self.terminal_finish_reason = Some("refusal".into());
            return Ok(());
        }
        if let Some(delta) = delta_val {
            let delta_obj = delta
                .as_object()
                .ok_or_else(|| "DELTA_NOT_OBJECT".to_string())?;
            self.process_delta(delta_obj)?;
        }
        if let Some(fr) = finish_reason_val
            && fr != &JsonValue::Null
        {
            let fr_str = fr
                .as_str()
                .ok_or_else(|| "INVALID_FINISH_REASON".to_string())?;
            match fr_str {
                "stop" | "tool_calls" | "length" => {
                    self.terminal_finish_reason = Some(fr_str.to_string());
                }
                _ => {
                    return Err("INCOMPLETE_TURN".to_string());
                }
            }
        }
        Ok(())
    }

    fn is_terminal_trailer(choices: &[JsonValue], reason: &str, usage: Option<&JsonValue>) -> bool {
        let [choice] = choices else { return false };
        if choice.as_object().map(Vec::len) != Some(3)
            || choice.get("index").and_then(JsonValue::as_u64) != Some(0)
        {
            return false;
        }
        let Some(delta) = choice.get("delta") else {
            return false;
        };
        let finish = choice.get("finish_reason");
        match usage {
            None | Some(JsonValue::Null) => {
                finish == Some(&JsonValue::Null) && delta.as_object().is_some_and(Vec::is_empty)
            }
            // Particle via OmniRoute repeats the finish reason while reporting usage.
            // Consume only its empty assistant delta, without appending content or tools.
            Some(JsonValue::Object(fields)) if !fields.is_empty() => {
                finish.and_then(JsonValue::as_str) == Some(reason)
                    && delta.as_object().map(Vec::len) == Some(2)
                    && delta.get("role").and_then(JsonValue::as_str) == Some("assistant")
                    && delta.get("content").and_then(JsonValue::as_str) == Some("")
            }
            _ => false,
        }
    }

    fn process_usage(&mut self, usage: &JsonValue) -> Result<(), String> {
        if usage == &JsonValue::Null {
            return Ok(());
        }
        let fields = usage.as_object().ok_or("USAGE_NOT_OBJECT")?;
        for (key, value) in fields {
            if matches!(
                key.as_str(),
                "prompt_tokens" | "completion_tokens" | "total_tokens"
            ) && value.as_u64().is_none()
            {
                return Err("INVALID_USAGE_TOKENS".into());
            }
        }
        let Some(JsonValue::Object(existing)) = &mut self.usage else {
            self.usage = Some(usage.clone());
            return Ok(());
        };

        // Gateways can decorate duplicate usage frames. Keep those fields for
        // telemetry, while requiring the accounting data itself to stay consistent.
        fn gateway_metadata(key: &str) -> bool {
            matches!(key, "estimated" | "usage_evidence" | "tokens_per_second")
        }
        fn accounting_fields(items: &[(String, JsonValue)]) -> BTreeMap<&str, String> {
            items
                .iter()
                .filter(|(key, _)| !gateway_metadata(key))
                .map(|(key, value)| (key.as_str(), crate::json::stringify(value)))
                .collect()
        }
        if accounting_fields(existing) != accounting_fields(fields) {
            return Err("CONFLICTING_USAGE".into());
        }
        for (key, value) in fields.iter().filter(|(key, _)| gateway_metadata(key)) {
            if let Some((_, previous)) = existing.iter_mut().find(|(name, _)| name == key) {
                // An estimate remains an estimate when a later duplicate omits or
                // weakens its provenance. Never promote it to a measured count.
                let keep_previous = match key.as_str() {
                    "estimated" => previous.as_bool() == Some(true),
                    "usage_evidence" => matches!(
                        (
                            crate::usage::origin_label(previous),
                            crate::usage::origin_label(value)
                        ),
                        ("estimated", _) | ("unknown", "reported")
                    ),
                    _ => false,
                };
                if !keep_previous {
                    *previous = value.clone();
                }
            } else {
                existing.push((key.clone(), value.clone()));
            }
        }
        Ok(())
    }

    fn process_delta(&mut self, delta: &[(String, JsonValue)]) -> Result<(), String> {
        for (field, value) in delta {
            if value == &JsonValue::Null {
                continue;
            }
            match field.as_str() {
                "role" => {
                    if value.as_str().ok_or("INVALID_ROLE")? != "assistant" {
                        return Err("UNEXPECTED_ROLE".into());
                    }
                }
                "function_call" => return Err("LEGACY_FUNCTION_CALL".into()),
                "content" => {
                    let text = value.as_str().ok_or("INVALID_CONTENT")?;
                    if text.len() > MAX_CONTENT_BYTES - self.content.len() {
                        return Err("CONTENT_LIMIT_EXCEEDED".into());
                    }
                    self.content.push_str(text);
                }
                "reasoning_content" | "reasoning" => {
                    let text = value.as_str().ok_or("INVALID_REASONING")?;
                    self.reasoning_content
                        .get_or_insert_with(String::new)
                        .push_str(text);
                }
                "tool_calls" => {
                    self.process_tool_calls(value.as_array().ok_or("TOOL_CALLS_NOT_ARRAY")?)?
                }
                _ => (),
            }
        }
        Ok(())
    }
    fn process_tool_calls(&mut self, calls: &[JsonValue]) -> Result<(), String> {
        for call_val in calls {
            let call_obj = call_val
                .as_object()
                .ok_or_else(|| "TOOL_CALL_NOT_OBJECT".to_string())?;
            let mut idx_opt: Option<u64> = None;
            let mut type_opt: Option<&str> = None;
            let mut id_opt: Option<&str> = None;
            let mut func_opt: Option<&[(String, JsonValue)]> = None;
            for (k, v) in call_obj {
                if k != "index" && v == &JsonValue::Null {
                    continue;
                }
                match k.as_str() {
                    "index" => {
                        let idx = v.as_u64().ok_or_else(|| "INVALID_TOOL_INDEX".to_string())?;
                        if idx >= MAX_TOOL_CALLS as u64 {
                            return Err("TOOL_INDEX_OUT_OF_RANGE".to_string());
                        }
                        idx_opt = Some(idx);
                    }
                    "type" => {
                        let ty = v.as_str().ok_or_else(|| "INVALID_TOOL_TYPE".to_string())?;
                        if ty != "function" {
                            return Err("INVALID_TOOL_TYPE".to_string());
                        }
                        type_opt = Some(ty);
                    }
                    "id" => {
                        let id_str = v.as_str().ok_or_else(|| "INVALID_TOOL_ID".to_string())?;
                        id_opt = Some(id_str);
                    }
                    "function" => {
                        let func_obj = v
                            .as_object()
                            .ok_or_else(|| "INVALID_TOOL_FUNCTION".to_string())?;
                        func_opt = Some(func_obj.as_slice());
                    }
                    _ => {}
                }
            }
            let idx = idx_opt.ok_or_else(|| "MISSING_TOOL_INDEX".to_string())?;
            if !self.tool_accumulators.contains_key(&idx) {
                if self.tool_accumulators.len() >= MAX_TOOL_CALLS {
                    return Err("MAX_TOOL_CALLS_EXCEEDED".to_string());
                }
                self.tool_accumulators.insert(
                    idx,
                    ToolAccumulator {
                        id: String::new(),
                        name: String::new(),
                        arguments: String::new(),
                        had_type_function: false,
                    },
                );
            }
            let acc = self.tool_accumulators.get_mut(&idx).unwrap();
            if let Some(_ty) = type_opt {
                acc.had_type_function = true;
            }
            if let Some(id_chunk) = id_opt {
                let current_chars = acc.id.chars().count();
                let add_chars = id_chunk.chars().count();
                if current_chars + add_chars > MAX_TOOL_ID_CHARS {
                    return Err("TOOL_ID_LIMIT_EXCEEDED".to_string());
                }
                acc.id.push_str(id_chunk);
            }
            if let Some(func_fields) = func_opt {
                for (fk, fv) in func_fields {
                    if fv == &JsonValue::Null {
                        continue;
                    }
                    match fk.as_str() {
                        "name" => {
                            let name_chunk =
                                fv.as_str().ok_or_else(|| "INVALID_TOOL_NAME".to_string())?;
                            let current_chars = acc.name.chars().count();
                            let add_chars = name_chunk.chars().count();
                            if current_chars + add_chars > MAX_TOOL_NAME_CHARS {
                                return Err("TOOL_NAME_LIMIT_EXCEEDED".to_string());
                            }
                            acc.name.push_str(name_chunk);
                        }
                        "arguments" => {
                            let args_chunk = fv
                                .as_str()
                                .ok_or_else(|| "INVALID_TOOL_ARGUMENTS".to_string())?;
                            if acc
                                .arguments
                                .len()
                                .checked_add(args_chunk.len())
                                .is_none_or(|l| l > MAX_TOOL_ARGUMENTS_BYTES)
                            {
                                return Err("TOOL_ARGUMENTS_LIMIT_EXCEEDED".to_string());
                            }
                            acc.arguments.push_str(args_chunk);
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(())
    }
    #[cfg(feature = "study-json-recovery")]
    pub(crate) fn rejected_json(
        &self,
        tools: &JsonValue,
    ) -> Option<crate::tool_json_recovery::RejectedTurn> {
        self.rejected_wire(tools, false)
    }
    #[cfg(all(
        feature = "study-json-recovery",
        feature = "study-fused-verify",
        feature = "study-batch-complete"
    ))]
    pub(crate) fn rejected_completion(
        &self,
        tools: &JsonValue,
    ) -> Result<Option<crate::tool_json_recovery::RejectedTurn>, &'static str> {
        let Ok(turn) = self.clone().finish() else {
            return Ok(None);
        };
        if !crate::fused_verify::misplaced_completion(&turn, tools) {
            return Ok(None);
        }
        self.rejected_wire(tools, true)
            .map(Some)
            .ok_or("INCOMPLETE_USAGE")
    }
    #[cfg(feature = "study-json-recovery")]
    fn rejected_wire(
        &self,
        tools: &JsonValue,
        completion: bool,
    ) -> Option<crate::tool_json_recovery::RejectedTurn> {
        if self.poisoned
            || !self.received_done
            || self.terminal_finish_reason.as_deref() != Some("tool_calls")
        {
            return None;
        }
        let usage = self.usage.clone()?;
        let mut calls = Vec::new();
        for index in 0..self.tool_accumulators.len() as u64 {
            let call = self.tool_accumulators.get(&index)?;
            if !call.had_type_function {
                return None;
            }
            calls.push(JsonValue::Object(vec![
                ("id".into(), JsonValue::String(call.id.clone())),
                ("type".into(), JsonValue::String("function".into())),
                (
                    "function".into(),
                    JsonValue::Object(vec![
                        ("name".into(), JsonValue::String(call.name.clone())),
                        (
                            "arguments".into(),
                            JsonValue::String(call.arguments.clone()),
                        ),
                    ]),
                ),
            ]));
        }
        let mut assistant = vec![
            ("role".into(), JsonValue::String("assistant".into())),
            ("content".into(), JsonValue::String(self.content.clone())),
            ("tool_calls".into(), JsonValue::Array(calls)),
        ];
        if let Some(reasoning) = &self.reasoning_content {
            assistant.push((
                "reasoning_content".into(),
                JsonValue::String(reasoning.clone()),
            ));
        }
        #[cfg(all(feature = "study-fused-verify", feature = "study-batch-complete"))]
        if completion {
            return crate::tool_json_recovery::RejectedTurn::from_completion_wire(
                JsonValue::Object(assistant),
                usage,
                tools,
            );
        }
        #[cfg(not(all(feature = "study-fused-verify", feature = "study-batch-complete")))]
        let _ = completion;
        crate::tool_json_recovery::RejectedTurn::from_wire(
            JsonValue::Object(assistant),
            usage,
            tools,
        )
    }
    pub fn finish(mut self) -> Result<Turn, String> {
        if self.poisoned {
            return Err("ASSEMBLER_POISONED".to_string());
        }
        if !self.received_done {
            self.poisoned = true;
            return Err("MISSING_DONE".to_string());
        }
        let finish_reason = match self.terminal_finish_reason.take() {
            Some(fr) => fr,
            None => {
                self.poisoned = true;
                return Err("MISSING_FINISH_REASON".to_string());
            }
        };
        if matches!(finish_reason.as_str(), "content_filter" | "refusal") {
            return Ok(Turn {
                content: String::new(),
                reasoning_content: None,
                tool_calls: Vec::new(),
                finish_reason,
                usage: self.usage,
            });
        }
        if finish_reason == "length" {
            self.tool_accumulators.clear();
            return Ok(Turn {
                content: self.content,
                reasoning_content: self.reasoning_content,
                tool_calls: Vec::new(),
                finish_reason,
                usage: self.usage,
            });
        }
        if finish_reason == "stop" {
            if !self.tool_accumulators.is_empty() {
                self.poisoned = true;
                return Err("TOOL_CALLS_ON_STOP".to_string());
            }
            return Ok(Turn {
                content: self.content,
                reasoning_content: self.reasoning_content,
                tool_calls: Vec::new(),
                finish_reason,
                usage: self.usage,
            });
        }
        if finish_reason == "tool_calls" {
            if self.tool_accumulators.is_empty() {
                self.poisoned = true;
                return Err("NO_TOOL_CALLS_ON_TOOL_CALLS_FINISH".to_string());
            }
            let num_tools = self.tool_accumulators.len();
            let mut final_tool_calls = Vec::with_capacity(num_tools);
            let mut seen_ids = std::collections::HashSet::new();
            for expected_idx in 0..num_tools as u64 {
                let acc = match self.tool_accumulators.remove(&expected_idx) {
                    Some(a) => a,
                    None => {
                        self.poisoned = true;
                        return Err("NONCONTIGUOUS_TOOL_INDICES".to_string());
                    }
                };
                if !acc.had_type_function {
                    self.poisoned = true;
                    return Err("TOOL_MISSING_TYPE_FUNCTION".to_string());
                }
                if acc.id.is_empty() {
                    self.poisoned = true;
                    return Err("EMPTY_TOOL_ID".to_string());
                }
                if !seen_ids.insert(acc.id.clone()) {
                    self.poisoned = true;
                    return Err("DUPLICATE_TOOL_ID".to_string());
                }
                if acc.name.is_empty() {
                    self.poisoned = true;
                    return Err("EMPTY_TOOL_NAME".to_string());
                }
                if !acc
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    self.poisoned = true;
                    return Err("INVALID_TOOL_NAME_CHARS".to_string());
                }
                let parsed_args = match Parser::new(&acc.arguments).and_then(|mut p| p.parse()) {
                    Ok(val) => val,
                    Err(_) => {
                        self.poisoned = true;
                        return Err("INVALID_TOOL_ARGUMENTS_JSON".to_string());
                    }
                };
                if parsed_args.as_object().is_none() {
                    self.poisoned = true;
                    return Err("TOOL_ARGUMENTS_NOT_OBJECT".to_string());
                }
                final_tool_calls.push(ToolCall {
                    index: expected_idx,
                    id: acc.id,
                    name: acc.name,
                    arguments: parsed_args,
                });
            }
            return Ok(Turn {
                content: self.content,
                reasoning_content: self.reasoning_content,
                tool_calls: final_tool_calls,
                finish_reason,
                usage: self.usage,
            });
        }
        self.poisoned = true;
        Err("INVALID_FINISH_REASON".to_string())
    }
}

impl Default for Assembler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
