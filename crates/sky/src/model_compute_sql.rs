// Sky by NEXCORE · Created by Teo
// SPDX-License-Identifier: MPL-2.0

//! A read-only analytical query on one already granted in-memory snapshot.
use super::{
    Budget, INPUT, J, MAX_EXPR, MAX_RESULT_BYTES, MAX_RESULT_ITEMS, R, SOURCE_BYTES, SOURCE_SIZE,
    Value, input, json,
};
use rusqlite::{
    Connection, Error, ErrorCode,
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
    params_from_iter,
    types::{Value as Cell, ValueRef},
};
use std::cell::Cell as Counter;

pub(super) const RECURSION: &str = "Recursive SQL is unavailable. Use a non-recursive CTE or a separate integer formula with fold or foldmap.";
pub(super) const QUERY_PATH: &str = "This SQL call has no input file. To query the input table data, supply the granted path on every code_compute call. Use one read-only SELECT or non-recursive WITH.";
pub(super) const QUERY_FIELDS: &str = "Use one read-only SELECT or non-recursive WITH over data. Reread the header or JSON keys with code_read. Use those exact column names and quote reserved words.";
pub(super) const TABLE_QUERY: &str = "Use one read-only SELECT or non-recursive WITH over data and the exact field names. Check column spelling and quote reserved words.";
pub(super) const QUERY: &str = "Invalid table query. Use one read-only SELECT or non-recursive WITH over data and the CSV header names.";
pub(super) const FORM: &str =
    "Tabular SQL needs a granted CSV/TSV path and one SELECT or WITH statement.";
pub(super) const SOURCE_FORM: &str = "Use a granted CSV/TSV or JSON records path, or a .md or .txt path ending in a JSON array of records.";
pub(super) const OBJECT_FORM: &str = "Use a formula on the JSON object, e.g. sum(data.items) for an integer array field. SQL requires a flat record array or CSV/TSV.";
pub(super) const JSON_FORM: &str = "Keep the JSON path and use a formula in expr. For an object with an integer array named items, use sum(data.items). SQL tables require CSV/TSV.";
pub(super) const CELLS: &str = "Return small rows of integers or short identifier labels. Cast or round fractional results explicitly.";
pub(super) const RESULT_SIZE: &str = "The SQL result exceeds 128 cells or 2048 bytes. Aggregate in SQL or select a smaller set of rows and columns.";
pub(super) const WORK: &str =
    "Query exceeded the bounded SQLite work limit. Reduce intermediate rows or simplify the query.";
pub(super) const COLUMNS: &str = "SQL requires 1 to 64 distinct column names ignoring ASCII case.";
const MAX_COLS: usize = 64;

pub(super) fn is_query(expr: &str) -> bool {
    let text = expr.trim_start();
    let Some((word, rest)) = text.split_once(char::is_whitespace) else {
        return false;
    };
    (word.eq_ignore_ascii_case("SELECT") || word.eq_ignore_ascii_case("WITH"))
        && !rest.trim_start().starts_with('=')
}

fn starts_recursive_cte(expr: &str) -> bool {
    let mut words = expr.split_whitespace();
    matches!((words.next(), words.next()), (Some(a), Some(b))
        if a.eq_ignore_ascii_case("WITH") && b.eq_ignore_ascii_case("RECURSIVE"))
}

pub(super) fn label(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

pub(super) fn valid_rows(v: &J, scalar: bool) -> bool {
    let Some(rows) = v.as_array() else {
        return false;
    };
    let mut count = 0;
    let mut width = None;
    rows.len() <= MAX_RESULT_ITEMS
        && rows.iter().all(|r| {
            let Some(row) = r.as_array() else {
                return false;
            };
            count += row.len();
            !row.is_empty()
                && row.len() <= MAX_COLS
                && *width.get_or_insert(row.len()) == row.len()
                && count <= MAX_RESULT_ITEMS
                && row.iter().all(|v| {
                    (scalar
                        && matches!(v, J::Number(n) if n.parse::<f64>().is_ok_and(f64::is_finite)))
                        || (!scalar && matches!(v, J::Null))
                        || v.as_str().is_some_and(label)
                        || v.as_integer_lexeme()
                            .is_some_and(|s| s.parse::<i64>().is_ok_and(|n| n.to_string() == s))
                })
        })
}

fn sql_error(err: Error) -> &'static str {
    if matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::OperationInterrupted | ErrorCode::TooBig | ErrorCode::OutOfMemory)
    ) {
        WORK
    } else {
        TABLE_QUERY
    }
}

fn authorize(ctx: AuthContext<'_>) -> Authorization {
    let allowed = match ctx.action {
        AuthAction::Select => true,
        AuthAction::Read { table_name, .. } => table_name.eq_ignore_ascii_case("data"),
        AuthAction::Function { function_name } => matches!(
            function_name,
            "abs"
                | "sin"
                | "cos"
                | "tan"
                | "asin"
                | "acos"
                | "atan"
                | "atan2"
                | "sqrt"
                | "radians"
                | "degrees"
                | "pi"
                | "pow"
                | "avg"
                | "count"
                | "sum"
                | "total"
                | "min"
                | "max"
                | "round"
                | "coalesce"
                | "ifnull"
                | "nullif"
                | "iif"
                | "lower"
                | "upper"
                | "trim"
                | "substr"
                | "substring"
                | "length"
                | "like"
                | "lag"
                | "lead"
                | "row_number"
                | "rank"
                | "dense_rank"
                | "first_value"
                | "last_value"
                | "nth_value"
                | "ntile"
        ),
        _ => false,
    };
    if allowed {
        Authorization::Allow
    } else {
        Authorization::Deny
    }
}

fn exact_integer(text: &str) -> Option<i64> {
    text.parse::<i64>().ok().filter(|n| n.to_string() == text)
}

fn load(db: &mut Connection, table: &input::Table, typed: bool) -> R<()> {
    let names = &table.headers;
    if names.is_empty() || names.len() > MAX_COLS || names.iter().any(|s| s.contains('\0')) {
        return Err(COLUMNS);
    }
    let columns = names
        .iter()
        .map(|name| format!("\"{}\"", name.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(",");
    // No type affinity: preserve textual IDs such as "001". Use an INTEGER only
    // when the entire column has losslessly representable integer literals.
    db.execute(&format!("CREATE TABLE data ({columns})"), [])
        .map_err(|_| COLUMNS)?;
    let mut numeric = vec![!typed; names.len()];
    if !typed {
        for item in &table.rows {
            let Value::Row(row, _) = item else {
                return Err(INPUT);
            };
            for (i, key) in names.iter().enumerate() {
                let Some(Value::Text(text)) = row.get(key) else {
                    return Err(INPUT);
                };
                numeric[i] &= exact_integer(text).is_some();
            }
        }
    }
    let tx = db.transaction().map_err(sql_error)?;
    let placeholders = vec!["?"; names.len()].join(",");
    let mut insert = tx
        .prepare(&format!("INSERT INTO data VALUES ({placeholders})"))
        .map_err(sql_error)?;
    for item in &table.rows {
        let Value::Row(row, _) = item else {
            return Err(INPUT);
        };
        let mut cells = Vec::with_capacity(names.len());
        for (i, key) in names.iter().enumerate() {
            cells.push(match row.get(key).ok_or(INPUT)? {
                Value::Text(text) if numeric[i] => Cell::Integer(exact_integer(text).ok_or(INPUT)?),
                Value::Text(text) => Cell::Text(text.to_string()),
                Value::Int(n) if typed => {
                    Cell::Integer(i64::try_from(*n).map_err(|_| input::RECORDS)?)
                }
                Value::Null if typed => Cell::Null,
                _ => return Err(input::RECORDS),
            });
        }
        insert.execute(params_from_iter(cells)).map_err(sql_error)?;
    }
    drop(insert);
    tx.commit().map_err(sql_error)
}

fn register_math(db: &Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    type UnaryFunction = fn(f64) -> f64;
    let unary: &[(&str, UnaryFunction)] = &[
        ("sqrt", f64::sqrt),
        ("sin", f64::sin),
        ("cos", f64::cos),
        ("tan", f64::tan),
        ("asin", f64::asin),
        ("acos", f64::acos),
        ("atan", f64::atan),
        ("radians", f64::to_radians),
        ("degrees", f64::to_degrees),
    ];
    for &(name, op) in unary {
        db.create_scalar_function(name, 1, flags, move |ctx| Ok(op(ctx.get(0)?)))?;
    }
    db.create_scalar_function("atan2", 2, flags, |ctx| {
        Ok(f64::atan2(ctx.get(0)?, ctx.get(1)?))
    })?;
    db.create_scalar_function("pow", 2, flags, |ctx| {
        Ok(f64::powf(ctx.get(0)?, ctx.get(1)?))
    })?;
    db.create_scalar_function("pi", 0, flags, |_| Ok(std::f64::consts::PI))
}

pub(super) fn query(expr: &str, source: Option<(&str, &[u8])>, budget: &mut Budget) -> R<J> {
    let mut db = Connection::open_in_memory().map_err(sql_error)?;
    db.execute_batch("PRAGMA temp_store=MEMORY; PRAGMA trusted_schema=OFF;")
        .map_err(sql_error)?;
    register_math(&db).map_err(sql_error)?;
    if let Some((path, bytes)) = source {
        if bytes.len() > SOURCE_BYTES {
            return Err(SOURCE_SIZE);
        }
        match path.rsplit('.').next() {
            Some(ext @ ("csv" | "tsv")) => {
                let text = std::str::from_utf8(bytes).map_err(|_| INPUT)?;
                let sep = if ext == "csv" { ',' } else { '\t' };
                let table = input::table(text.trim_start_matches('\u{feff}'), sep, budget)?;
                load(&mut db, &table, false)?;
            }
            Some("json" | "md" | "txt") => {
                let table = input::records(path, bytes, budget)?;
                load(&mut db, &table, true)?;
            }
            _ => return Err(SOURCE_FORM),
        }
    }
    db.execute_batch("PRAGMA query_only=ON;")
        .map_err(sql_error)?;
    use Limit::*;
    for (limit, value) in [
        (SQLITE_LIMIT_ATTACHED, 0),
        (SQLITE_LIMIT_LENGTH, 8192),
        (SQLITE_LIMIT_SQL_LENGTH, MAX_EXPR as i32),
        (SQLITE_LIMIT_COLUMN, MAX_COLS as i32),
        (SQLITE_LIMIT_EXPR_DEPTH, 32),
        (SQLITE_LIMIT_COMPOUND_SELECT, 8),
        (SQLITE_LIMIT_VDBE_OP, 16384),
        (SQLITE_LIMIT_VARIABLE_NUMBER, 0),
        (SQLITE_LIMIT_WORKER_THREADS, 0),
    ] {
        db.set_limit(limit, value).map_err(sql_error)?;
    }
    db.authorizer(Some(authorize));
    let ticks = Counter::new(0);
    db.progress_handler(
        250,
        Some(move || {
            ticks.set(ticks.get() + 1);
            ticks.get() >= 800
        }),
    );
    // A previous query never binds a file for the next call. Use only
    // fixed messages here, since SQLite diagnostics can contain input text.
    let mut stmt = db.prepare(expr).map_err(|error| match sql_error(error) {
        TABLE_QUERY if starts_recursive_cte(expr) => RECURSION,
        TABLE_QUERY if source.is_none() => QUERY_PATH,
        TABLE_QUERY => QUERY_FIELDS,
        other => other,
    })?;
    if !stmt.readonly() || stmt.column_count() == 0 {
        return Err(TABLE_QUERY);
    }
    let width = stmt.column_count();
    let mut rows = stmt.query([]).map_err(sql_error)?;
    let mut result = Vec::new();
    let mut size = 2;
    while let Some(row) = rows.next().map_err(sql_error)? {
        if (result.len() + 1) * width > MAX_RESULT_ITEMS {
            return Err(RESULT_SIZE);
        }
        let mut values = Vec::with_capacity(width);
        for col in 0..width {
            let cell = match row.get_ref(col).map_err(sql_error)? {
                ValueRef::Integer(n) => J::Number(n.to_string()),
                ValueRef::Null if source.is_some() => J::Null,
                ValueRef::Real(n) if source.is_none() && n.is_finite() => J::Number(n.to_string()),
                ValueRef::Text(s) => {
                    let value = std::str::from_utf8(s).map_err(|_| CELLS)?;
                    if !label(value) {
                        return Err(CELLS);
                    }
                    J::String(value.to_owned())
                }
                _ => return Err(CELLS),
            };
            values.push(cell);
        }
        let row = J::Array(values);
        size += json::stringify(&row).len() + usize::from(!result.is_empty());
        if size > MAX_RESULT_BYTES {
            return Err(RESULT_SIZE);
        }
        result.push(row);
    }
    Ok(J::Array(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(expr: &str) -> R<J> {
        query(
            expr,
            Some(("metrics.csv", b"key,stamp,n\n007,3,7\n007,1,1\nb,2,2\n")),
            &mut Budget::new(),
        )
    }
    #[test]
    fn rejected_recursive_cte_does_not_suggest_supplying_a_file() {
        let q = "with RECURSIVE t(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM t WHERE n<4) SELECT n FROM t";
        assert_eq!(query(q, None, &mut Budget::new()), Err(RECURSION));
        assert_eq!(super::super::trusted_hint(Some(RECURSION)), Some(RECURSION));
    }

    #[test]
    fn prepare_hints_distinguish_missing_files_and_column_names() {
        let q = "SELECT n FROM data";
        assert!(run(q).is_ok());
        let no_file = query(q, None, &mut Budget::new()).unwrap_err();
        let wrong_key = run("SELECT bogus_private_label FROM data").unwrap_err();
        assert_eq!(no_file, QUERY_PATH);
        assert_eq!(wrong_key, QUERY_FIELDS);
        for hint in [no_file, wrong_key, TABLE_QUERY] {
            assert_eq!(super::super::trusted_hint(Some(hint)), Some(hint));
            assert!(!hint.contains("bogus_private_label"));
        }
        assert!(super::super::trusted_hint(Some("no such column: bogus_private_label")).is_none());
        assert!(query("SELECT 1", None, &mut Budget::new()).is_ok());
        assert_eq!(run("SELECT 1.5 FROM data").unwrap_err(), CELLS);
    }

    #[test]
    fn windows_and_labels_preserve_group_identity() {
        let r=run("WITH s AS (SELECT key,n,lag(n) OVER (PARTITION BY key ORDER BY stamp) AS prev FROM data) SELECT key,sum(n-coalesce(prev,0)) FROM s GROUP BY key ORDER BY key").unwrap();
        assert_eq!(json::stringify(&r), r#"[["007",7],["b",2]]"#);
        assert!(valid_rows(&r, false));
        assert_eq!(
            json::stringify(&run("SELECT count(*) FROM data WHERE n>10").unwrap()),
            "[[0]]"
        );
    }
    #[test]
    fn scalar_math_is_bounded_and_has_no_snapshot() {
        let run = |expr| query(expr, None, &mut Budget::new());
        let rows = run("WITH x AS (SELECT radians(30) AS a) SELECT round(sin(a),8), sqrt(2.25), degrees(atan2(1,0)) FROM x").unwrap();
        assert_eq!(json::stringify(&rows), "[[0.5,1.5,90]]");
        assert!(valid_rows(&rows, true));
        assert!(!valid_rows(&rows, false));
        for expr in [
            "SELECT * FROM data",
            "SELECT sqlite_version()",
            "SELECT 1e999",
            "SELECT sqrt(-1)",
            "SELECT 1; SELECT 2",
        ] {
            assert!(run(expr).is_err(), "{expr}");
        }
    }

    #[test]
    fn query_literal_records_preserves_identifiers_nulls_order_and_authorization() {
        let src = br#"A [key,flag] example. Rows: [{"k":"005","n":-5,"a":true,"t":"quote\"[]"},{"n":null,"a":false,"k":"2","t":"[x]"}]"#;
        let test = |expr| query(expr, Some(("spec.md", src)), &mut Budget::new());
        let result = test("SELECT k, a, coalesce(n,8) FROM data ORDER BY rowid").unwrap();
        assert_eq!(json::stringify(&result), r#"[["005",1,-5],["2",0,8]]"#);
        let rows = test("SELECT k, n FROM data ORDER BY rowid").unwrap();
        assert_eq!(json::stringify(&rows), r#"[["005",-5],["2",null]]"#);
        assert!(valid_rows(&rows, false));
        assert!(!valid_rows(&rows, true));
        assert!(test("SELECT name FROM sqlite_schema").is_err());
        assert!(test("SELECT * FROM data; DROP TABLE data").is_err());
        for s in [
            r#"[{"x":3.4}]"#,
            r#"[{"x":9223372036854775808}]"#,
            r#"[{"x":0},{"y":1}]"#,
            r#"[{"a":1,"A":2}]"#,
            r#"[{"a":[1,2]}]"#,
        ] {
            assert!(
                query(
                    "SELECT count(*) FROM data",
                    Some(("log.json", s.as_bytes())),
                    &mut Budget::new()
                )
                .is_err()
            );
        }
    }

    #[test]
    fn query_is_bounded_and_snapshot_only() {
        assert!(run("SELECT key FROM data; SELECT key FROM data").is_err());
        assert!(run("SELECT name FROM sqlite_schema").is_err());
        assert!(run("WITH s AS (SELECT n FROM data) DELETE FROM data").is_err());
        assert!(run("SELECT 1.5 FROM data").is_err());
        assert!(
            query(
                "SELECT * FROM data",
                Some(("x.json", b"[]")),
                &mut Budget::new()
            )
            .is_err()
        );
    }
}
