// Sky by NEXCORE · Created by Teo
// Copyright (c) 2026 Teo
// SPDX-License-Identifier: MPL-2.0

//! A bounded integer worksheet. No host functions, file handles or dynamic code.
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::json::{self, JsonValue as J};
use crate::session::Session;
use crate::tool_protocol::{error_response, error_response_with_message, ok_response};

#[path = "model_compute_input.rs"]
mod input;
#[path = "model_compute_pack.rs"]
mod packed;
#[path = "model_compute_rotation.rs"]
mod rotation;
#[path = "model_compute_selection.rs"]
mod selection;
pub(crate) use selection::route_update_conflict;
#[path = "model_compute_sql.rs"]
mod sql;

type R<T> = Result<T, &'static str>;
type EvalResult<T> = Result<T, Cow<'static, str>>;
const SYNTAX: &str = "Invalid formula. Use name=expression; ...; final_expression.";
const MISSING_DATA: &str = "The variable data is not bound. Include the granted file path in this code_compute call. Each call starts with fresh variables.";
const TYPE: &str = "Invalid value, index, function, or number of arguments.";
const MATH: &str = "Integer overflow or division by zero.";
const LIMIT: &str = "Calculation exceeds the size, depth, or operation limit.";
const INPUT: &str =
    "Expected a small JSON file or a rectangular CSV/TSV file with a unique header.";
const OUTPUT: &str = "Return an integer or a small list of integers.";
const SOURCE_BYTES: usize = 65_536;
const MAX_EXPR: usize = 4096;
const MAX_LIST: usize = 2048;
const DEPTH: usize = 32;
const MAX_RESULT_ITEMS: usize = 128;
const MAX_RESULT_BYTES: usize = 2048;
const EXPR_SIZE: &str = "expr must contain 1 to 4096 UTF-8 bytes.";
const LIST_SIZE: &str = "Lists, table rows and columns are limited to 2048 entries each.";
const RANGE_BOUNDS: &str =
    "range(start,stop) uses integer bounds 0 <= start <= stop <= 2048. The stop value is excluded.";
const VECTOR_LIMIT: &str = "Calculation budget exceeded. foldmap already loops over i. Return one cell using i, row x and vector acc. To build a full vector once per row use fold instead.";
const RANGE: &str = "range(n) requires an integer from 0 through 2048; it yields 0 through n-1.";
const POW: &str = "pow(base,exponent) requires an integer exponent from 0 through 127.";
const CARET: &str =
    "Use pow(base,exponent) for powers or xor(a,b) for bitwise XOR. The ^ spelling is ambiguous.";
const SEPARATOR: &str = "Separate top-level expressions with semicolons. Use commas inside lists and function arguments.";
const DEPTH_LIMIT: &str = "Nesting exceeds the limit of 32 levels.";
const CELL_LIMIT: &str = "Calculation exceeds the total budget of 65536 list and table cells.";
const OP_LIMIT: &str = "Calculation exceeds 100000 evaluation steps.";
const TOKENS: &str = "Formula exceeds 1024 tokens.";
const NODES: &str = "Formula exceeds 512 expression nodes.";
const SOURCE_SIZE: &str = "Input file exceeds 65536 bytes.";
const STRING_SIZE: &str = "A table field or JSON string exceeds 1024 bytes.";
const NUMBERS: &str =
    "Return integers or lists of integers, with at most 128 entries in total and 2048 bytes.";
const EMPTY_INDEX: &str = "The list is empty; it has no valid index.";
const INDEX_PREFIX: &str = "List index must satisfy 0 <= index < ";
const BINDING: &str = "let(name,value,body) needs a variable name other than x, i, acc or data.";

const UNBOUND_IN_LOOP: &str = "Unbound variable in iteration. fold binds x (item), i (index) and acc. In foldmap, x is the row and i is the cell index. For a different name use let(name,x,body).";
const MAP_BINDING: &str = "Use map(list,expr) with implicit x,i or map(list,name,expr) with a name other than x, i, acc or data.";
const FLOOR: &str = "Formula division truncates toward zero. For nonnegative ratios use a/b directly. For mathematical floor of negative ratios adjust for a nonzero remainder.";
const EMPTY_PATH: &str = "Omit path for standalone calculations. Otherwise supply the granted file path. Use fold and foldmap in formulas without SELECT or WITH.";

// Preserve the original messages for checkpoints containing earlier rejections.
const MESSAGES: &[&str] = &[
    SYNTAX,
    TYPE,
    MISSING_DATA,
    MATH,
    LIMIT,
    INPUT,
    OUTPUT,
    EXPR_SIZE,
    LIST_SIZE,
    RANGE,
    RANGE_BOUNDS,
    VECTOR_LIMIT,
    sql::RECURSION,
    POW,
    CARET,
    SEPARATOR,
    DEPTH_LIMIT,
    CELL_LIMIT,
    OP_LIMIT,
    TOKENS,
    NODES,
    SOURCE_SIZE,
    STRING_SIZE,
    NUMBERS,
    EMPTY_INDEX,
    BINDING,
    MAP_BINDING,
    UNBOUND_IN_LOOP,
    FLOOR,
    EMPTY_PATH,
    packed::FORM,
    rotation::FORM,
    selection::FORM,
    selection::TABLE,
    selection::SIZE,
    sql::QUERY,
    sql::FORM,
    sql::JSON_FORM,
    sql::CELLS,
    sql::RESULT_SIZE,
    sql::WORK,
    sql::COLUMNS,
    sql::TABLE_QUERY,
    sql::QUERY_PATH,
    sql::QUERY_FIELDS,
    sql::OBJECT_FORM,
    sql::SOURCE_FORM,
    input::TRAILING_ARRAY,
    input::RECORDS,
];

pub(crate) fn trusted_hint(message: Option<&str>) -> Option<&str> {
    let message = message?;
    if MESSAGES.contains(&message) {
        return Some(message);
    }
    let raw = message.strip_prefix(INDEX_PREFIX)?.strip_suffix('.')?;
    let n: usize = raw.parse().ok()?;
    (n > 0 && n <= MAX_LIST && n.to_string() == raw).then_some(message)
}

fn list_index(key: &Value, len: usize) -> EvalResult<usize> {
    if len == 0 {
        return Err(EMPTY_INDEX.into());
    }
    usize::try_from(key.int()?)
        .ok()
        .filter(|n| *n < len)
        .ok_or_else(|| format!("{INDEX_PREFIX}{len}.").into())
}

pub(crate) fn arguments(args: &J) -> R<(&str, Option<&str>)> {
    crate::tool_protocol::reject_unknown(args, &["expr", "path"]).map_err(|_| SYNTAX)?;
    let expr = args.get("expr").and_then(J::as_str).ok_or(SYNTAX)?;
    if expr.is_empty() || expr.len() > MAX_EXPR {
        return Err(EXPR_SIZE);
    }
    let path = args
        .get("path")
        .map(|v| v.as_str().ok_or(INPUT))
        .transpose()?;
    if let Some(path) = path {
        if path.is_empty() {
            return Err(EMPTY_PATH);
        }
        crate::contract::validate_path_syntax(path, false).map_err(|_| INPUT)?;
    }
    Ok((expr, path))
}

pub(crate) fn dispatch(session: &mut Session, id: &str, args: &J) -> J {
    let invalid =
        |hint: &str| error_response_with_message(Some(id), "INVALID_ARGUMENTS", Some(hint));
    let (expr, path) = match arguments(args) {
        Ok(v) => v,
        Err(e) => return invalid(e),
    };
    let mut budget = Budget::new();
    if rotation::requested(expr) {
        if path.is_some() {
            return invalid(rotation::FORM);
        }
        return match rotation::evaluate(expr) {
            Ok(value) => ok_response(id, vec![("value".into(), value)]),
            Err(hint) => invalid(hint),
        };
    }
    if packed::requested(expr) {
        if path.is_some() {
            return invalid(packed::FORM);
        }
        return match packed::pack(expr) {
            Ok(value) => ok_response(id, vec![("value".into(), value)]),
            Err(hint) => invalid(hint),
        };
    }
    let mut receipt = Vec::new();
    let mut vars = BTreeMap::new();
    let selection = selection::requested(expr);
    if selection && path.is_none() {
        return invalid(selection::FORM);
    }
    let query = sql::is_query(expr);
    let mut tabular = (query && path.is_none()).then(|| sql::query(expr, None, &mut budget));
    if let Some(path) = path {
        if !session.state.selected().iter().any(|grant| grant == path) {
            return error_response(Some(id), "DENIED");
        }
        let snapshot = match session.state.read(path) {
            Ok(Some(s)) => s,
            Ok(None) => return error_response(Some(id), "FILE_NOT_FOUND"),
            Err(_) => {
                session.gate.close();
                return error_response(Some(id), "INTEGRITY_ERROR");
            }
        };
        if selection {
            tabular = Some(selection::evaluate(
                expr,
                path,
                &snapshot.bytes,
                &mut budget,
            ));
        } else if query {
            tabular = Some(sql::query(expr, Some((path, &snapshot.bytes)), &mut budget));
        } else {
            match input::load(path, &snapshot.bytes, &mut budget) {
                Ok(data) => {
                    vars.insert("data".into(), data);
                }
                Err(e) => return invalid(e),
            }
        }
        receipt.push(("path".into(), J::String(path.into())));
        receipt.push(("sha256".into(), J::String(snapshot.sha256)));
    }
    match tabular
        .map(|r| r.map_err(Cow::Borrowed))
        .unwrap_or_else(|| calculate(expr, vars, &mut budget))
    {
        Ok(value) => {
            receipt.push(("value".into(), value));
            ok_response(id, receipt)
        }
        Err(e) => invalid(e.as_ref()),
    }
}

// Lists and rows are immutable. References copy in O(1), including fold state.
#[derive(Clone)]
enum Value {
    Int(i128),
    Text(Rc<str>),
    List(Rc<[Value]>, usize),
    Row(Rc<BTreeMap<Rc<str>, Value>>, usize),
    Null,
    Other,
}

impl Value {
    fn int(&self) -> R<i128> {
        match self {
            Self::Int(n) => Ok(*n),
            Self::Text(s) => s.parse().map_err(|_| TYPE),
            _ => Err(TYPE),
        }
    }
    fn list(&self) -> R<&[Value]> {
        match self {
            Self::List(items, _) => Ok(items),
            _ => Err(TYPE),
        }
    }
    fn depth(&self) -> usize {
        match self {
            Self::List(_, d) | Self::Row(_, d) => *d,
            _ => 0,
        }
    }
    fn index(&self, key: &Value) -> EvalResult<Value> {
        match (self, key) {
            (Self::Row(row, _), Self::Text(s)) => Ok(row.get(s.as_ref()).cloned().ok_or(TYPE)?),
            (Self::List(items, _), _) => Ok(items[list_index(key, items.len())?].clone()),
            _ => Err(TYPE.into()),
        }
    }
}

struct Budget {
    ops: usize,
    cells: usize,
}
impl Budget {
    fn new() -> Self {
        Self {
            ops: 100_000,
            cells: 65_536,
        }
    }
    fn charge(&mut self, n: usize) -> R<()> {
        self.ops = self.ops.checked_sub(n).ok_or(OP_LIMIT)?;
        Ok(())
    }
    fn cells(&mut self, n: usize) -> R<()> {
        if n > MAX_LIST {
            return Err(LIST_SIZE);
        }
        self.cells = self.cells.checked_sub(n + 1).ok_or(CELL_LIMIT)?;
        Ok(())
    }
}

fn list(items: Vec<Value>) -> R<Value> {
    let depth = items.iter().map(Value::depth).max().unwrap_or(0) + 1;
    if depth > DEPTH {
        return Err(DEPTH_LIMIT);
    }
    Ok(Value::List(items.into(), depth))
}

// Keep an immutable list when any formula still holds a reference to it.
// In a fold the previous state usually has one owner after the operands are
// evaluated. A scalar update then needs no new allocation or full-list scan.
fn set_item(
    mut target: Value,
    index: usize,
    item: Value,
    budget: &mut Budget,
) -> EvalResult<Value> {
    let Value::List(items, depth) = &mut target else {
        return Err(TYPE.into());
    };
    let item_depth = item.depth() + 1;
    if item_depth > DEPTH {
        return Err(DEPTH_LIMIT.into());
    }
    if Rc::get_mut(items).is_none() {
        budget.cells(items.len())?;
    }
    let items = Rc::make_mut(items);
    let old_depth = items[index].depth() + 1;
    items[index] = item;
    if old_depth == *depth && item_depth < old_depth {
        budget.charge(items.len())?;
        *depth = items.iter().map(Value::depth).max().unwrap_or(0) + 1;
    } else {
        *depth = (*depth).max(item_depth);
    }
    Ok(target)
}

fn tokens(source: &str) -> R<Vec<&str>> {
    let b = source.as_bytes();
    let mut result = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        i += 1;
        match b[start] {
            c if c.is_ascii_whitespace() => continue,
            c if c.is_ascii_alphabetic() || c == b'_' => {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
            }
            c if c.is_ascii_digit() => {
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
            }
            b'"' => loop {
                match b.get(i) {
                    Some(b'\\') => i += 2,
                    Some(b'"') => {
                        i += 1;
                        break;
                    }
                    Some(_) => i += 1,
                    None => return Err(SYNTAX),
                }
            },
            b'^' => return Err(CARET),
            b'*' if b.get(i) == Some(&b'*') => return Err(POW),
            b'<' | b'>' | b'=' | b'!' if b.get(i) == Some(&b'=') => i += 1,
            b'+' | b'-' | b'*' | b'/' | b'%' | b'<' | b'>' | b'=' | b';' | b'.' | b',' | b'('
            | b')' | b'[' | b']' => (),
            _ => return Err(SYNTAX),
        }
        if result.len() >= 1024 {
            return Err(TOKENS);
        }
        result.push(&source[start..i]);
    }
    Ok(result)
}

fn name(s: &str) -> bool {
    s.as_bytes()
        .first()
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
}

fn precedence(op: &str) -> u8 {
    match op {
        "=" | "==" | "!=" | "<" | ">" | "<=" | ">=" => 1,
        "+" | "-" => 2,
        "*" | "/" | "%" => 3,
        _ => 0,
    }
}

type Id = usize;
enum Expr<'a> {
    Literal(Value),
    Var(&'a str),
    Binary(&'a str, Id, Id),
    Neg(Id),
    Call(&'a str, Vec<Id>),
    List(Vec<Id>),
    Index(Id, Id),
}
struct Parser<'a> {
    tokens: Vec<&'a str>,
    pos: usize,
    nodes: Vec<Expr<'a>>,
}
impl<'a> Parser<'a> {
    fn peek(&self) -> &'a str {
        self.tokens.get(self.pos).copied().unwrap_or("")
    }
    fn next(&mut self) -> R<&'a str> {
        let token = self.tokens.get(self.pos).copied().ok_or(SYNTAX)?;
        self.pos += 1;
        Ok(token)
    }
    fn take(&mut self, token: &str) -> bool {
        if self.peek() != token {
            return false;
        }
        self.pos += 1;
        true
    }
    fn node(&mut self, expression: Expr<'a>) -> R<Id> {
        if self.nodes.len() >= 512 {
            return Err(NODES);
        }
        self.nodes.push(expression);
        Ok(self.nodes.len() - 1)
    }
    fn args(&mut self, end: &str, depth: usize) -> R<Vec<Id>> {
        let mut args = Vec::new();
        if self.take(end) {
            return Ok(args);
        }
        loop {
            args.push(self.expr(1, depth)?);
            if self.take(end) {
                return Ok(args);
            }
            if !self.take(",") {
                return Err(SEPARATOR);
            }
        }
    }
    fn expr(&mut self, min: u8, depth: usize) -> R<Id> {
        if depth > DEPTH {
            return Err(DEPTH_LIMIT);
        }
        let token = self.next()?;
        let expr = match token {
            "-" => {
                // Parse the magnitude with its sign, including i128::MIN.
                if self
                    .peek()
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_digit)
                {
                    let value = format!("-{}", self.next()?).parse().map_err(|_| MATH)?;
                    Expr::Literal(Value::Int(value))
                } else {
                    Expr::Neg(self.expr(4, depth + 1)?)
                }
            }
            "(" => {
                let id = self.expr(1, depth + 1)?;
                if !self.take(")") {
                    return Err(SYNTAX);
                }
                return self.tail(id, min, depth);
            }
            "[" => Expr::List(self.args("]", depth + 1)?),
            s if name(s) => {
                if self.take("(") {
                    Expr::Call(s, self.args(")", depth + 1)?)
                } else {
                    Expr::Var(s)
                }
            }
            s if s.starts_with('"') => {
                let value = json::parse(s).map_err(|_| SYNTAX)?;
                Expr::Literal(Value::Text(Rc::from(value.as_str().ok_or(SYNTAX)?)))
            }
            s if s.as_bytes()[0].is_ascii_digit() => {
                Expr::Literal(Value::Int(s.parse().map_err(|_| MATH)?))
            }
            _ => return Err(SYNTAX),
        };
        let id = self.node(expr)?;
        self.tail(id, min, depth)
    }
    fn tail(&mut self, mut left: Id, min: u8, depth: usize) -> R<Id> {
        loop {
            if self.take("[") {
                let key = self.expr(1, depth + 1)?;
                if !self.take("]") {
                    return Err(SYNTAX);
                }
                left = self.node(Expr::Index(left, key))?;
            } else if self.take(".") {
                let field = self.next()?;
                if !name(field) {
                    return Err(SYNTAX);
                }
                let key = self.node(Expr::Literal(Value::Text(Rc::from(field))))?;
                left = self.node(Expr::Index(left, key))?;
            } else {
                let op = self.peek();
                let p = precedence(op);
                if p < min {
                    return Ok(left);
                }
                self.pos += 1;
                let right = self.expr(p + 1, depth + 1)?;
                left = self.node(Expr::Binary(op, left, right))?;
            }
        }
    }
}

fn binary(op: &str, a: Value, b: Value) -> R<Value> {
    if matches!(op, "=" | "==" | "!=") {
        let equal = match (a.int(), b.int()) {
            (Ok(a), Ok(b)) => a == b,
            _ => match (&a, &b) {
                (Value::Text(a), Value::Text(b)) => a == b,
                (Value::Text(_), Value::Int(_)) | (Value::Int(_), Value::Text(_)) => false,
                _ => return Err(TYPE),
            },
        };
        return Ok(Value::Int((equal == (op != "!=")) as i128));
    }
    let (a, b) = (a.int()?, b.int()?);
    let value = match op {
        "+" => a.checked_add(b),
        "-" => a.checked_sub(b),
        "*" => a.checked_mul(b),
        "/" => a.checked_div(b),
        "%" => a.checked_rem(b),
        "<" => Some((a < b) as i128),
        ">" => Some((a > b) as i128),
        "<=" => Some((a <= b) as i128),
        ">=" => Some((a >= b) as i128),
        _ => return Err(SYNTAX),
    };
    Ok(Value::Int(value.ok_or(MATH)?))
}

#[derive(Default)]
struct Frame<'a> {
    x: Option<&'a Value>,
    i: Option<usize>,
    acc: Option<&'a Value>,
}

struct Eval<'a, 'b> {
    ast: &'a [Expr<'a>],
    vars: BTreeMap<String, Value>,
    budget: &'b mut Budget,
}
impl Eval<'_, '_> {
    fn with_binding(
        &mut self,
        key: &str,
        value: Value,
        body: Id,
        frame: &Frame,
        depth: usize,
    ) -> EvalResult<Value> {
        let previous = self.vars.insert(key.into(), value);
        let result = self.eval(body, frame, depth);
        if let Some(value) = previous {
            self.vars.insert(key.into(), value);
        } else {
            self.vars.remove(key);
        }
        result
    }

    fn eval(&mut self, id: Id, frame: &Frame, depth: usize) -> EvalResult<Value> {
        if depth > DEPTH {
            return Err(DEPTH_LIMIT.into());
        }
        self.budget.charge(1)?;
        let d = depth + 1;
        match &self.ast[id] {
            Expr::Literal(v) => Ok(v.clone()),
            Expr::Var(key) => match *key {
                "x" => frame.x.cloned().ok_or(TYPE.into()),
                "acc" => frame.acc.cloned().ok_or(TYPE.into()),
                "i" => frame.i.map(|v| Value::Int(v as i128)).ok_or(TYPE.into()),
                "data" => self.vars.get("data").cloned().ok_or(MISSING_DATA.into()),
                key => self.vars.get(key).cloned().ok_or_else(|| {
                    if frame.x.is_some() {
                        UNBOUND_IN_LOOP.into()
                    } else {
                        TYPE.into()
                    }
                }),
            },
            Expr::Index(v, k) => self.eval(*v, frame, d)?.index(&self.eval(*k, frame, d)?),
            Expr::Neg(v) => Ok(Value::Int(
                self.eval(*v, frame, d)?.int()?.checked_neg().ok_or(MATH)?,
            )),
            Expr::Binary(op, a, b) => Ok(binary(
                op,
                self.eval(*a, frame, d)?,
                self.eval(*b, frame, d)?,
            )?),
            Expr::List(ids) => {
                self.budget.cells(ids.len())?;
                Ok(list(
                    ids.iter()
                        .map(|id| self.eval(*id, frame, d))
                        .collect::<EvalResult<_>>()?,
                )?)
            }
            Expr::Call(f, args) => match (*f, args.as_slice()) {
                ("let", [binding, value, body]) => {
                    let Expr::Var(key) = self.ast[*binding] else {
                        return Err(BINDING.into());
                    };
                    if matches!(key, "x" | "i" | "acc" | "data") {
                        return Err(BINDING.into());
                    }
                    let value = self.eval(*value, frame, d)?;
                    self.with_binding(key, value, *body, frame, d)
                }
                ("if", [cond, yes, no]) => {
                    let branch = if self.eval(*cond, frame, d)?.int()? != 0 {
                        yes
                    } else {
                        no
                    };
                    self.eval(*branch, frame, d)
                }
                ("range", [n]) => {
                    let n = self.eval(*n, frame, d)?.int().map_err(|_| RANGE)?;
                    if !(0..=MAX_LIST as i128).contains(&n) {
                        return Err(RANGE.into());
                    }
                    let n = n as usize;
                    self.budget.cells(n)?;
                    Ok(list((0..n).map(|i| Value::Int(i as i128)).collect())?)
                }
                ("range", [start, stop]) => {
                    let start = self
                        .eval(*start, frame, d)?
                        .int()
                        .map_err(|_| RANGE_BOUNDS)?;
                    let stop = self
                        .eval(*stop, frame, d)?
                        .int()
                        .map_err(|_| RANGE_BOUNDS)?;
                    if start < 0 || start > stop || stop > MAX_LIST as i128 {
                        return Err(RANGE_BOUNDS.into());
                    }
                    self.budget.cells((stop - start) as usize)?;
                    Ok(list((start..stop).map(Value::Int).collect())?)
                }
                ("pow", [base, exponent]) => {
                    let base = self.eval(*base, frame, d)?.int()?;
                    let n = self.eval(*exponent, frame, d)?.int().map_err(|_| POW)?;
                    if !(0..=127).contains(&n) {
                        return Err(POW.into());
                    }
                    let exponent = n as u32;
                    // Upper-bound checked exponentiation by squaring at two products per bit.
                    self.budget
                        .charge(2 * (u32::BITS - exponent.leading_zeros()) as usize)?;
                    Ok(Value::Int(base.checked_pow(exponent).ok_or(MATH)?))
                }
                ("xor", [a, b]) => {
                    let a = self.eval(*a, frame, d)?.int()?;
                    let b = self.eval(*b, frame, d)?.int()?;
                    Ok(Value::Int(a ^ b))
                }
                ("len", [v]) => Ok(Value::Int(self.eval(*v, frame, d)?.list()?.len() as i128)),
                ("zeros", [size]) => {
                    let size = self.eval(*size, frame, d)?.int()?;
                    let n = usize::try_from(size).map_err(|_| LIST_SIZE)?;
                    self.budget.cells(n)?;
                    Ok(list(vec![Value::Int(0); n])?)
                }
                ("min" | "max", [first, rest @ ..]) if !rest.is_empty() => {
                    let mut best = self.eval(*first, frame, d)?.int()?;
                    self.budget.charge(rest.len())?;
                    for arg in rest {
                        let next = self.eval(*arg, frame, d)?.int()?;
                        best = if *f == "min" {
                            best.min(next)
                        } else {
                            best.max(next)
                        };
                    }
                    Ok(Value::Int(best))
                }
                ("sum" | "min" | "max", [v]) => {
                    let value = self.eval(*v, frame, d)?;
                    let items = value.list()?;
                    self.budget.charge(items.len())?;
                    let mut nums = items.iter().map(Value::int);
                    let init = if *f == "sum" {
                        0
                    } else {
                        nums.next().ok_or(TYPE)??
                    };
                    let n = nums.try_fold(init, |acc, n| {
                        let n = n?;
                        match *f {
                            "sum" => acc.checked_add(n).ok_or(MATH),
                            "min" => Ok(acc.min(n)),
                            _ => Ok(acc.max(n)),
                        }
                    })?;
                    Ok(Value::Int(n))
                }
                ("set", [v, k, new]) => {
                    let v = self.eval(*v, frame, d)?;
                    let len = v.list()?.len();
                    let k = list_index(&self.eval(*k, frame, d)?, len)?;
                    let item = self.eval(*new, frame, d)?;
                    set_item(v, k, item, self.budget)
                }
                // Vector recurrence: the row remains x and every cell reads
                // the same immutable previous state. No nested map capture.
                ("foldmap", [v, init, body]) => {
                    let rows = self.eval(*v, frame, d)?;
                    let mut acc = self.eval(*init, frame, d)?;
                    let width = acc.list()?.len();
                    for x in rows.list()? {
                        self.budget.charge(1)?;
                        self.budget.cells(width)?;
                        let mut next = Vec::with_capacity(width);
                        for i in 0..width {
                            let cell = Frame {
                                x: Some(x),
                                i: Some(i),
                                acc: Some(&acc),
                            };
                            let value = self.eval(*body, &cell, d).map_err(|err| {
                                // A nested vector can be intentional. Only advise on a failed calculation.
                                if matches!(err.as_ref(), OP_LIMIT | CELL_LIMIT)
                                    && matches!(self.ast[*body], Expr::Call("map", _))
                                {
                                    VECTOR_LIMIT.into()
                                } else {
                                    err
                                }
                            })?;
                            next.push(value);
                        }
                        acc = list(next)?;
                    }
                    Ok(acc)
                }
                ("fold", [v, init, body]) => {
                    let v = self.eval(*v, frame, d)?;
                    let mut acc = self.eval(*init, frame, d)?;
                    // The operands see the entire previous state. Consume it
                    // only after both finish, equivalent to set(acc,k,v).
                    let update = match &self.ast[*body] {
                        Expr::Call("set", args) => match args.as_slice() {
                            [target, key, value]
                                if matches!(self.ast[*target], Expr::Var("acc")) =>
                            {
                                Some((*key, *value))
                            }
                            _ => None,
                        },
                        _ => None,
                    };
                    for (i, x) in v.list()?.iter().enumerate() {
                        let iteration = Frame {
                            x: Some(x),
                            i: Some(i),
                            acc: Some(&acc),
                        };
                        acc = if let Some((key, value)) = update {
                            if d + 1 > DEPTH {
                                return Err(DEPTH_LIMIT.into());
                            }
                            self.budget.charge(2)?; // set() and its acc operand
                            let len = acc.list()?.len();
                            let index = list_index(&self.eval(key, &iteration, d + 1)?, len)?;
                            let item = self.eval(value, &iteration, d + 1)?;
                            set_item(acc, index, item, self.budget)?
                        } else {
                            self.eval(*body, &iteration, d)?
                        };
                    }
                    Ok(acc)
                }
                ("floor", [_]) => Err(FLOOR.into()),
                // Named iteration leaves the enclosing x, i and acc visible.
                ("map", [v, binding, body]) => {
                    let Expr::Var(key) = self.ast[*binding] else {
                        return Err(MAP_BINDING.into());
                    };
                    if matches!(key, "x" | "i" | "acc" | "data") {
                        return Err(MAP_BINDING.into());
                    }
                    let v = self.eval(*v, frame, d)?;
                    let items = v.list()?;
                    self.budget.cells(items.len())?;
                    let mut result = Vec::with_capacity(items.len());
                    for item in items {
                        result.push(self.with_binding(key, item.clone(), *body, frame, d)?);
                    }
                    Ok(list(result)?)
                }
                ("map", [v, body]) => {
                    let v = self.eval(*v, frame, d)?;
                    let items = v.list()?;
                    self.budget.cells(items.len())?;
                    Ok(list(
                        items
                            .iter()
                            .enumerate()
                            .map(|(i, x)| {
                                self.eval(
                                    *body,
                                    &Frame {
                                        x: Some(x),
                                        i: Some(i),
                                        acc: frame.acc,
                                    },
                                    d,
                                )
                            })
                            .collect::<EvalResult<_>>()?,
                    )?)
                }
                _ => Err(TYPE.into()),
            },
        }
    }
}

// Charge every list entry before descending or allocating. This also bounds
// the expansion of shared subtrees, including trees of empty lists.
fn result(v: &Value, remaining: &mut usize) -> R<J> {
    if let Value::List(items, _) = v {
        *remaining = remaining.checked_sub(items.len()).ok_or(NUMBERS)?;
        return Ok(J::Array(
            items
                .iter()
                .map(|v| result(v, remaining))
                .collect::<R<_>>()?,
        ));
    }
    Ok(J::Number(v.int().map_err(|_| NUMBERS)?.to_string()))
}

fn calculate(expr: &str, vars: BTreeMap<String, Value>, budget: &mut Budget) -> EvalResult<J> {
    let mut parser = Parser {
        tokens: tokens(expr)?,
        pos: 0,
        nodes: Vec::new(),
    };
    let mut statements = Vec::new();
    loop {
        let key = parser.peek();
        let assignment = name(key)
            && !matches!(key, "x" | "i" | "acc" | "data")
            && parser.tokens.get(parser.pos + 1) == Some(&"=");
        if assignment {
            parser.pos += 2;
        }
        let id = parser.expr(1, 0)?;
        statements.push((assignment.then_some(key), id));
        if parser.peek() == "" {
            break;
        }
        if !parser.take(";") {
            return Err(SEPARATOR.into());
        }
        if parser.peek() == "" {
            break;
        }
    }

    let frame = Frame::default();
    let mut eval = Eval {
        ast: &parser.nodes,
        vars,
        budget,
    };
    let mut last = Value::Other;
    for (name, id) in statements {
        last = eval.eval(id, &frame, 0)?;
        if let Some(name) = name {
            eval.vars.insert(name.to_string(), last.clone());
        }
    }
    let mut remaining = MAX_RESULT_ITEMS;
    let value = result(&last, &mut remaining)?;
    if json::stringify(&value).len() > MAX_RESULT_BYTES {
        return Err(NUMBERS.into());
    }
    Ok(value)
}

fn valid_output(v: &J, remaining: &mut usize, depth: usize) -> bool {
    if depth > DEPTH {
        return false;
    }
    match v {
        J::Array(a) => {
            if depth >= DEPTH {
                return false;
            }
            let Some(left) = remaining.checked_sub(a.len()) else {
                return false;
            };
            *remaining = left;
            a.iter().all(|v| valid_output(v, remaining, depth + 1))
        }
        v => v
            .as_integer_lexeme()
            .and_then(|s| s.parse::<i128>().ok().filter(|n| n.to_string() == s))
            .is_some(),
    }
}

pub(crate) fn validate_success(call: &crate::stream_turn::ToolCall, result: &J) -> R<()> {
    let bad = "PROTOCOL_ERROR";
    let (expr, path) = arguments(&call.arguments).map_err(|_| bad)?;
    let fields = result.as_object().ok_or(bad)?;
    if fields.len() != if path.is_some() { 5 } else { 3 }
        || result.get("id").and_then(J::as_str) != Some(call.id.as_str())
        || result.get("ok") != Some(&J::Bool(true))
    {
        return Err(bad);
    }
    if let Some(path) = path {
        let hash = result.get("sha256").and_then(J::as_str).ok_or(bad)?;
        if result.get("path").and_then(J::as_str) != Some(path)
            || hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(bad);
        }
    }
    let value = result.get("value").ok_or(bad)?;
    let mut remaining = MAX_RESULT_ITEMS;
    let valid = if rotation::requested(expr) {
        path.is_none() && rotation::evaluate(expr).as_ref() == Ok(value)
    } else if packed::requested(expr) {
        path.is_none() && packed::pack(expr).as_ref() == Ok(value)
    } else if selection::requested(expr) {
        path.is_some() && selection::valid_answer(expr, value)
    } else if sql::is_query(expr) {
        sql::valid_rows(value, path.is_none())
    } else {
        valid_output(value, &mut remaining, 0)
    };
    if !valid || json::stringify(value).len() > MAX_RESULT_BYTES {
        return Err(bad);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn run(s: &str) -> EvalResult<J> {
        calculate(s, BTreeMap::new(), &mut Budget::new())
    }
    fn with_file(s: &str, path: &str, bytes: &[u8]) -> EvalResult<J> {
        let mut budget = Budget::new();
        let table = input::load(path, bytes, &mut budget)?;
        calculate(s, BTreeMap::from([("data".into(), table)]), &mut budget)
    }

    #[test]
    fn code_compute_exact_primitives_and_sequential_array_state() {
        for (expr, want) in [
            ("9007199254740993*3-2", "27021597764222977"),
            (
                r#"["03"=="3","03"==3,"part"!="03","part"=="part"]"#,
                "[1,1,1,1]",
            ),
            (
                "v=[3,5,7]; fold(v,[10,0],[acc[0]+x,acc[1]+acc[0]])",
                "[25,41]",
            ),
            ("t=[0,1,1,0]; fold(t,[10,30],set(acc,x,acc[x]-1))", "[8,28]"),
            (
                "n=3; k=map(range(n),if(i==2,-7,4)); [sum(k),min(k),max(k)]",
                "[1,-7,4]",
            ),
            ("[(-23)/5,(-23)%5,if(1,8,1/0),sum([])]", "[-4,-3,8,0]"),
            (
                "-170141183460469231731687303715884105728",
                "-170141183460469231731687303715884105728",
            ),
        ] {
            assert_eq!(json::stringify(&run(expr).unwrap()), want, "{expr}");
        }
    }

    #[test]
    fn unbound_data_explains_how_to_supply_a_source_on_each_call() {
        let expr = "max(foldmap(data,zeros(2),acc[i]+x[i]))";
        assert_eq!(run(expr), Err(MISSING_DATA.into()));
        assert_eq!(run("data"), Err(MISSING_DATA.into()));
        let bound = with_file(expr, "metrics.json", b"[[1,8],[6,2]]").unwrap();
        assert_eq!(bound.as_i64(), Some(10));
        assert_eq!(run("data=[4,5];sum(data)"), Err(MISSING_DATA.into()));
        assert_eq!(run("values=[4,5];sum(values)").unwrap().as_i64(), Some(9));
        assert_eq!(run("metadata"), Err(TYPE.into()));
        assert_eq!(trusted_hint(Some(MISSING_DATA)), Some(MISSING_DATA));
        assert_eq!(trusted_hint(Some(TYPE)), Some(TYPE));
    }

    #[test]
    fn foldmap_updates_each_vector_from_one_snapshot() {
        for (expr, expected) in [
            ("foldmap([1,2,4],zeros(4),if(i==0,x,acc[i-1]))", "[4,2,1,0]"),
            ("foldmap([[3,2],[5,4]],zeros(2),acc[i]+x[i])", "[8,6]"),
            ("foldmap([],range(3),1/0)", "[0,1,2]"),
            ("foldmap([0],[],1/0)", "[]"),
        ] {
            assert_eq!(json::stringify(&run(expr).unwrap()), expected);
        }
        assert!(run("foldmap([1],0,x)").is_err());
        assert!(run("foldmap(1,[0],x)").is_err());
        assert_eq!(
            run("foldmap(range(128),zeros(1024),1)"),
            Err(CELL_LIMIT.into())
        );
        assert!(run("foldmap(range(100),[0],acc)").is_err());
    }

    #[test]
    fn worksheet_extrema_and_zero_state_are_bounded() {
        assert_eq!(
            json::stringify(&run("[min(8,-1,7),max(-8,-5),max([1,4]),sum(zeros(0))]").unwrap()),
            "[-1,-5,4,0]"
        );
        assert_eq!(
            json::stringify(&run("fold([3,5,4],zeros(2),set(acc,i%2,max(acc[i%2],x)))").unwrap()),
            "[4,5]"
        );
        for bad in [
            "min()",
            "min([])",
            "max(1)",
            "max(1,[2])",
            "max(5,1/0)",
            "zeros(-1)",
            "zeros(2049)",
        ] {
            assert!(run(bad).is_err(), "{bad}");
        }
        assert_eq!(run("map(range(128),zeros(1024))"), Err(CELL_LIMIT.into()));
    }

    #[test]
    fn code_compute_bindings_comparisons_and_sequential_expressions() {
        for (expr, want) in [
            ("q=3; if(q=3,7,0)", "7"),
            ("q=3; [(q=2), q==3, q!=3, 5=5, q>=3, q<3]", "[0,1,0,1,1,0]"),
            ("v=[4,5,6]; map(v, if(x%2=0,x,0))", "[4,0,6]"),
            ("pair=[1,2]; pair[0]=1; pair[1]==2", "1"),
            ("2+5; n=13; n*2; n-1;", "12"),
            ("q=7; q=9; q", "9"),
        ] {
            assert_eq!(json::stringify(&run(expr).unwrap()), want, "{expr}");
        }
        assert_eq!(run("1/0; 7"), Err(MATH.into()));
        assert_eq!(run("map([6]; x)"), Err(SEPARATOR.into()));
    }

    #[test]
    fn worksheet_local_bindings_capture_outer_iterations_and_restore_scope() {
        let expr = "row=71; [sum(map([3,5],let(row,x,sum(map([2,4],row*x))))),row]";
        assert_eq!(json::stringify(&run(expr).unwrap()), "[48,71]");
        assert_eq!(run("let(q,4,let(q,7,q)+q)"), run("11"));
        assert_eq!(run("let(q,8,q); q"), Err(TYPE.into()));
        for expr in ["let(data,2,7)", "let(x,1,1)", "let(1,2,3)"] {
            assert_eq!(run(expr), Err(BINDING.into()));
        }
    }

    #[test]
    fn bounded_ranges_exclude_stop_and_keep_the_same_cell_limits() {
        assert_eq!(json::stringify(&run("range(1,4)").unwrap()), "[1,2,3]");
        assert_eq!(json::stringify(&run("range(4,4)").unwrap()), "[]");
        assert_eq!(run("sum(range(1,512))").unwrap().as_i64(), Some(130816));
        assert_eq!(run("len(range(0,2048))").unwrap().as_i64(), Some(2048));
        assert_eq!(run("map(range(128),range(1,1024))"), Err(CELL_LIMIT.into()));
        for expr in ["range(1,0)", "range(-1,4)", "range(0,2049)", "range(0,[])"] {
            assert_eq!(run(expr), Err(RANGE_BOUNDS.into()));
        }
        assert_eq!(trusted_hint(Some(RANGE_BOUNDS)), Some(RANGE_BOUNDS));
    }

    #[test]
    fn vector_recurrence_advises_one_cell_only_on_nested_map_overflow() {
        assert_eq!(
            run("foldmap([1],zeros(512),map(range(512),k,k))"),
            Err(VECTOR_LIMIT.into())
        );
        assert_eq!(
            json::stringify(&run("foldmap([1],zeros(2),map([3],k,k+i))").unwrap()),
            "[[3],[4]]"
        );
        assert_eq!(
            run("foldmap([1],zeros(1),map([1],k,k/0))"),
            Err(MATH.into())
        );
        assert_eq!(trusted_hint(Some(VECTOR_LIMIT)), Some(VECTOR_LIMIT));
    }

    #[test]
    fn named_map_preserves_outer_frame_and_restores_bindings() {
        for (expr, expected) in [
            ("map([2,4,3],sum(map([3,4],b,if(b==x,1,0))))", "[0,1,1]"),
            ("fold([3,5],1,sum(map([2],n,n+x+i+acc)))", "14"),
            ("b=9; [map([2],b,sum(map([3],b,b))+b),b]", "[[5],9]"),
            ("map([],item,1/0)", "[]"),
        ] {
            assert_eq!(json::stringify(&run(expr).unwrap()), expected);
        }
        assert_eq!(run("map([1],v,v);v"), Err(TYPE.into()));
        assert_eq!(
            run("map(range(512),v,sum(range(512)))"),
            Err(CELL_LIMIT.into())
        );
    }

    #[test]
    fn unbound_iteration_variables_get_a_fixed_hint_without_echoing_names() {
        for expr in [
            "fold(range(3),zeros(3),set(acc,row,acc[row]+1))",
            "foldmap([[1,2]],zeros(2),acc[i]+private_label[i])",
        ] {
            assert_eq!(run(expr), Err(UNBOUND_IN_LOOP.into()));
        }
        let good = run("fold(range(3),zeros(3),let(row,x,set(acc,row,acc[row]+1)))").unwrap();
        assert_eq!(json::stringify(&good), "[1,1,1]");
        assert_eq!(trusted_hint(Some(UNBOUND_IN_LOOP)), Some(UNBOUND_IN_LOOP));
        assert_eq!(trusted_hint(Some("Unbound variable private_label")), None);
    }

    #[test]
    fn calculation_retries_offer_bounded_hints() {
        for key in ["data", "x", "i", "acc", "0", "b+1"] {
            assert_eq!(run(&format!("map([],{key},0)")), Err(MAP_BINDING.into()));
        }
        assert_eq!(run("floor(-3/2)"), Err(FLOOR.into()));
        let args = json::parse(r#"{"expr":"SELECT 1","path":""}"#).unwrap();
        assert_eq!(arguments(&args), Err(EMPTY_PATH));
        for hint in [MAP_BINDING, FLOOR, EMPTY_PATH] {
            assert_eq!(trusted_hint(Some(hint)), Some(hint));
        }
    }

    #[test]
    fn worksheet_fold_updates_unique_state_without_copying_shared_lists() {
        let expr = "a=range(512); b=fold(a,a,set(acc,i,acc[i]+1)); [a[19],b[19],sum(b)]";
        assert_eq!(json::stringify(&run(expr).unwrap()), "[19,20,131328]");
        assert_eq!(
            run("a=[4,8]; b=fold([0],a,set(acc,x,acc)); [a,b]"),
            run("[[4,8],[[4,8],8]]")
        );
        assert_eq!(
            run("fold(range(40),[0],set(acc,0,acc))"),
            Err(DEPTH_LIMIT.into())
        );
        assert_eq!(run("fold([0],[],set(acc,i,7))"), Err(EMPTY_INDEX.into()));
    }

    #[test]
    fn code_compute_explicit_power_xor_and_bounded_numeric_diagnostics() {
        for (expr, want) in [
            (
                "[pow(0,0),pow(3,4),pow(-2,3),xor(7,3),xor(-1,4)]",
                "[1,81,-8,4,-5]",
            ),
            ("pow(-2,127)", "-170141183460469231731687303715884105728"),
        ] {
            assert_eq!(json::stringify(&run(expr).unwrap()), want);
        }
        for (expr, hint) in [
            ("9^4", CARET),
            ("9**4", POW),
            ("pow(9,128)", POW),
            ("pow(1,-1)", POW),
            ("pow(2,127)", MATH),
            ("range(-1)", RANGE),
            ("range(2049)", RANGE),
            ("[2][4]", "List index must satisfy 0 <= index < 1."),
            (
                "set([2,4,8],-1,0)",
                "List index must satisfy 0 <= index < 3.",
            ),
            ("[][0]", EMPTY_INDEX),
        ] {
            let error = run(expr).unwrap_err();
            assert_eq!(error.as_ref(), hint, "{expr}");
            assert_eq!(trusted_hint(Some(&error)), Some(hint));
        }
        for message in [
            "List index must satisfy 0 <= index < 0003.",
            "List index must satisfy 0 <= index < 2049.",
            "List index must satisfy 0 <= index < 3. extra",
        ] {
            assert_eq!(trusted_hint(Some(message)), None);
        }
    }

    #[test]
    fn code_compute_nested_numeric_results_share_all_output_limits_with_history() {
        let expr = "map([2,7], [x, x+1])";
        let value = run(expr).unwrap();
        assert_eq!(json::stringify(&value), "[[2,3],[7,8]]");
        let call = crate::stream_turn::ToolCall {
            index: 0,
            id: "calc".into(),
            name: "code_compute".into(),
            arguments: J::Object(vec![("expr".into(), J::String(expr.into()))]),
        };
        let receipt = |v| ok_response("calc", vec![("value".into(), v)]);
        assert!(validate_success(&call, &receipt(value)).is_ok());
        let forged = json::parse(r#"[[3,{"label":7}]]"#).unwrap();
        assert!(validate_success(&call, &receipt(forged)).is_err());

        let boundary = run("v=range(63); [v,v]").unwrap();
        assert!(validate_success(&call, &receipt(boundary)).is_ok());
        let too_wide = J::Array(vec![J::Array(vec![J::Array(vec![]); 64]); 2]);
        assert!(validate_success(&call, &receipt(too_wide)).is_err());
        for expr in [
            "v=range(64); [v,v]",
            "fold(range(24),[1],[acc,acc])",
            "map(range(100),170141183460469231731687303715884105727)",
        ] {
            assert_eq!(run(expr), Err(NUMBERS.into()), "{expr}");
        }
        let mut too_deep = J::Array(vec![]);
        for _ in 0..DEPTH {
            too_deep = J::Array(vec![too_deep]);
        }
        assert!(validate_success(&call, &receipt(too_deep)).is_err());
    }

    #[test]
    fn revised_record_query_filters_before_ranking_and_totals_only_survivors() {
        let data = b"sku,seq,at,state,units\nz,1,7,live,90\nb,2,2,live,-3\nb,2,4,live,5\na,2,3,void,6\na,1,4,live,11\nc,1,2,live,8\nc,3,8,void,4\nc,4,4,draft,0\n";
        let query = "WITH versions AS (
            SELECT sku, state, units, ROW_NUMBER() OVER (
                PARTITION BY sku ORDER BY seq DESC, at DESC
            ) AS rn FROM data WHERE at <= 4 AND state != 'draft'
        ) SELECT sku, units, SUM(units) OVER () FROM versions
          WHERE rn = 1 AND state != 'void' ORDER BY sku";
        assert_eq!(
            sql::query(query, Some(("ledger.csv", data)), &mut Budget::new()).unwrap(),
            json::parse(r#"[["b",5,13],["c",8,13]]"#).unwrap()
        );
    }

    #[test]
    fn oversized_sql_result_reports_the_bound_and_accepts_an_aggregate() {
        let csv = format!("qty\n{}", "1\n".repeat(129));
        let input = Some(("rows.csv", csv.as_bytes()));
        let hint = sql::query("SELECT qty FROM data", input, &mut Budget::new()).unwrap_err();
        assert_eq!(hint, sql::RESULT_SIZE);
        assert_eq!(trusted_hint(Some(hint)), Some(hint));
        assert!(sql::query("SELECT sum(qty) FROM data", input, &mut Budget::new()).is_ok());
    }

    #[test]
    fn json_sql_rejection_explains_how_to_retry_on_the_same_input() {
        let bytes = br#"{"items":[3,7]}"#;
        let hint = sql::query(
            "SELECT * FROM data",
            Some(("input.json", bytes)),
            &mut Budget::new(),
        )
        .unwrap_err();
        assert_eq!(trusted_hint(Some(hint)), Some(hint));
        assert!(hint.contains("sum(data.items)"));
        assert_eq!(
            with_file("sum(data.items)", "input.json", bytes).unwrap(),
            J::Number("10".into())
        );
    }

    #[test]
    fn literal_array_selection_is_anchored_and_uses_the_same_limits() {
        for text in [
            "[1,2]",
            "Plan [a,b]. Costs: [1,2]\n",
            "values = [1,2]",
            "Ввод\n [1,2]",
        ] {
            assert_eq!(
                with_file("sum(data)", "brief.txt", text.as_bytes()).unwrap(),
                J::Number("3".into())
            );
        }
        let text = br#"text: [{"n":7,"s":"[\\] \"x\""},{"n":5,"s":"]"}]"#;
        assert_eq!(
            with_file("sum(map(data,x.n))", "readme.md", text).unwrap(),
            J::Number("12".into())
        );
        for s in [
            "[1,2] extra",
            "row: [[1,2]",
            "[3] then: [oops]",
            "f(x)[1,2]",
            "x: [1,]",
        ] {
            assert_eq!(
                with_file("len(data)", "readme.md", s.as_bytes()),
                Err(input::TRAILING_ARRAY.into()),
                "{s}"
            );
        }
        assert_eq!(
            with_file("len(data)", "readme.rs", b"[5]"),
            Err(INPUT.into())
        );
        assert_eq!(
            with_file("len(data)", "big.txt", &vec![b'a'; SOURCE_BYTES + 1]),
            Err(SOURCE_SIZE.into())
        );
        assert_eq!(
            trusted_hint(Some(input::TRAILING_ARRAY)),
            Some(input::TRAILING_ARRAY)
        );
        assert_eq!(trusted_hint(Some("untrusted")), None);
    }

    #[test]
    fn code_compute_table_formats_and_inline_literals() {
        let csv = b"team,cost,qty\r\n\"R, D\",100,2\r\n\"R, D\",19,3\r\nops,890,1\r\n";
        let j = br#"{"rows":[{"team":"R, D","cost":100,"qty":2},{"team":"R, D","cost":19,"qty":3},{"team":"ops","cost":890,"qty":1}]}"#;
        let expr = r#"fold(data,0,acc+if(x.team=="R, D",x.cost*x.qty,0))"#;
        assert_eq!(
            with_file(expr, "cost.csv", csv).unwrap().as_u64(),
            Some(257)
        );
        assert_eq!(
            with_file(
                &expr.replace("fold(data,", "fold(data.rows,"),
                "cost.json",
                j
            )
            .unwrap()
            .as_u64(),
            Some(257)
        );
        assert_eq!(
            run("sum(map([[100,2],[19,3]], x[0]*x[1]))")
                .unwrap()
                .as_u64(),
            Some(257)
        );
        let tsv = b"label\tqty\r\n\"a\t\"\"b\"\"\n.\"\t37\r\n";
        assert_eq!(
            with_file("data[0].qty", "stock.tsv", tsv).unwrap().as_u64(),
            Some(37)
        );
        for bad in [
            "a,a\n1,2",
            "a,b\n1",
            "a\n\"unclosed",
            "a\n\"v\"after",
            "a\na\"b",
        ] {
            assert_eq!(
                with_file("len(data)", "stock.csv", bad.as_bytes()),
                Err(INPUT.into())
            );
        }
    }

    #[test]
    fn code_compute_limits_unsupported_operations_and_numeric_faults() {
        for expr in [
            "1/0",
            "170141183460469231731687303715884105727+1",
            "-(-170141183460469231731687303715884105728)",
        ] {
            assert_eq!(run(expr), Err(MATH.into()));
        }
        for (expr, hint) in [
            ("range(2049)", RANGE),
            ("fold(range(512),[],[acc])", DEPTH_LIMIT),
            ("map(range(512),sum(range(512)))", CELL_LIMIT),
        ] {
            assert_eq!(run(expr), Err(hint.into()), "{expr}");
        }
        assert_eq!(
            run(&format!("{}1{}", "(".repeat(40), ")".repeat(40))),
            Err(DEPTH_LIMIT.into())
        );
        for expr in ["eval(7)", "open(1)", "acc"] {
            assert_eq!(run(expr), Err(TYPE.into()));
        }
        assert_eq!(run("range(129)"), Err(NUMBERS.into()));
        assert_eq!(
            with_file("len(data)", "table.json", &vec![b' '; SOURCE_BYTES + 1]),
            Err(SOURCE_SIZE.into())
        );
        assert_eq!(
            with_file("data[0]+1", "table.json", b"[4.5]"),
            Err(TYPE.into())
        );
    }
}
