//! Piping: a form's texts (labels, help, endings, the confirmation, the autoresponse) may show earlier answers with
//! `{{key}}`, the quiz score with `{{score}}` and a link's value with `{{hidden.key}}`. A pipe is replaced by the answer's
//! display text, never markup: the page inserts it as text, and mail escapes it after filling.

use crate::answers::display;
use crate::model::Definition;
use rust_decimal::Decimal;
use serde_json::{Map, Value};

/// Pipes one text may hold.
pub const MAX_PIPES: usize = 20;

/// The names a text pipes, in order (`key`, `score`, `hidden.key`).
pub fn names(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else { break };
        out.push(after[..close].trim());
        rest = &after[close + 2..];
    }
    out
}

/// What is wrong with a text's pipes, given the keys it may read and the form's hidden fields.
pub fn check(text: &str, readable: &[&str], hidden: &[String]) -> Result<(), String> {
    let names = names(text);
    if names.len() > MAX_PIPES {
        return Err(format!("at most {MAX_PIPES} answers can be shown in one text"));
    }
    for n in names {
        let ok = n == "score" || readable.contains(&n) || n.strip_prefix("hidden.").is_some_and(|h| hidden.iter().any(|k| k == h));
        if !ok {
            return Err(format!("{{{{{n}}}}} is not an earlier answer, a hidden field or the score"));
        }
    }
    Ok(())
}

/// `text` with each pipe replaced by its value's display text; an unanswered or unknown one by nothing.
pub fn fill(text: &str, def: &Definition, answers: &Map<String, Value>, hidden: &Map<String, Value>, score: Option<Decimal>) -> String {
    if !text.contains("{{") {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = after[..close].trim();
        let value = if name == "score" {
            score.map(|s| s.normalize().to_string()).unwrap_or_default()
        } else if let Some(h) = name.strip_prefix("hidden.") {
            hidden.get(h).and_then(Value::as_str).unwrap_or_default().to_string()
        } else {
            match (def.question(name), answers.get(name)) {
                (Some(q), Some(v)) => display(q, v),
                _ => String::new(),
            }
        };
        out.push_str(&value);
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    out
}
