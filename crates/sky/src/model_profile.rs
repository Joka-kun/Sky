// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

pub const INVALID_PROFILE: &str = "INVALID_PROFILE";

pub fn parse(text: &str) -> Result<crate::model_client::Config, &'static str> {
    if text.len() > 2048 {
        return Err(INVALID_PROFILE);
    }

    let root = crate::json::parse(text).map_err(|_| INVALID_PROFILE)?;
    let obj = root.as_object().ok_or(INVALID_PROFILE)?;

    if obj.len() != 6 {
        return Err(INVALID_PROFILE);
    }

    let mut id_opt: Option<&str> = None;
    let mut base_url_opt: Option<&str> = None;
    let mut api_key_env_opt: Option<&str> = None;
    let mut max_output_tokens_opt: Option<u32> = None;
    let mut allowed_reasoning_opt: Option<&Vec<crate::json::JsonValue>> = None;
    let mut default_reasoning_opt: Option<&str> = None;

    for (k, v) in obj {
        match k.as_str() {
            "id" => {
                if id_opt.is_some() {
                    return Err(INVALID_PROFILE);
                }
                let s = v.as_str().ok_or(INVALID_PROFILE)?;
                id_opt = Some(s);
            }
            "base_url" => {
                if base_url_opt.is_some() {
                    return Err(INVALID_PROFILE);
                }
                let s = v.as_str().ok_or(INVALID_PROFILE)?;
                base_url_opt = Some(s);
            }
            "api_key_env" => {
                if api_key_env_opt.is_some() {
                    return Err(INVALID_PROFILE);
                }
                let s = v.as_str().ok_or(INVALID_PROFILE)?;
                api_key_env_opt = Some(s);
            }
            "max_output_tokens" => {
                if max_output_tokens_opt.is_some() {
                    return Err(INVALID_PROFILE);
                }
                let lexeme = v.as_integer_lexeme().ok_or(INVALID_PROFILE)?;
                let n: u32 = lexeme.parse().map_err(|_| INVALID_PROFILE)?;
                max_output_tokens_opt = Some(n);
            }
            "allowed_reasoning" => {
                if allowed_reasoning_opt.is_some() {
                    return Err(INVALID_PROFILE);
                }
                let arr = v.as_array().ok_or(INVALID_PROFILE)?;
                allowed_reasoning_opt = Some(arr);
            }
            "default_reasoning" => {
                if default_reasoning_opt.is_some() {
                    return Err(INVALID_PROFILE);
                }
                let s = v.as_str().ok_or(INVALID_PROFILE)?;
                default_reasoning_opt = Some(s);
            }
            _ => return Err(INVALID_PROFILE),
        }
    }

    let id = id_opt.ok_or(INVALID_PROFILE)?;
    let base_url = base_url_opt.ok_or(INVALID_PROFILE)?;
    let api_key_env = api_key_env_opt.ok_or(INVALID_PROFILE)?;
    let max_output_tokens = max_output_tokens_opt.ok_or(INVALID_PROFILE)?;
    let allowed_reasoning = allowed_reasoning_opt.ok_or(INVALID_PROFILE)?;
    let default_reasoning = default_reasoning_opt.ok_or(INVALID_PROFILE)?;

    if id.is_empty() || id.len() > 128 {
        return Err(INVALID_PROFILE);
    }
    if base_url.is_empty() || base_url.len() > 64 {
        return Err(INVALID_PROFILE);
    }
    if api_key_env.is_empty() || api_key_env.len() > 64 {
        return Err(INVALID_PROFILE);
    }
    if !(1..=crate::model_client::MAX_OUTPUT_TOKENS_CEILING).contains(&u64::from(max_output_tokens))
    {
        return Err(INVALID_PROFILE);
    }

    let count = allowed_reasoning.len();
    if !(1..=7).contains(&count) {
        return Err(INVALID_PROFILE);
    }

    let mut found_default = false;
    for i in 0..count {
        let val_i = allowed_reasoning[i].as_str().ok_or(INVALID_PROFILE)?;
        match val_i {
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" => {}
            _ => return Err(INVALID_PROFILE),
        }
        if val_i == default_reasoning {
            found_default = true;
        }
        for other in &allowed_reasoning[i + 1..count] {
            let val_j = other.as_str().ok_or(INVALID_PROFILE)?;
            if val_i == val_j {
                return Err(INVALID_PROFILE);
            }
        }
    }

    if !found_default {
        return Err(INVALID_PROFILE);
    }

    let config_json = crate::json::stringify(&crate::json::JsonValue::Object(vec![
        (
            "base_url".to_string(),
            crate::json::JsonValue::String(base_url.to_string()),
        ),
        (
            "model".to_string(),
            crate::json::JsonValue::String(id.to_string()),
        ),
        (
            "api_key_env".to_string(),
            crate::json::JsonValue::String(api_key_env.to_string()),
        ),
        (
            "max_output_tokens".to_string(),
            crate::json::JsonValue::Number(max_output_tokens.to_string()),
        ),
        (
            "reasoning_effort".to_string(),
            crate::json::JsonValue::String(default_reasoning.to_string()),
        ),
    ]));

    crate::model_client::Config::parse(&config_json).map_err(|_| INVALID_PROFILE)
}

#[cfg(test)]
mod profile_ceiling_tests {
    #[test]
    fn catalog_and_worker_accept_the_same_output_budget() {
        for (limit, expected) in [(0, false), (12001, true), (64000, true), (64001, false)] {
            let profile = format!(
                r#"{{"id":"example","base_url":"http://127.0.0.1:6789/v1","api_key_env":"TEST_KEY","max_output_tokens":{limit},"allowed_reasoning":["high"],"default_reasoning":"high"}}"#
            );
            assert_eq!(super::parse(&profile).is_ok(), expected, "limit {limit}");
        }
    }
}
