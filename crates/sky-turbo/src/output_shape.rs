//! Conservative support for explicit, flat JSON output declarations.
//! Never infer a schema from a data sample or silently coerce a result.
use crate::types::CheckResult;
use crate::workspace::{Workspace, read_text};
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug)]
struct Shape(BTreeMap<String, String>);

impl Shape {
    fn parse(text: &str) -> Option<Self> {
        let marker = "return only json";
        let lower = text.to_ascii_lowercase();
        let (before, tail) = lower.split_once(marker)?;
        if tail.contains(marker)
            || !matches!(
                before.trim_end().chars().last(),
                None | Some('.' | '!' | '?' | ':')
            ) && !before.ends_with('\n')
        {
            return None;
        }
        let rest = text[before.len() + marker.len()..].trim_start();
        let (body, after) = rest.strip_prefix('{')?.split_once('}')?;
        if body.len() > 512 || !matches!(after.trim_start().chars().next(), None | Some('.' | ';'))
        {
            return None;
        }
        let mut fields = BTreeMap::new();
        for part in body.split(',') {
            let (key, ty) = part.split_once(':')?;
            let key: String = serde_json::from_str(key.trim()).ok()?;
            let ty = ty.trim();
            if key.is_empty()
                || !key
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                || !matches!(
                    ty,
                    "integer" | "number" | "boolean" | "string" | "array" | "object" | "null"
                )
                || fields.insert(key, ty.into()).is_some()
            {
                return None;
            }
        }
        // An object containing only null literals is a valid sample, and
        // does not unambiguously declare an output type.
        if fields.values().all(|ty: &String| ty == "null") {
            return None;
        }
        Some(Self(fields))
    }
    fn accepts(&self, raw: &str) -> bool {
        let mut d = serde_json::Deserializer::from_str(raw);
        d.deserialize_map(self).is_ok() && d.end().is_ok()
    }
}

impl<'de> Visitor<'de> for &Shape {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("one JSON object with the declared fields")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        use serde::de::Error;
        let mut remaining = self.0.clone();
        while let Some(k) = map.next_key::<String>()? {
            let Some(ty) = remaining.remove(&k) else {
                return Err(A::Error::custom("extra or duplicate key"));
            };
            let v = map.next_value::<Value>()?;
            let valid = match ty.as_str() {
                "integer" => v.is_i64() || v.is_u64(),
                "number" => v.is_number(),
                "boolean" => v.is_boolean(),
                "string" => v.is_string(),
                "array" => v.is_array(),
                "object" => v.is_object(),
                "null" => v.is_null(),
                _ => false,
            };
            if !valid {
                return Err(A::Error::custom("wrong type"));
            }
        }
        if remaining.is_empty() {
            Ok(())
        } else {
            Err(A::Error::custom("missing key"))
        }
    }
}

pub fn check(ws: &Workspace) -> Option<CheckResult> {
    let c = &ws.contract;
    if !c.turbo_mode || c.write_paths.len() + c.create_paths.len() != 1 {
        return None;
    }
    let path = c.write_paths.first().or(c.create_paths.first())?;
    let start = std::time::Instant::now();
    let shape = if let Some(s) = Shape::parse(&c.task) {
        s
    } else {
        // Only a single, explicitly assigned specification can supply a declaration.
        let [spec] = c.read_paths.as_slice() else {
            return None;
        };
        let first = c
            .task
            .trim_start()
            .strip_prefix("Solve ")?
            .strip_prefix(spec)?;
        if !matches!(first.chars().next(), None | Some('.' | ' ' | '\n'))
            || c.task.to_ascii_lowercase().contains("return only json")
        {
            return None;
        }
        Shape::parse(&read_text(&ws.candidate_dir, spec).ok()?)?
    };
    let passed = read_text(&ws.candidate_dir, path).is_ok_and(|s| shape.accepts(&s));
    let stderr = if passed {
        String::new()
    } else {
        let fields = shape
            .0
            .iter()
            .map(|(k, t)| format!("{k:?}:{t}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Write one JSON object with exactly {{{fields}}}. No extra keys, wrappers or debug lines."
        )
    };
    Some(CheckResult {
        id: "output_shape".into(),
        command: "internal JSON shape".into(),
        exit_code: i64::from(!passed),
        passed,
        timed_out: false,
        elapsed_ms: start.elapsed().as_millis() as u64,
        stdout: String::new(),
        stderr,
    })
}

#[test]
fn exact_shape_is_strict_without_guessing_from_examples() {
    let s = Shape::parse(r#"Return only JSON {"rate":number, "zone":string}."#).unwrap();
    assert!(s.accepts(r#"{"zone":"west","rate":1.1}"#));
    for raw in [
        r#"{"zone":"west","rate":2,"rate":3}"#,
        r#"{"rate":"3","zone":"north"}"#,
        r#"{"rate":1}"#,
        r#"{"zone":"north","rate":1} debug"#,
        "(2, 1)",
    ] {
        assert!(!s.accepts(raw));
    }
    for text in [
        r#"Return only JSON {"k":42}"#,
        r#"Do not return only JSON {"k":integer}"#,
        r#"Return only JSON {"a":integer} or null"#,
        r#"Return only JSON {"a":integer,"a":integer}"#,
        r#"Return only JSON {"a":integer}. Return only JSON {"b":number}"#,
    ] {
        assert!(Shape::parse(text).is_none());
    }
}

#[test]
fn explicit_container_fields_still_require_one_unwrapped_object() {
    let contract = r#"Return only JSON {"name":string,"values":array,"meta":object,"next":null}."#;
    let s = Shape::parse(contract).expect("an explicit field list");
    let valid = r#"{"name":"west","values":[7,9],"meta":{"unit":"s"},"next":null}"#;
    assert!(s.accepts(valid));
    assert!(!s.accepts(&format!("[{valid}]")));
    assert!(!s.accepts(&valid.replace("[7,9]", "7")));
    assert!(!s.accepts(&valid.replace(r#"{"unit":"s"}"#, "[]")));
    assert!(!s.accepts(&valid.replace("null", r#""null""#)));
    // A JSON example or an unknown type does not define a contract.
    assert!(Shape::parse(r#"Return only JSON {"tags":[]}."#).is_none());
    assert!(Shape::parse(r#"Return only JSON {"labels":set}."#).is_none());
    assert!(Shape::parse(r#"Return only JSON {"key":null}."#).is_none());
}

#[test]
fn declaration_boundaries_and_escaped_duplicate_fields() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../tests/shape_cases.json")).unwrap();
    for case in cases {
        let actual = match Shape::parse(case["task"].as_str().unwrap()) {
            None => "skip",
            Some(shape) if shape.accepts(case["raw"].as_str().unwrap()) => "accept",
            Some(_) => "reject",
        };
        assert_eq!(case["expected"], actual, "{case}");
    }
}
