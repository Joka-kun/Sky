// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

use crate::json::{self, JsonValue};
fn member<'a>(item: &'a mut JsonValue, key: &str) -> Option<&'a mut JsonValue> {
    let JsonValue::Object(fields) = item else {
        return None;
    };
    fields.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
}

pub(super) fn advertise_edit_actions(schema: &mut JsonValue, actions: &[&str], help: &str) {
    let JsonValue::Array(tools) = schema else {
        return;
    };
    for tool in tools {
        let Some(f) = member(tool, "function") else {
            continue;
        };
        if f.get("name").and_then(JsonValue::as_str) != Some("code_change") {
            continue;
        }
        if let Some(JsonValue::String(description)) =
            member(f, "description").filter(|_| !help.is_empty())
        {
            description.push(' ');
            description.push_str(help);
        }
        let Some(p) = member(f, "parameters") else {
            continue;
        };
        if let Some(JsonValue::Array(keys)) = member(p, "required") {
            keys.retain(|key| key.as_str() != Some("old"));
        }
        if let Some(JsonValue::Array(values)) = member(p, "properties")
            .and_then(|v| member(v, "action"))
            .and_then(|v| member(v, "enum"))
        {
            values.extend(
                actions
                    .iter()
                    .map(|action| JsonValue::String((*action).into())),
            );
        }
    }
}

pub(super) fn constrain_code_run_command_ids(
    mut schema: JsonValue,
    command_ids: &[String],
) -> JsonValue {
    if command_ids.is_empty() {
        return schema;
    }
    if let JsonValue::Array(tools) = &mut schema {
        for tool in tools {
            if let JsonValue::Object(tool_obj) = tool {
                let is_code_run = tool_obj
                    .iter()
                    .any(|(k, v)| k == "function" && matches!(v, JsonValue::Object(f) if f.iter().any(|(fk, fv)| fk == "name" && fv.as_str() == Some("code_run"))));
                if is_code_run {
                    for (k, v) in tool_obj.iter_mut() {
                        if k == "function"
                            && let JsonValue::Object(func_obj) = v
                        {
                            for (fk, fv) in func_obj.iter_mut() {
                                if fk == "parameters"
                                    && let JsonValue::Object(param_obj) = fv
                                {
                                    for (pk, pv) in param_obj.iter_mut() {
                                        if pk == "properties"
                                            && let JsonValue::Object(prop_obj) = pv
                                        {
                                            for (idk, idv) in prop_obj.iter_mut() {
                                                if idk == "id"
                                                    && let JsonValue::Object(id_props) = idv
                                                {
                                                    let enum_vals = command_ids
                                                        .iter()
                                                        .map(|id| JsonValue::String(id.clone()))
                                                        .collect();
                                                    id_props.push((
                                                        "enum".to_string(),
                                                        JsonValue::Array(enum_vals),
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    schema
}

pub fn tool_schema() -> JsonValue {
    const SCHEMA_STR: &str = r#"[
  {
    "type": "function",
    "function": {
      "name": "code_read",
      "description": "Read a granted project-relative path. start/end are inclusive, 1-based lines. For the entire file or range, pass each next verbatim as cursor with the same path and no bounds. STALE_READ needs a fresh read.",
      "parameters": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "path": { "type": "string" },
          "start": { "type": "integer", "minimum": 1 },
          "end": { "type": "integer", "minimum": 1 },
          "cursor": { "type": "string", "maxLength": 127 }
        },
        "required": ["path"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "code_search",
      "description": "Find a literal key in granted files. Results are path:line:text; read that path with start=end=line. If truncated and all matches matter, read every relevant file through its final page.",
      "parameters": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "query": {
            "type": "string",
            "minLength": 1,
            "maxLength": 4000
          },
          "path": {
            "type": "string",
            "default": "."
          },
          "paths_only": {
            "type": "boolean",
            "description": "Match a literal substring of granted paths instead of file contents."
          }
        },
        "required": ["query"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "code_change",
      "description": "For a local edit, replace one unique nonempty old substring with new. replace/delete require a fresh code_read. create needs a missing path; delete needs empty new. Both ignore old.",
      "parameters": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "path": { "type": "string" },
          "action": {
            "type": "string",
            "enum": ["create", "replace", "delete"]
          },
          "old": {
            "type": "string",
            "minLength": 1
          },
          "new": { "type": "string", "description": "Replacement text. For replace, always send this field. To remove the matched substring send an explicit empty string." }
        },
        "required": ["path", "action", "old", "new"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "code_write",
      "description": "Write a whole file (4 MiB max). Read an existing file first, even if empty; reread after writing. Empty content cannot erase an existing nonempty file. For a small replacement use code_change.",
      "parameters": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "path": { "type": "string" },
          "content": { "type": "string" }
        },
        "required": ["path", "content"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "code_run",
      "description": "Execute one ID from sealed contract commands; check IDs are not command IDs; use code_verify with {} to execute all selected checks; no argv/cwd/env overrides.",
      "parameters": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "id": { "type": "string" }
        },
        "required": ["id"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "code_compute",
      "description": "3D rotations without a path: orient3([forward xyz],[up xyz]) maps local -Z and +Y to the chosen direction and projected up, returning quaternion xyzw. rotate3([xyzw],[xyz]) applies one. For floating-point math omit path and use a SQLite SELECT or WITH query (sqrt, trig in radians, atan2(y,x), degrees, radians, pow). For CSV/TSV or JSON object arrays use path and a SQLite SELECT or WITH query on table data. Window functions and non-recursive CTEs only. Supply path on each call that uses data. Bindings do not persist across calls. CSV infers integer columns. JSON preserves strings, integers, nulls and boolean 0/1. rowid follows input order. A .md/.txt path loads the final JSON array after a colon, equals sign or line break. Return small integer or identifier columns, ordered if needed. Use the resulting rows when writing the output. Alternatively use exact i128 formulas. Statements use ; return the last. name=expr binds at statement start. Compare == != < <= > >= (= inside expressions). Lists [a,b], 0-based indexing, + - * / % (truncate), pow(a,n) n=0..127, xor(a,b) (no bitwise operators; for bit i of nonnegative x use x/pow(2,i)%2), if(c,t,f), range(n) or range(start,n) excludes n (0<=start<=n<=2048), zeros(n), len/sum/min/max(list), min(a,b,...), max(a,b,...), set(list,i,v). map(list,expr) binds x,i. map(list,name,expr) binds only name, preserving outer x,i,acc. Use a fresh name, not x,i,acc,data; fold(list,init,expr) binds acc,x,i. foldmap(rows,vector,expr) evaluates expr for one cell i at a time per row x, always using the previous vector acc; e.g. foldmap(data,zeros(4),acc[i]+x[i]) sums four columns. Use for dynamic programming with bounded states. let(name,value,body) captures an outer value. Never mix SQL and formulas. For JSON objects and nested arrays use formulas, e.g. sum(data.items) or sum(map(data,x[0])). Granted JSON/header CSV/TSV becomes data; row.field or row[key]. Numeric strings compare as integers.",
      "parameters": {
        "type":"object","additionalProperties":false,
        "properties":{"expr":{"type":"string","maxLength":4096},"path":{"type":"string"}},
        "required":["expr"]
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "code_verify",
      "description": "Run all selected checks. Set complete:true when finished; passing ends model turns, failure allows repair. Independent review and protected delivery follow.",
      "parameters": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "complete": { "type": "boolean", "default": false },
          "reason": {
            "type": "string",
            "maxLength": 512,
            "description": "Optional brief metadata explanation; has no effect on check execution."
          }
        }
      }
    }
  },
  {
    "type": "function",
    "function": {
      "name": "code_task",
      "description": "status/diff inspect. finish closes unverified. request_context/blocked close admission; describe what is missing in text. Other actions require text but ignore it.",
      "parameters": {
        "type": "object",
        "additionalProperties": false,
        "properties": {
          "action": {
            "type": "string",
            "enum": ["status", "diff", "finish", "request_context", "blocked"]
          },
          "text": {
            "type": "string",
            "minLength": 1,
            "maxLength": 4000
          }
        },
        "required": ["action", "text"]
      }
    }
  }
]"#;

    #[allow(unused_mut)]
    let mut schema = json::parse(SCHEMA_STR).expect("valid tool schema json");
    #[cfg(feature = "study-post-write-receipt")]
    if let JsonValue::Array(items) = &mut schema {
        for item in items {
            if let JsonValue::Object(fields) = item
                && let Some((_, JsonValue::Object(function))) =
                    fields.iter_mut().find(|(key, _)| key == "function")
                && let Some((_, JsonValue::String(description))) =
                    function.iter_mut().find(|(key, _)| key == "description")
            {
                *description = description.replace("replace/delete require a fresh code_read", "replace/delete require a fresh code_read or your own current write_verified receipt")
                            .replace("reread after writing.", "your own current write_verified receipt covers further edits until an external change.");
            }
        }
    }
    #[cfg(feature = "study-atomic-edits")]
    crate::atomic_edits::advertise(&mut schema);
    schema
}

pub fn tool_schema_with_ui(browser: bool, computer: bool) -> JsonValue {
    let mut schema = tool_schema();
    let make_tool = |name: &str| -> JsonValue {
        let s = format!(
            r#"{{
  "type": "function",
  "function": {{
    "name": "{}",
    "description": "UI automation tool. Observe needs only 3 arguments (action, host, surface). Act needs revision and ref from the fresh observed snapshot. destination is the authorized expected destination AFTER the action, not necessarily the currently observed URL. For a navigating browser click use the approved target URL stated in the task; for set_value or a non-navigating action use the unchanged destination. Value is only used for set_value. Only UI_VERIFIED proves the required postcondition; a click alone is not success.",
    "parameters": {{
      "type": "object",
      "additionalProperties": false,
      "properties": {{
        "action": {{
          "type": "string",
          "enum": ["observe", "click", "set_value"]
        }},
        "host": {{ "type": "string" }},
        "surface": {{ "type": "string" }},
        "ref": {{ "type": "string" }},
        "destination": {{ "type": "string" }},
        "value": {{ "type": "string" }},
        "revision": {{
          "type": "integer",
          "minimum": 1
        }}
      }},
      "required": ["action", "host", "surface"]
    }}
  }}
}}"#,
            name
        );
        json::parse(&s).expect("valid ui tool schema json")
    };
    if let JsonValue::Array(ref mut arr) = schema {
        if browser {
            arr.push(make_tool("code_browser"));
        }
        if computer {
            arr.push(make_tool("code_computer"));
        }
    }
    schema
}
