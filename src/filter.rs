//! Filters and cross-tabs of a form's results: a filter is a list of conditions on answers (all must hold), and a
//! cross-tab counts responses by the answer to two questions, each choice of a multi-select once. They narrow what the
//! owner reads; an anonymous form shows no group under Forms Settings' minimum (`analytics`).

use crate::analytics::number;
use crate::answers::display;
use crate::model::{Definition, Kind, Question};
use ferrum_kernel::{Error, Result};
use serde_json::{Map, Value, json};

/// Conditions a filter may have.
pub const MAX_CONDITIONS: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Eq,
    Ne,
    In,
    Gte,
    Lte,
    Answered,
}

/// One condition of a results filter: a question's answer, compared.
#[derive(Debug, Clone)]
pub struct Cond {
    key: String,
    op: Op,
    value: Value,
}

/// A filter as JSON text, `[{"key": "country", "op": "eq", "value": "IN"}, …]`, every condition holding; keys must be
/// questions of the form, or one of its `groups` (the hidden and group fields a response keeps). Field errors name
/// `filter`.
pub fn parse_filter(def: &Definition, groups: &[String], text: Option<&str>) -> Result<Vec<Cond>> {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else { return Ok(vec![]) };
    let bad = |m: String| Error::field("filter", m);
    let list: Vec<Value> = serde_json::from_str(text).map_err(|_| bad("a list of {\"key\", \"op\", \"value\"}".into()))?;
    if list.len() > MAX_CONDITIONS {
        return Err(bad(format!("at most {MAX_CONDITIONS} conditions")));
    }
    list.into_iter()
        .map(|c| {
            let key = c.get("key").and_then(Value::as_str).unwrap_or_default().to_string();
            if def.question(&key).is_none() && !groups.contains(&key) {
                return Err(bad(format!("'{key}' is not a question of this form")));
            }
            let op = match c.get("op").and_then(Value::as_str).unwrap_or("eq") {
                "eq" => Op::Eq,
                "ne" => Op::Ne,
                "in" => Op::In,
                "gte" => Op::Gte,
                "lte" => Op::Lte,
                "answered" => Op::Answered,
                other => return Err(bad(format!("'{other}' is not one of eq, ne, in, gte, lte, answered"))),
            };
            let value = c.get("value").cloned().unwrap_or(Value::Null);
            if op == Op::In && !value.is_array() {
                return Err(bad(format!("{key}: 'in' takes a list")));
            }
            Ok(Cond { key, op, value })
        })
        .collect()
}

/// The text or number of a value, for comparing answers with what a filter names.
fn as_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn order(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    match (number(a), number(b)) {
        (Some(x), Some(y)) => Some(x.cmp(&y)),
        // Dates, times and instants are ISO text: their order is the text's.
        _ => Some(as_text(a).cmp(&as_text(b))),
    }
}

/// Whether a response's answers meet every condition.
pub fn matches(conds: &[Cond], answers: &Map<String, Value>) -> bool {
    conds.iter().all(|c| {
        let a = answers.get(&c.key).filter(|v| !v.is_null());
        let one = |want: &Value| match a {
            Some(Value::Array(list)) => list.iter().any(|x| as_text(x) == as_text(want)),
            Some(v) => as_text(v) == as_text(want),
            None => false,
        };
        match c.op {
            Op::Answered => a.is_some(),
            Op::Eq => one(&c.value),
            Op::Ne => a.is_some() && !one(&c.value),
            Op::In => c.value.as_array().is_some_and(|l| l.iter().any(one)),
            Op::Gte => a.and_then(|v| order(v, &c.value)).is_some_and(|o| o.is_ge()),
            Op::Lte => a.and_then(|v| order(v, &c.value)).is_some_and(|o| o.is_le()),
        }
    })
}

/// The values an answer counts under in a cross-tab: each chosen option once, a single value as itself.
fn tally_keys(q: &Question, v: &Value) -> Vec<String> {
    match v {
        Value::Array(list) if q.kind == Kind::MultiSelect => list.iter().map(as_text).collect(),
        Value::Null => vec![],
        other => vec![display(q, other)],
    }
}

/// Counts of responses by the answer to `rows` (lines) and to `columns`: each multi-select choice counted once.
#[derive(Debug, Default)]
pub struct Crosstab {
    rows: Vec<String>,
    columns: Vec<String>,
    cells: std::collections::HashMap<(String, String), i64>,
}

impl Crosstab {
    pub fn add(&mut self, rq: &Question, cq: &Question, answers: &Map<String, Value>) {
        let (rs, cs) =
            (answers.get(&rq.key).map(|v| tally_keys(rq, v)).unwrap_or_default(), answers.get(&cq.key).map(|v| tally_keys(cq, v)).unwrap_or_default());
        for r in &rs {
            for c in &cs {
                *self.cells.entry((r.clone(), c.clone())).or_default() += 1;
                if !self.rows.contains(r) {
                    self.rows.push(r.clone());
                }
                if !self.columns.contains(c) {
                    self.columns.push(c.clone());
                }
            }
        }
    }

    /// Rows and columns in the questions' option order (others after, as met); a cell under `min` shown as null.
    pub fn json(&self, rq: &Question, cq: &Question, min: Option<i64>) -> Value {
        let ordered = |q: &Question, seen: &[String]| {
            let mut out: Vec<String> = q.options.iter().filter(|o| seen.contains(o)).cloned().collect();
            out.extend(seen.iter().filter(|s| !q.options.contains(s)).cloned());
            out
        };
        let (rows, columns) = (ordered(rq, &self.rows), ordered(cq, &self.columns));
        let cells: Vec<Vec<Value>> = rows
            .iter()
            .map(|r| {
                columns
                    .iter()
                    .map(|c| {
                        let n = self.cells.get(&(r.clone(), c.clone())).copied().unwrap_or(0);
                        if min.is_some_and(|m| n > 0 && n < m) { Value::Null } else { json!(n) }
                    })
                    .collect()
            })
            .collect();
        json!({"rows": rows, "columns": columns, "cells": cells})
    }
}
