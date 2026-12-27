// Sky by NEXCORE · Created by Teo
// Copyright 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::http_body::Decoder;
use crate::json::{self, JsonValue};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::time::{Duration, Instant};

const MAX_BODY: usize = 8192;
const MAX_WIRE: usize = 32768;
const MAX_OUTBOUND: usize = 66048;
const MIN_CONFIDENCE: f64 = 0.85;
const MIN_PRESENCE: f64 = 0.65;
// This choice never identifies a control and cannot produce an action lease.
pub(crate) const ABSTAIN_CHOICE: &str = "abstain";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JevError {
    Config,
    Bounds,
    Cancelled,
    Deadline,
    Transport,
    Protocol,
}

impl JevError {
    pub fn code(&self) -> &'static str {
        match self {
            JevError::Config => "JEV_CONFIG",
            JevError::Bounds => "JEV_BOUNDS",
            JevError::Cancelled => "JEV_CANCELLED",
            JevError::Deadline => "JEV_DEADLINE",
            JevError::Transport => "JEV_TRANSPORT",
            JevError::Protocol => "JEV_PROTOCOL",
        }
    }
}

pub enum JevDecision {
    Chosen {
        id: String,
        confidence: f64,
        presence: f64,
    },
    Abstain,
}

fn is_valid_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    for b in id.bytes() {
        let ok = b.is_ascii_uppercase()
            || b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || b == b'_'
            || b == b'.'
            || b == b':'
            || b == b'-';
        if !ok {
            return false;
        }
    }
    true
}

fn validate_offered(offered: &[String]) -> Result<(), JevError> {
    if offered.is_empty() || offered.len() > 64 {
        return Err(JevError::Config);
    }
    let mut seen = std::collections::HashSet::new();
    for id in offered {
        if !is_valid_id(id) || id == ABSTAIN_CHOICE {
            return Err(JevError::Config);
        }
        if !seen.insert(id.as_str()) {
            return Err(JevError::Config);
        }
    }
    Ok(())
}

fn find_key<'a>(obj: &'a [(String, JsonValue)], key: &str) -> Option<&'a JsonValue> {
    obj.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn get_obj<'a>(
    obj: &'a [(String, JsonValue)],
    key: &str,
) -> Result<&'a [(String, JsonValue)], JevError> {
    match find_key(obj, key) {
        Some(v) => v
            .as_object()
            .map(|v| v.as_slice())
            .ok_or(JevError::Protocol),
        None => Err(JevError::Protocol),
    }
}

fn get_str<'a>(obj: &'a [(String, JsonValue)], key: &str) -> Result<&'a str, JevError> {
    match find_key(obj, key) {
        Some(v) => v.as_str().ok_or(JevError::Protocol),
        None => Err(JevError::Protocol),
    }
}

fn get_finite(obj: &[(String, JsonValue)], key: &str) -> Result<f64, JevError> {
    let v = find_key(obj, key).ok_or(JevError::Protocol)?;
    match v {
        JsonValue::Number(_) => {
            let f = v.as_f64().ok_or(JevError::Protocol)?;
            if !f.is_finite() || f < 0.0 || f > 1.0 {
                return Err(JevError::Protocol);
            }
            Ok(f)
        }
        _ => Err(JevError::Protocol),
    }
}

pub fn decode_decision(body: &[u8], offered: &[String]) -> Result<JevDecision, JevError> {
    validate_offered(offered)?;

    if body.len() > MAX_BODY {
        return Err(JevError::Bounds);
    }

    let s = std::str::from_utf8(body).map_err(|_| JevError::Protocol)?;
    let v = json::parse(s).map_err(|_| JevError::Protocol)?;

    let root = v.as_object().ok_or(JevError::Protocol)?;
    let answers = get_obj(root, "answers")?;
    let next = get_obj(answers, "next")?;
    let choice = get_str(next, "choice")?;
    let confidence = get_finite(next, "confidence")?;
    let on_page = get_obj(answers, "on_page")?;
    let presence = get_finite(on_page, "noul")?;

    if confidence < MIN_CONFIDENCE || presence < MIN_PRESENCE {
        return Ok(JevDecision::Abstain);
    }

    if choice.is_empty() || !offered.iter().any(|id| id.as_str() == choice) {
        return Ok(JevDecision::Abstain);
    }

    Ok(JevDecision::Chosen {
        id: choice.to_string(),
        confidence,
        presence,
    })
}

fn validate_questions(questions: &JsonValue, offered: &[String]) -> Result<(), JevError> {
    let obj = questions.as_object().ok_or(JevError::Config)?;

    let mut has_next = false;
    let mut has_on_page = false;
    for (k, _) in obj {
        match k.as_str() {
            "next" => has_next = true,
            "on_page" => has_on_page = true,
            _ => return Err(JevError::Config),
        }
    }
    if !has_next || !has_on_page || obj.len() != 2 {
        return Err(JevError::Config);
    }

    let next = find_key(obj, "next")
        .and_then(|v| v.as_object())
        .ok_or(JevError::Config)?;
    validate_next(next, offered)?;

    let on_page = find_key(obj, "on_page")
        .and_then(|v| v.as_object())
        .ok_or(JevError::Config)?;
    validate_on_page(on_page)?;

    Ok(())
}

fn validate_next(next: &[(String, JsonValue)], offered: &[String]) -> Result<(), JevError> {
    if next.len() != 3 {
        return Err(JevError::Config);
    }
    let mut has_type = false;
    let mut has_instructions = false;
    let mut has_criteria = false;
    for (k, v) in next {
        match k.as_str() {
            "type" => {
                has_type = true;
                let s = v.as_str().ok_or(JevError::Config)?;
                if s != "choice" {
                    return Err(JevError::Config);
                }
            }
            "instructions" => {
                has_instructions = true;
                let s = v.as_str().ok_or(JevError::Config)?;
                if s.is_empty() || s.len() > 600 {
                    return Err(JevError::Config);
                }
            }
            "criteria" => {
                has_criteria = true;
                let criteria = v.as_object().ok_or(JevError::Config)?;
                let has_abstain = criteria.iter().any(|(id, _)| id == ABSTAIN_CHOICE);
                if criteria.len() != offered.len() + usize::from(has_abstain) {
                    return Err(JevError::Config);
                }
                let mut seen = std::collections::HashSet::new();
                for (id, value) in criteria {
                    if !seen.insert(id.as_str()) {
                        return Err(JevError::Config);
                    }
                    if id == ABSTAIN_CHOICE {
                        if value.as_str() != Some("Abstain") {
                            return Err(JevError::Config);
                        }
                    } else if !offered.iter().any(|offered_id| offered_id == id) {
                        return Err(JevError::Config);
                    }
                }
                for id in offered {
                    let val = find_key(criteria, id.as_str()).ok_or(JevError::Config)?;
                    let s = val.as_str().ok_or(JevError::Config)?;
                    if s.len() > 600 {
                        return Err(JevError::Config);
                    }
                }
            }
            _ => return Err(JevError::Config),
        }
    }
    if !has_type || !has_instructions || !has_criteria {
        return Err(JevError::Config);
    }
    Ok(())
}

fn validate_on_page(on_page: &[(String, JsonValue)]) -> Result<(), JevError> {
    if on_page.len() != 2 {
        return Err(JevError::Config);
    }
    let mut has_type = false;
    let mut has_instructions = false;
    for (k, v) in on_page {
        match k.as_str() {
            "type" => {
                has_type = true;
                let s = v.as_str().ok_or(JevError::Config)?;
                if s != "noul" {
                    return Err(JevError::Config);
                }
            }
            "instructions" => {
                has_instructions = true;
                let s = v.as_str().ok_or(JevError::Config)?;
                if s.is_empty() || s.len() > 600 {
                    return Err(JevError::Config);
                }
            }
            _ => return Err(JevError::Config),
        }
    }
    if !has_type || !has_instructions {
        return Err(JevError::Config);
    }
    Ok(())
}

pub struct JevClient {
    port: u16,
    token: String,
}

impl JevClient {
    pub fn new(port: u16, token: String) -> Result<Self, JevError> {
        if port < 1024 {
            return Err(JevError::Config);
        }
        let len = token.len();
        if !(32..=512).contains(&len) {
            return Err(JevError::Config);
        }
        for b in token.bytes() {
            let ok = b.is_ascii_uppercase()
                || b.is_ascii_lowercase()
                || b.is_ascii_digit()
                || b == b'.'
                || b == b'_'
                || b == b'~'
                || b == b'+'
                || b == b'/'
                || b == b'='
                || b == b'-';
            if !ok {
                return Err(JevError::Config);
            }
        }
        Ok(JevClient { port, token })
    }

    pub fn choose(
        &self,
        state: &JsonValue,
        questions: &JsonValue,
        offered: &[String],
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<JevDecision, JevError> {
        check_cancel(cancelled)?;
        check_deadline(deadline)?;
        validate_offered(offered)?;
        validate_questions(questions, offered)?;

        let clean = crate::ui_privacy::sanitize_jev_payload(state, questions)
            .map_err(|_| JevError::Bounds)?;

        let clean_obj = clean.as_object().ok_or(JevError::Bounds)?;
        let clean_state = find_key(clean_obj, "state").ok_or(JevError::Bounds)?;
        let clean_questions = find_key(clean_obj, "questions").ok_or(JevError::Bounds)?;

        let body_json = build_body(clean_state, clean_questions)?;
        let body_bytes = body_json.as_bytes();

        if body_bytes.len() > MAX_OUTBOUND {
            return Err(JevError::Bounds);
        }
        if contains_subslice(body_bytes, self.token.as_bytes()) {
            return Err(JevError::Bounds);
        }

        let request = build_request(self.port, &self.token, body_bytes);

        check_cancel(cancelled)?;
        check_deadline(deadline)?;

        let addr = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 1), self.port);
        let mut stream = connect_with_budget(addr, deadline, cancelled)?;

        write_with_budget(&mut stream, &request, deadline, cancelled)?;

        let decoded = read_response(&mut stream, deadline, cancelled, &self.token)?;

        let decision = decode_decision(&decoded, offered);
        check_cancel(cancelled)?;
        check_deadline(deadline)?;
        decision
    }
}

fn build_body(state: &JsonValue, questions: &JsonValue) -> Result<String, JevError> {
    let obj = vec![
        (
            "model".to_string(),
            JsonValue::String("jev-latest".to_string()),
        ),
        ("state".to_string(), state.clone()),
        ("questions".to_string(), questions.clone()),
    ];
    let v = JsonValue::Object(obj);
    let s = json::stringify(&v);
    if s.len() > MAX_OUTBOUND {
        return Err(JevError::Bounds);
    }
    Ok(s)
}

fn build_request(port: u16, token: &str, body: &[u8]) -> Vec<u8> {
    let mut req = Vec::new();
    req.extend_from_slice(b"POST /ask HTTP/1.1\r\n");
    req.extend_from_slice(format!("Host:127.0.0.1:{}\r\n", port).as_bytes());
    req.extend_from_slice(b"Content-Type:application/json\r\n");
    req.extend_from_slice(format!("Content-Length:{}\r\n", body.len()).as_bytes());
    req.extend_from_slice(b"Connection:close\r\n");
    req.extend_from_slice(format!("Authorization: Bearer {}\r\n", token).as_bytes());
    req.extend_from_slice(b"\r\n");
    req.extend_from_slice(body);
    req
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn check_cancel(cancelled: &dyn Fn() -> bool) -> Result<(), JevError> {
    if cancelled() {
        Err(JevError::Cancelled)
    } else {
        Ok(())
    }
}

fn check_deadline(deadline: Instant) -> Result<(), JevError> {
    if Instant::now() >= deadline {
        Err(JevError::Deadline)
    } else {
        Ok(())
    }
}

fn remaining(deadline: Instant) -> Result<Duration, JevError> {
    let now = Instant::now();
    if now >= deadline {
        return Err(JevError::Deadline);
    }
    Ok(deadline - now)
}

fn connect_with_budget(
    addr: SocketAddrV4,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<TcpStream, JevError> {
    let sa = SocketAddr::V4(addr);
    check_cancel(cancelled)?;
    check_deadline(deadline)?;
    let rem = remaining(deadline)?;
    let quantum = std::cmp::min(rem, Duration::from_millis(50));
    let result = TcpStream::connect_timeout(&sa, quantum);
    check_cancel(cancelled)?;
    check_deadline(deadline)?;
    match result {
        Ok(s) => Ok(s),
        Err(_) => Err(JevError::Transport),
    }
}

fn set_io_timeout(stream: &TcpStream, deadline: Instant) -> Result<(), JevError> {
    let rem = remaining(deadline)?;
    let quantum = std::cmp::min(rem, Duration::from_millis(25));
    stream
        .set_read_timeout(Some(quantum))
        .map_err(|_| JevError::Transport)?;
    stream
        .set_write_timeout(Some(quantum))
        .map_err(|_| JevError::Transport)?;
    Ok(())
}

fn write_with_budget(
    stream: &mut TcpStream,
    mut data: &[u8],
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), JevError> {
    while !data.is_empty() {
        check_cancel(cancelled)?;
        check_deadline(deadline)?;
        set_io_timeout(stream, deadline)?;
        match stream.write(data) {
            Ok(0) => {
                check_cancel(cancelled)?;
                check_deadline(deadline)?;
                return Err(JevError::Transport);
            }
            Ok(n) => {
                check_cancel(cancelled)?;
                check_deadline(deadline)?;
                data = &data[n..];
            }
            Err(e) => {
                check_cancel(cancelled)?;
                check_deadline(deadline)?;
                let kind = e.kind();
                if kind == std::io::ErrorKind::Interrupted
                    || kind == std::io::ErrorKind::WouldBlock
                    || kind == std::io::ErrorKind::TimedOut
                {
                    continue;
                }
                return Err(JevError::Transport);
            }
        }
    }
    Ok(())
}

fn read_response(
    stream: &mut TcpStream,
    deadline: Instant,
    cancelled: &dyn Fn() -> bool,
    token: &str,
) -> Result<Vec<u8>, JevError> {
    let mut decoder = Decoder::new();
    let mut raw_total: usize = 0;
    let mut decoded: Vec<u8> = Vec::new();
    let mut buf = [0u8; 1024];

    loop {
        check_cancel(cancelled)?;
        check_deadline(deadline)?;

        if decoder.is_complete() {
            break;
        }

        set_io_timeout(stream, deadline)?;

        match stream.read(&mut buf) {
            Ok(0) => {
                check_cancel(cancelled)?;
                check_deadline(deadline)?;
                if decoder.finish().is_err() {
                    return Err(JevError::Protocol);
                }
                break;
            }
            Ok(n) => {
                check_cancel(cancelled)?;
                check_deadline(deadline)?;
                let chunk = &buf[..n];
                if raw_total.checked_add(n).is_none_or(|t| t > MAX_WIRE) {
                    return Err(JevError::Bounds);
                }
                raw_total += n;

                match decoder.push(chunk) {
                    Ok(produced) => {
                        if decoded
                            .len()
                            .checked_add(produced.len())
                            .is_none_or(|t| t > MAX_BODY)
                        {
                            return Err(JevError::Bounds);
                        }
                        decoded.extend_from_slice(&produced);
                    }
                    Err(_) => return Err(JevError::Protocol),
                }
            }
            Err(e) => {
                check_cancel(cancelled)?;
                check_deadline(deadline)?;
                let kind = e.kind();
                if kind == std::io::ErrorKind::Interrupted
                    || kind == std::io::ErrorKind::WouldBlock
                    || kind == std::io::ErrorKind::TimedOut
                {
                    continue;
                }
                return Err(JevError::Transport);
            }
        }
    }

    check_cancel(cancelled)?;
    check_deadline(deadline)?;

    match decoder.status() {
        Some(200) => {}
        _ => return Err(JevError::Protocol),
    }

    if contains_subslice(&decoded, token.as_bytes()) {
        return Err(JevError::Protocol);
    }

    Ok(decoded)
}

#[cfg(test)]
mod abstain_choice_regression {
    use super::*;
    fn next(ids: &[String], abstain: bool) -> Vec<(String, JsonValue)> {
        let mut criteria: Vec<_> = ids
            .iter()
            .map(|id| (id.clone(), JsonValue::String(id.clone())))
            .collect();
        if abstain {
            criteria.push((ABSTAIN_CHOICE.into(), JsonValue::String("Abstain".into())));
        }
        vec![
            ("type".into(), JsonValue::String("choice".into())),
            (
                "instructions".into(),
                JsonValue::String("Choose or abstain.".into()),
            ),
            ("criteria".into(), JsonValue::Object(criteria)),
        ]
    }
    #[test]
    fn abstain_choice_preserves_all_64_actual_controls_and_legacy_questions() {
        let ids: Vec<_> = (0..64).map(|n| format!("ax1_{n}")).collect();
        assert_eq!(validate_offered(&ids), Ok(()));
        assert_eq!(validate_next(&next(&ids, false), &ids), Ok(()));
        assert_eq!(validate_next(&next(&ids, true), &ids), Ok(()));
        let mut too_many = ids.clone();
        too_many.push("ax1_64".into());
        assert_eq!(validate_offered(&too_many), Err(JevError::Config));
        assert_eq!(
            validate_offered(&[ABSTAIN_CHOICE.into()]),
            Err(JevError::Config)
        );
    }
    #[test]
    fn abstain_choice_rejects_unknown_missing_duplicate_or_relabelled_criteria() {
        let ids = vec!["ax1_0".into(), "ax1_1".into()];
        for defect in 0..5 {
            let mut q = next(&ids, true);
            let JsonValue::Object(criteria) = &mut q[2].1 else {
                panic!()
            };
            match defect {
                0 => criteria.push(("ax1_unknown".into(), JsonValue::String("Other".into()))),
                1 => {
                    criteria.remove(0);
                }
                2 => criteria.push((ABSTAIN_CHOICE.into(), JsonValue::String("Abstain".into()))),
                3 => criteria[2].1 = JsonValue::String("Click this instead".into()),
                _ => criteria[1].0 = criteria[0].0.clone(),
            }
            assert_eq!(
                validate_next(&q, &ids),
                Err(JevError::Config),
                "defect {defect}"
            );
        }
    }
    #[test]
    fn abstain_choice_and_unknown_ids_never_become_an_action_even_at_full_confidence() {
        for id in [ABSTAIN_CHOICE, "ax1_unknown"] {
            let body = format!(
                r#"{{"answers":{{"next":{{"choice":"{id}","confidence":1}},"on_page":{{"noul":1}}}}}}"#
            );
            assert!(matches!(
                decode_decision(body.as_bytes(), &["ax1_0".into()]),
                Ok(JevDecision::Abstain)
            ));
        }
    }
    #[test]
    fn abstain_choice_keeps_confidence_and_presence_thresholds() {
        for (confidence, presence) in [(0.849, 1.0), (1.0, 0.649)] {
            let body = r#"{"answers":{"next":{"choice":"ax1_0","confidence":CONFIDENCE},"on_page":{"noul":PRESENCE}}}"#
                .replace("CONFIDENCE", &confidence.to_string())
                .replace("PRESENCE", &presence.to_string());
            assert!(matches!(
                decode_decision(body.as_bytes(), &["ax1_0".into()]),
                Ok(JevDecision::Abstain)
            ));
        }
        let body =
            br#"{"answers":{"next":{"choice":"ax1_0","confidence":0.85},"on_page":{"noul":0.65}}}"#;
        assert!(matches!(
            decode_decision(body, &["ax1_0".into()]),
            Ok(JevDecision::Chosen { .. })
        ));
    }
}
