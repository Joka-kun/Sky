// SPDX-License-Identifier: MPL-2.0
//! A single, explicit file check. Never infer an acceptance rule from project text.
use crate::json::{self, JsonValue as J};
use std::collections::BTreeMap;

pub(super) struct Shape<'a>(BTreeMap<&'a str, &'a str>);

impl<'a> Shape<'a> {
    pub(super) fn parse(spec: &'a str) -> Option<Self> {
        if spec.len() > 512 {
            return None;
        }
        let mut fields = BTreeMap::new();
        for part in spec.split(',') {
            let (name, ty) = part.split_once(':')?;
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
                || !matches!(
                    ty,
                    "integer" | "number" | "boolean" | "string" | "array" | "object" | "null"
                )
                || fields.insert(name, ty).is_some()
            {
                return None;
            }
        }
        Some(Self(fields))
    }

    pub(super) fn accepts(&self, bytes: &[u8]) -> bool {
        let Ok(raw) = std::str::from_utf8(bytes) else {
            return false;
        };
        // Sky's bounded parser rejects duplicate keys (including escapes) and trailing data.
        let Ok(J::Object(items)) = json::parse_project_file(raw) else {
            return false;
        };
        items.len() == self.0.len()
            && items
                .iter()
                .all(|(name, value)| match self.0.get(name.as_str()).copied() {
                    Some("integer") => value.as_integer_lexeme().is_some(),
                    Some("number") => matches!(value, J::Number(_)),
                    Some("boolean") => matches!(value, J::Bool(_)),
                    Some("string") => matches!(value, J::String(_)),
                    Some("array") => matches!(value, J::Array(_)),
                    Some("object") => matches!(value, J::Object(_)),
                    Some("null") => *value == J::Null,
                    _ => false,
                })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_unique_declarations() {
        for spec in [
            "",
            ":string",
            "k:",
            "x:1",
            "x:integer,x:number",
            "k:object,",
            "k:[]",
            "k:string?",
        ] {
            assert!(Shape::parse(spec).is_none(), "{spec}");
        }
        assert!(Shape::parse(&format!("{}:array", "a".repeat(512))).is_none());
    }

    #[test]
    fn rejects_wrappers_duplicates_ambiguous_and_incomplete_results() {
        let shape = Shape::parse("city:string,active:boolean").unwrap();
        assert!(shape.accepts(br#"{"active":false,"city":"Oslo"}"#));
        for raw in [
            r#"[{"city":"Oslo","active":false}]"#,
            r#"{"\u0063ity":"Oslo","city":"Bergen","active":true}"#,
            r#"{"city":"Oslo","active":"false"}"#,
            r#"{"City":"Oslo","active":false}"#,
            r#"{"city":"Oslo"}"#,
            r#"{"city":"Oslo","active":true,"id":1}"#,
            r#"{"city":"Oslo","active":false} debug"#,
        ] {
            assert!(!shape.accepts(raw.as_bytes()), "{raw}");
        }
        assert!(!shape.accepts(b"\xff"));
    }

    #[test]
    fn distinguishes_numbers_and_container_types() {
        let shape =
            Shape::parse("id:integer,rate:number,items:array,meta:object,next:null").unwrap();
        let raw = r#"{"id":-3,"rate":0.6,"items":[1],"meta":{"ok":true},"next":null}"#;
        assert!(shape.accepts(raw.as_bytes()));
        for (a, b) in [
            ("-3", "-3.0"),
            ("[1]", "{}"),
            (r#"{"ok":true}"#, "[]"),
            ("null", "0"),
        ] {
            assert!(!shape.accepts(raw.replace(a, b).as_bytes()));
        }
    }
}
