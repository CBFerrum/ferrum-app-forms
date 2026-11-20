//! A form in several languages: the owner writes the form in its own language and gives the others' texts in
//! `translations` (`{lang: {title, description, confirmation_message, closed_message, questions: {key: {label,
//! help_text, options, matrix_rows}}}}`). A respondent's page asks for one of `languages`; what they send keeps the
//! base language's option values, so answers, results and records read alike whatever language was shown.

use crate::form::FormView;
use crate::model::{Kind, OPTION_MAX_CHARS, Question, text_list};
use ferrum_kernel::FieldError;
use serde_json::{Map, Value, json};

/// Other languages one form may have.
pub const MAX_LANGUAGES: usize = 10;

/// A language code as Forms takes it: `fr`, `pt-BR`, `zh-Hant` (letters, digits and hyphens, a letter first).
pub fn valid_code(code: &str) -> bool {
    let c = code.trim();
    !c.is_empty() && c.len() <= 20 && c.starts_with(|x: char| x.is_ascii_alphabetic()) && c.chars().all(|x| x.is_ascii_alphanumeric() || x == '-')
}

/// The other languages a form offers, as written (`fr, ar`), deduplicated.
pub fn languages(form: &FormView) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in form.text("languages").unwrap_or_default().split(',').map(str::trim).filter(|c| !c.is_empty()) {
        if !out.iter().any(|o| o.eq_ignore_ascii_case(c)) {
            out.push(c.to_string());
        }
    }
    out
}

/// One language's texts, if the form has them (the field holds an object, or its JSON text as the gate passes it).
fn texts(form: &FormView, lang: &str) -> Option<Map<String, Value>> {
    let all = match form.doc.get("translations")? {
        Value::Object(m) => m.clone(),
        Value::String(t) => serde_json::from_str::<Value>(t).ok()?.as_object()?.clone(),
        _ => return None,
    };
    all.iter().find(|(k, _)| k.eq_ignore_ascii_case(lang)).and_then(|(_, v)| v.as_object().cloned())
}

/// What is wrong with a form's languages: each code, and on a published form every text of each language (a label for
/// each question that has one, help where the base has help, as many options and rows as the base, single lines).
pub fn check(form: &FormView) -> Vec<FieldError> {
    let mut errors = Vec::new();
    let langs = languages(form);
    if langs.len() > MAX_LANGUAGES {
        errors.push(FieldError::new("languages", format!("at most {MAX_LANGUAGES} other languages")));
    }
    for l in &langs {
        if !valid_code(l) {
            errors.push(FieldError::new("languages", format!("'{l}' is not a language code like fr or pt-BR")));
        }
    }
    if form.status != "Published" {
        return errors;
    }
    for l in langs.iter().filter(|l| valid_code(l)) {
        let missing = |what: &str| FieldError::new("translations", format!("{l}: {what} is missing"));
        let Some(t) = texts(form, l) else {
            errors.push(missing("every text"));
            continue;
        };
        if t.get("title").and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) {
            errors.push(missing("the title"));
        }
        let qs = t.get("questions").and_then(Value::as_object);
        for q in &form.def.questions {
            if q.kind == Kind::PageBreak && q.label.is_empty() {
                continue;
            }
            let tq = qs.and_then(|m| m.get(&q.key)).and_then(Value::as_object);
            let has = |f: &str| tq.and_then(|m| m.get(f)).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
            if !q.label.is_empty() && !has("label") {
                errors.push(missing(&format!("the label of {}", q.key)));
            }
            if q.help_text.is_some() && !has("help_text") {
                errors.push(missing(&format!("the help of {}", q.key)));
            }
            for (field, base) in [("options", &q.options), ("matrix_rows", &q.rows)] {
                if base.is_empty() {
                    continue;
                }
                match text_list(tq.and_then(|m| m.get(field)), base.len()) {
                    Ok(list) if list.len() == base.len() => {}
                    Ok(_) => errors.push(missing(&format!(
                        "all {} of {} (one for each of the form's own)",
                        if field == "options" { "options" } else { "rows" },
                        q.key
                    ))),
                    Err(m) => errors.push(FieldError::new("translations", format!("{l}: {}: {m}", q.key))),
                }
            }
            for f in ["label", "help_text"] {
                if let Some(s) = tq.and_then(|m| m.get(f)).and_then(Value::as_str)
                    && (s.chars().count() > 2000 || (f == "label" && s.chars().any(char::is_control)))
                {
                    errors.push(FieldError::new("translations", format!("{l}: the {f} of {} is too long or not one line", q.key)));
                }
            }
        }
    }
    errors
}

/// The language to show: the one asked for when the form offers it (any case), else the form's own (`None`).
pub fn chosen(form: &FormView, asked: Option<&str>) -> Option<String> {
    let asked = asked?.trim();
    languages(form).into_iter().find(|l| l.eq_ignore_ascii_case(asked) || l.split('-').next().is_some_and(|p| p.eq_ignore_ascii_case(asked)))
}

/// A question as the page shows it in `lang`: labels and help in that language; options and matrix rows keep their
/// values (what is sent and kept) and gain labels to show.
pub fn question(form: &FormView, q: &Question, lang: Option<&str>) -> Value {
    let mut out = q.public();
    let t = lang.and_then(|l| texts(form, l)).and_then(|t| t.get("questions")?.get(&q.key)?.as_object().cloned());
    let Some(t) = t else { return out };
    for f in ["label", "help_text"] {
        if let Some(s) = t.get(f).and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            out[f] = json!(s);
        }
    }
    let shown = |f: &str, base: &[String]| {
        text_list(t.get(f), base.len()).ok().filter(|l| l.len() == base.len() && l.iter().all(|x| x.chars().count() <= OPTION_MAX_CHARS))
    };
    if let Some(l) = shown("options", &q.options) {
        out[if q.kind == Kind::Matrix { "column_labels" } else { "option_labels" }] = json!(l);
    }
    if let Some(l) = shown("matrix_rows", &q.rows) {
        out["row_labels"] = json!(l);
    }
    out
}

/// A form text (`title`, `description`, `confirmation_message`, `closed_message`) in `lang`, else the form's own.
pub fn text(form: &FormView, field: &str, lang: Option<&str>) -> Option<String> {
    lang.and_then(|l| texts(form, l))
        .and_then(|t| t.get(field).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).map(str::to_string))
        .or_else(|| form.text(field).map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn form(extra: Value) -> FormView {
        let mut doc = json!({"id": Uuid::now_v7().to_string(), "title": "Pizza", "slug": "p", "status": "Published", "access": "Public", "languages": "fr, FR, ar",
            "questions": [{"key": "size", "label": "Size", "question_type": "select", "options": ["Small", "Large"]}]});
        doc.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap());
        FormView::from_doc(doc.as_object().cloned().unwrap(), chrono_tz::UTC).unwrap()
    }

    #[test]
    fn a_language_is_chosen_only_from_the_forms_own() {
        let f = form(json!({}));
        assert_eq!(languages(&f), ["fr", "ar"], "once, in the order written");
        assert_eq!(chosen(&f, Some("FR")).as_deref(), Some("fr"));
        assert_eq!(chosen(&f, Some("de")), None);
        assert_eq!(chosen(&f, None), None);
        assert!(valid_code("pt-BR") && !valid_code("1fr") && !valid_code("f r") && !valid_code(""));
    }

    #[test]
    fn options_keep_their_values_and_gain_labels() {
        let f = form(json!({"translations": {"fr": {"title": "Pizza", "questions": {"size": {"label": "Taille", "options": ["Petite", "Grande"]}}}}}));
        let q = question(&f, &f.def.questions[0], Some("fr"));
        assert_eq!(
            (q["label"].clone(), q["option_labels"].clone(), q["options"].clone()),
            (json!("Taille"), json!(["Petite", "Grande"]), json!(["Small", "Large"]))
        );
        assert_eq!(question(&f, &f.def.questions[0], None)["label"], json!("Size"));
        assert_eq!(text(&f, "title", Some("fr")).as_deref(), Some("Pizza"));
    }

    #[test]
    fn a_published_form_needs_every_text_in_each_language() {
        let f = form(json!({"translations": {"fr": {"title": "Pizza", "questions": {"size": {"label": "Taille", "options": ["Petite"]}}}}}));
        let e: Vec<String> = check(&f).into_iter().map(|e| e.message).collect();
        assert!(e.iter().any(|m| m.starts_with("fr: all options of size")), "{e:?}");
        assert!(e.iter().any(|m| m.starts_with("ar: every text")), "{e:?}");
        let draft = form(json!({"status": "Draft"}));
        assert!(check(&draft).is_empty(), "a draft may be unfinished");
    }
}
