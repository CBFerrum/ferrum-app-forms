//! The Form document. Its whole definition is checked on every save — field-level errors on the
//! question, recipient and mapping rows — and its actions publish, close and duplicate it and
//! enter responses by hand (phone surveys, paper forms, AI agents).

use crate::answers::{self, zone};
use crate::mapping;
use crate::model::{Definition, Kind, valid_key};
use crate::{can_email, response};
use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use ferrum_domain::util::{b, elevated, id, rows, s};
use ferrum_kernel::{Action, Doc, DocHook, Error, FieldError, HookCtx, Result};
use regex::Regex;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::sync::LazyLock;
use uuid::Uuid;

static SLUG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9](?:[a-z0-9-]{0,78}[a-z0-9])?$").expect("slug pattern"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnePer {
    Email,
    User,
}

fn instant(doc: &Doc, k: &str) -> Option<DateTime<Utc>> {
    s(doc, k).and_then(|v| DateTime::parse_from_rfc3339(v).ok()).map(|d| d.with_timezone(&Utc))
}

/// A form as the response pipeline reads it.
#[derive(Debug, Clone)]
pub struct FormView {
    pub id: Uuid,
    pub doc: Doc,
    pub title: String,
    pub slug: String,
    pub status: String,
    pub owner: Option<String>,
    pub internal: bool,
    pub anonymous: bool,
    pub quiz: bool,
    pub opens_at: Option<DateTime<Utc>>,
    pub closes_at: Option<DateTime<Utc>>,
    pub response_limit: Option<i64>,
    pub one_per: Option<OnePer>,
    pub email_question: Option<String>,
    pub min_fill_seconds: i64,
    pub passing_score: Option<Decimal>,
    pub def: Definition,
    /// Problems of the stored definition (none unless the platform changed under it).
    pub def_errors: Vec<FieldError>,
}

impl FormView {
    pub fn from_doc(doc: Doc, tz: Tz) -> Result<FormView> {
        let id = id(&doc, "id").ok_or_else(|| Error::internal("form without id"))?;
        let quiz = s(&doc, "kind") == Some("Quiz");
        let (def, def_errors) = Definition::parse(&rows(&doc, "questions"), tz, quiz);
        Ok(FormView {
            id,
            title: s(&doc, "title").unwrap_or_default().to_string(),
            slug: s(&doc, "slug").unwrap_or_default().to_string(),
            status: s(&doc, "status").unwrap_or("Draft").to_string(),
            owner: s(&doc, "owner").map(str::to_lowercase),
            internal: s(&doc, "access") == Some("Internal"),
            anonymous: b(&doc, "anonymous"),
            quiz,
            opens_at: instant(&doc, "opens_at"),
            closes_at: instant(&doc, "closes_at"),
            response_limit: doc.get("response_limit").and_then(Value::as_i64),
            one_per: match s(&doc, "one_response_per") {
                Some("Email") => Some(OnePer::Email),
                Some("User") => Some(OnePer::User),
                _ => None,
            },
            email_question: s(&doc, "email_question").map(str::to_string),
            min_fill_seconds: doc.get("min_fill_seconds").and_then(Value::as_i64).unwrap_or(0).max(0),
            passing_score: s(&doc, "passing_score").and_then(|v| v.parse().ok()),
            def,
            def_errors,
            doc,
        })
    }

    pub fn text(&self, k: &str) -> Option<&str> {
        s(&self.doc, k)
    }

    /// The hidden fields a link may pass (`hidden_fields`, comma-separated keys).
    pub fn hidden_keys(&self) -> Vec<String> {
        hidden_keys(&self.doc)
    }

    /// The groups an anonymous survey's invitations may fill (`group_fields`, comma-separated keys).
    pub fn group_keys(&self) -> Vec<String> {
        s(&self.doc, "group_fields").unwrap_or_default().split(',').map(str::trim).filter(|k| !k.is_empty()).map(str::to_string).collect()
    }

    pub fn flag(&self, k: &str) -> bool {
        b(&self.doc, k)
    }

    /// Whether responses are accepted now (the response limit is checked when writing).
    pub fn accepting(&self, now: DateTime<Utc>) -> Result<()> {
        let closed = || Error::Conflict(self.text("closed_message").unwrap_or("This form is not accepting responses.").to_string());
        if self.status != "Published" {
            return Err(closed());
        }
        if let Some(t) = self.opens_at
            && now < t
        {
            return Err(Error::Conflict(format!("This form opens at {}.", t.to_rfc3339_opts(SecondsFormat::Secs, true))));
        }
        if self.closes_at.is_some_and(|t| now >= t) {
            return Err(closed());
        }
        Ok(())
    }

    /// The definition respondents get: questions with their rules, never quiz points, correct
    /// answers, owners, recipients or mappings.
    pub fn public(&self) -> Value {
        self.public_in(None)
    }

    /// The definition in `lang` (one of the form's `languages`; `None`: its own).
    pub fn public_in(&self, lang: Option<&str>) -> Value {
        json!({
            "slug": self.slug,
            "title": crate::lang::text(self, "title", lang).unwrap_or_else(|| self.title.clone()),
            "description": crate::lang::text(self, "description", lang),
            "language": lang,
            "languages": crate::lang::languages(self),
            "kind": self.text("kind").unwrap_or("Form"),
            "access": if self.internal { "Internal" } else { "Public" },
            "anonymous": self.anonymous,
            "allow_save": crate::site::saves(self),
            "closes_at": self.closes_at.map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true)),
            "theme": {"accent_color": self.text("accent_color"), "logo": self.text("logo")},
            "layout": if self.text("layout") == Some("One question at a time") { "single" } else { "pages" },
            "questions": self.def.questions.iter().map(|q| crate::lang::question(self, q, lang)).collect::<Vec<_>>(),
        })
    }
}

/// The hidden fields a form's links may pass.
pub fn hidden_keys(doc: &Doc) -> Vec<String> {
    s(doc, "hidden_fields").unwrap_or_default().split(',').map(str::trim).filter(|k| !k.is_empty()).map(str::to_string).collect()
}

/// Hidden values a link passed: only the form's hidden fields, as text of at most 500 characters.
pub fn hidden_values(keys: &[String], given: &serde_json::Map<String, Value>) -> serde_json::Map<String, Value> {
    keys.iter()
        .filter_map(|k| {
            let v = match given.get(k)? {
                Value::String(t) => t.trim().to_string(),
                Value::Number(n) => n.to_string(),
                _ => return None,
            };
            (!v.is_empty()).then(|| (k.clone(), json!(v.chars().filter(|c| !c.is_control()).take(500).collect::<String>())))
        })
        .collect()
}

/// Whether question `key` is shown to everyone: no condition of its own or on its page.
fn always_shown(def: &Definition, key: &str) -> bool {
    let mut page_conditional = false;
    for q in &def.questions {
        if q.kind == Kind::PageBreak {
            page_conditional = q.visible_if.is_some();
        }
        if q.key == key && q.kind.answerable() {
            return q.visible_if.is_none() && !page_conditional;
        }
    }
    false
}

/// Settings that must agree with each other and with the questions.
fn settings_errors(v: &FormView) -> Vec<FieldError> {
    let mut e = Vec::new();
    let mut err = |f: &str, m: &str| e.push(FieldError::new(f, m));
    if !SLUG.is_match(&v.slug) {
        err("slug", "use lower-case letters, digits and hyphens (at most 80), starting and ending with a letter or digit");
    }
    if let (Some(a), Some(c)) = (v.opens_at, v.closes_at)
        && a >= c
    {
        err("closes_at", "must be after the opening time");
    }
    if let Some(k) = &v.email_question {
        match v.def.question(k) {
            None => err("email_question", "is not a question of this form"),
            Some(q) if q.kind != Kind::Email => err("email_question", "must be an email question"),
            Some(q) if !q.required || !always_shown(&v.def, k) => err("email_question", "the email question must be required and always shown"),
            _ => {}
        }
        if v.anonymous {
            err("email_question", "anonymous forms keep no respondent email");
        }
    }
    match v.one_per {
        Some(OnePer::Email) if v.anonymous => err("one_response_per", "anonymous forms keep no email: limit them per user (Internal forms) or not at all"),
        Some(OnePer::Email) if !v.internal && v.email_question.is_none() => err("email_question", "choose the email question that identifies respondents"),
        Some(OnePer::User) if !v.internal => err("one_response_per", "only Internal forms know who responds: limit public forms per email"),
        _ => {}
    }
    if v.anonymous {
        if !v.hidden_keys().is_empty() {
            err("hidden_fields", "anonymous forms take no values from their links: each could single someone out");
        }
        for (i, q) in v.def.questions.iter().enumerate() {
            if q.allow_prefill {
                e.push(FieldError::new("allow_prefill", "anonymous forms take no answers from their links").in_row("questions", i));
            }
        }
    }
    // Drafts and edits keep what a person typed under a link only they hold: not on a form that keeps no person.
    if v.anonymous && v.flag("allow_save") {
        e.push(FieldError::new("allow_save", "anonymous forms keep no unfinished answers: a draft is tied to the link it was saved under"));
    }
    match v.text("allow_edit") {
        Some("Until Closed" | "For Days") if v.anonymous => {
            e.push(FieldError::new("allow_edit", "anonymous forms cannot be changed after sending: a response and its link would name each other"))
        }
        Some("Until Closed" | "For Days") if v.def.questions.iter().any(|q| q.kind == Kind::File) => {
            e.push(FieldError::new("allow_edit", "a form with a file question cannot be changed after sending: its files are kept as they were sent"))
        }
        Some("For Days") if v.doc.get("edit_days").and_then(Value::as_i64).is_none() => {
            e.push(FieldError::new("edit_days", "say how many days after sending a response may be changed"))
        }
        _ => {}
    }
    // A payment is for what was sent: nothing may change it after it was paid for.
    if v.def.payment().is_some() && matches!(v.text("allow_edit"), Some("Until Closed" | "For Days")) {
        e.push(FieldError::new("allow_edit", "a response with a payment cannot be changed after sending: what was paid for would change"));
    }
    // A signature is the respondent's: it needs their address, and nothing may change what they signed.
    if v.def.signature().is_some() {
        if v.anonymous {
            e.push(FieldError::new("anonymous", "a signature names the person who signs: not on an anonymous form"));
        }
        if v.email_question.is_none() {
            e.push(FieldError::new("email_question", "the signature is asked of the address in an email question: choose it"));
        }
        if matches!(v.text("allow_edit"), Some("Until Closed" | "For Days")) {
            e.push(FieldError::new("allow_edit", "a response with a signature cannot be changed after sending: what was signed would change"));
        }
    }
    let mut err = |f: &str, m: &str| e.push(FieldError::new(f, m));
    if v.flag("autoresponder") {
        if v.anonymous {
            err("autoresponder", "anonymous forms keep no address to answer");
        } else if v.email_question.is_none() {
            err("email_question", "the autoresponse goes to the answer of an email question: choose it");
        }
        if v.text("autoresponder_subject").is_none() {
            err("autoresponder_subject", "is required for the autoresponse");
        }
        if v.text("autoresponder_message").is_none() {
            err("autoresponder_message", "is required for the autoresponse");
        }
    }
    // Pipes read answers before the text (or any, for texts shown after sending) and the form's hidden fields.
    let hidden = v.hidden_keys();
    let all: Vec<&str> = v.def.answerable().map(|q| q.key.as_str()).collect();
    let mut before: Vec<&str> = Vec::new();
    for (i, q) in v.def.questions.iter().enumerate() {
        for (field, text) in [("label", Some(q.label.as_str())), ("help_text", q.help_text.as_deref())] {
            let readable: &[&str] = if q.kind == Kind::Ending { &all } else { &before };
            if let Some(Err(m)) = text.map(|t| crate::pipe::check(t, readable, &hidden)) {
                e.push(FieldError::new(field, m).in_row("questions", i));
            }
        }
        if q.kind.answerable() {
            before.push(&q.key);
        }
    }
    for field in ["confirmation_message", "autoresponder_subject", "autoresponder_message"] {
        if let Some(Err(m)) = v.text(field).map(|t| crate::pipe::check(t, &all, &hidden)) {
            e.push(FieldError::new(field, m));
        }
    }
    let mut err = |f: &str, m: &str| e.push(FieldError::new(f, m));
    if v.status == "Published" {
        if v.def.answerable().next().is_none() {
            err("questions", "add at least one question before publishing");
        }
        if v.quiz && !v.def.questions.iter().any(|q| q.correct.is_some()) {
            err("questions", "mark the correct answer of at least one question of the quiz");
        }
    }
    e
}

/// `My Survey 2026!` → `my-survey-2026`.
fn slugify(title: &str) -> String {
    let mut out = String::new();
    for c in title.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(60).collect();
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "form".into() } else { out }
}

/// `Your e-mail address` → `your_e_mail_address`, unique among `used`.
fn derive_key(label: &str, position: usize, used: &[String]) -> String {
    let mut base = String::new();
    for c in label.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.ends_with('_') && !base.is_empty() {
            base.push('_');
        }
    }
    let mut base: String = base.trim_matches('_').chars().take(34).collect();
    base = base.trim_end_matches('_').to_string();
    if base.is_empty() {
        base = format!("q{}", position + 1);
    } else if !base.starts_with(|c: char| c.is_ascii_lowercase()) {
        base = format!("q_{base}");
    }
    let mut key = base.clone();
    let mut n = 2;
    while used.contains(&key) {
        key = format!("{base}_{n}");
        n += 1;
    }
    key
}

async fn unique_slug(hc: &mut HookCtx<'_>, title: &str, me: Option<Uuid>) -> Result<String> {
    let base = slugify(title);
    for n in 1..=50 {
        let candidate = if n == 1 { base.clone() } else { format!("{base}-{n}") };
        let taken: bool = sqlx::query_scalar("select exists (select 1 from e_form where tenant_id = $1 and slug = $2 and id is distinct from $3)")
            .bind(hc.ctx.tenant)
            .bind(&candidate)
            .bind(me)
            .fetch_one(&mut **hc.tx)
            .await?;
        if !taken {
            return Ok(candidate);
        }
    }
    Ok(format!("{base}-{}", &Uuid::now_v7().simple().to_string()[20..]))
}

/// The address of a form's public page after the workspace, as Embedding records name pages.
fn page_of(slug: &str) -> String {
    format!("forms/f/{slug}")
}

/// The Embedding record of a page, if there is one.
async fn embedding_of(hc: &mut HookCtx<'_>, page: &str) -> Result<Option<Uuid>> {
    if hc.ctx.schema.entity("Embedding").is_none() {
        return Ok(None);
    }
    Ok(sqlx::query_scalar("select id from e_embedding where tenant_id = $1 and page = $2").bind(hc.ctx.tenant).bind(page).fetch_optional(&mut **hc.tx).await?)
}

/// Sets the sites that may show a form's page in a frame (S4's Embedding, which administrators keep): its own page only,
/// never one named by the caller; none deletes it. Written as the system, inside the action's transaction.
async fn allow_embedding(hc: &mut HookCtx<'_>, view: &FormView, params: &Value) -> Result<Value> {
    if view.status != "Published" {
        return Err(Error::invalid("publish the form before other sites may show it"));
    }
    if view.internal {
        return Err(Error::invalid("an Internal form is for your workspace's people: other sites cannot show it"));
    }
    if hc.ctx.schema.entity("Embedding").is_none() {
        return Err(Error::Unavailable("this workspace cannot let other sites show its pages".into()));
    }
    let typed = params.get("origins").and_then(Value::as_str).unwrap_or_default();
    let mut origins: Vec<String> = Vec::new();
    for line in typed.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some(o) = ferrum_meta::published::frame_origin(line) else {
            return Err(Error::field("origins", format!("'{line}' is not a site's address like https://www.example.com")));
        };
        if !origins.contains(&o) {
            origins.push(o);
        }
    }
    if origins.len() > 10 {
        return Err(Error::field("origins", "at most ten sites"));
    }
    let page = page_of(&view.slug);
    let sys = elevated(hc.ctx);
    match (embedding_of(hc, &page).await?, origins.is_empty()) {
        (Some(id), true) => hc.kernel.delete_tx(&sys, hc.tx, "Embedding", id, None).await?,
        (Some(id), false) => {
            let mut patch = Doc::new();
            patch.insert("origins".into(), json!(origins.join("\n")));
            hc.kernel.update_tx(&sys, hc.tx, "Embedding", id, patch, None).await?;
        }
        (None, true) => {}
        (None, false) => {
            let note: String = format!("Form: {}", view.title).chars().take(200).collect();
            let doc = json!({"page": page, "origins": origins.join("\n"), "note": note});
            hc.kernel.insert_tx(&sys, hc.tx, "Embedding", doc.as_object().cloned().unwrap_or_default()).await?;
        }
    }
    Ok(json!({"page": page, "origins": origins}))
}

pub struct FormHook;

#[async_trait]
impl DocHook for FormHook {
    fn name(&self) -> &'static str {
        "forms.form"
    }

    async fn before_validate(&self, hc: &mut HookCtx<'_>, doc: &mut Doc) -> Result<()> {
        let slug = s(doc, "slug").map(str::to_lowercase);
        let slug = match slug {
            Some(v) => v,
            None => unique_slug(hc, s(doc, "title").unwrap_or_default(), id(doc, "id")).await?,
        };
        doc.insert("slug".into(), json!(slug));
        if let Some(Value::Array(questions)) = doc.get_mut("questions") {
            let mut used: Vec<String> =
                questions.iter().filter_map(|r| r.get("key").and_then(Value::as_str)).map(str::trim).filter(|k| !k.is_empty()).map(str::to_string).collect();
            for (i, r) in questions.iter_mut().enumerate() {
                let Some(r) = r.as_object_mut() else { continue };
                let key = r.get("key").and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
                let key = if key.is_empty() {
                    let k = derive_key(r.get("label").and_then(Value::as_str).unwrap_or_default(), i, &used);
                    used.push(k.clone());
                    k
                } else {
                    key
                };
                r.insert("key".into(), json!(key));
                // Lists may be written one entry per line; they are stored as lists.
                for list in ["options", "matrix_rows"] {
                    if let Some(Value::String(t)) = r.get(list) {
                        let lines: Vec<Value> = t.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| json!(l)).collect();
                        r.insert(list.into(), Value::Array(lines));
                    }
                }
            }
        }
        Ok(())
    }

    async fn validate(&self, hc: &mut HookCtx<'_>, doc: &Doc) -> Result<()> {
        let view = FormView::from_doc(doc.clone(), zone(&hc.ctx.schema.timezone))?;
        let mut errors = view.def_errors.clone();
        errors.extend(settings_errors(&view));
        errors.extend(crate::lang::check(&view));
        if view.status == "Published" && view.def.payment().is_some() {
            match crate::payments::unavailable(hc.ctx, &view) {
                Some(why) => errors.push(FieldError::new("questions", why)),
                // Publishing, and every save of a published form, reads the account: a setup mistake is the owner's to see.
                None => {
                    let sys = crate::engine_of(hc.ctx);
                    if let Some(why) = crate::payments::account_problem(hc.kernel, &sys, hc.tx, &view).await? {
                        errors.push(FieldError::new("fpay_account", why));
                    }
                }
            }
        }
        if view.status == "Published" && view.def.signature().is_some() {
            errors.extend(crate::signature::unavailable(hc.kernel, hc.ctx).map(|why| FieldError::new("questions", why)));
        }
        for k in view.hidden_keys() {
            if !valid_key(&k) {
                errors.push(FieldError::new("hidden_fields", format!("'{k}' is not a key: a-z, 0-9 and _, starting with a letter")));
            } else if view.def.question(&k).is_some() {
                errors.push(FieldError::new("hidden_fields", format!("'{k}' is a question's key already")));
            }
        }
        for k in view.group_keys() {
            if !valid_key(&k) {
                errors.push(FieldError::new("group_fields", format!("'{k}' is not a key: a-z, 0-9 and _, starting with a letter")));
            } else if view.def.question(&k).is_some() || view.hidden_keys().contains(&k) {
                errors.push(FieldError::new("group_fields", format!("'{k}' is a question's or a hidden field's key already")));
            }
        }
        if let (Some(metric @ ("NPS" | "CSAT" | "CES")), key) = (view.text("survey_metric"), view.text("metric_question")) {
            match key.and_then(|k| view.def.question(k)) {
                None => errors.push(FieldError::new("metric_question", format!("choose the question the {metric} is read from"))),
                Some(q) if metric == "NPS" && q.kind != Kind::Nps => errors.push(FieldError::new("metric_question", "the NPS is read from an NPS question")),
                Some(q) if metric != "NPS" && q.kind != Kind::Rating => {
                    errors.push(FieldError::new("metric_question", "CSAT and CES are read from a rating question"))
                }
                _ => {}
            }
        }
        errors.extend(mapping::check(&hc.ctx.schema, &view.def, &view.hidden_keys(), s(doc, "target_entity"), &mapping::rows(doc)));
        if let Some(slug) = s(doc, "slug") {
            // The unique index decides under concurrency; this names the field for the editor.
            let taken: bool = sqlx::query_scalar("select exists (select 1 from e_form where tenant_id = $1 and slug = $2 and id is distinct from $3)")
                .bind(hc.ctx.tenant)
                .bind(slug)
                .bind(id(doc, "id"))
                .fetch_one(&mut **hc.tx)
                .await?;
            if taken {
                errors.push(FieldError::new("slug", "is the address of another form"));
            }
        }
        if let Some(rest) = s(doc, "logo").and_then(|l| l.strip_prefix("/files/")) {
            let public_image = match rest.strip_prefix("public/").and_then(|x| x.parse::<Uuid>().ok()) {
                Some(file) => {
                    sqlx::query_scalar::<_, bool>(
                        "select exists (select 1 from file_object where tenant_id = $1 and id = $2 and is_public and content_type like 'image/%')",
                    )
                    .bind(hc.ctx.tenant)
                    .bind(file)
                    .fetch_one(&mut **hc.tx)
                    .await?
                }
                None => false,
            };
            if !public_image {
                errors.push(FieldError::new("logo", "use a public image: upload it with public=true and set its /files/public/<id> address"));
            }
        }
        let recipients: Vec<String> = rows(doc, "notify_users").iter().map(|r| s(r, "email").unwrap_or_default().to_lowercase()).collect();
        if !recipients.is_empty() {
            let active: Vec<String> =
                sqlx::query_scalar("select lower(email::text) from app_user where tenant_id = $1 and lower(email::text) = any($2) and is_active")
                    .bind(hc.ctx.tenant)
                    .bind(&recipients)
                    .fetch_all(&mut **hc.tx)
                    .await?;
            for (i, e) in recipients.iter().enumerate() {
                if recipients[..i].contains(e) {
                    errors.push(FieldError::new("email", "is listed twice").in_row("notify_users", i));
                } else if !active.contains(e) {
                    errors.push(FieldError::new("email", "is not an active user of this workspace").in_row("notify_users", i));
                }
            }
        }
        if errors.is_empty() { Ok(()) } else { Err(Error::Validation(errors)) }
    }

    async fn after_save(&self, hc: &mut HookCtx<'_>, doc: &Doc, old: Option<&Doc>) -> Result<()> {
        let form = id(doc, "id").ok_or_else(|| Error::internal("form without id"))?;
        let tenant = hc.ctx.tenant;
        let target = s(doc, "target_entity");
        let mapping_changed = old.is_none_or(|o| s(o, "target_entity") != target || mapping::rows(o) != mapping::rows(doc));
        if let Some(t) = target
            && mapping_changed
            && !hc.ctx.is_system
        {
            // Records are created with the engine's rights: the owner may only map to what they may create.
            if hc.ctx.require(t, Action::Create).is_err() {
                return Err(Error::field("target_entity", format!("you are not permitted to create {t} records")));
            }
            if let Some(ent) = hc.ctx.schema.entity(t).cloned() {
                for (i, r) in mapping::rows(doc).iter().enumerate() {
                    if let Some(f) = ent.field(&r.field)
                        && !hc.ctx.perms.can_write_field(t, f)
                    {
                        return Err(Error::Validation(vec![
                            FieldError::new("target_field", format!("you are not permitted to write {}", f.label())).in_row("field_map", i),
                        ]));
                    }
                }
                for (to, rec) in mapping::fixed_links(&ent, &mapping::rows(doc)) {
                    if hc.ctx.schema.entity(&to).is_none() || hc.kernel.get_tx(hc.ctx, hc.tx, &to, rec, false).await.is_err() {
                        return Err(Error::field("field_map", format!("the {to} {rec} does not exist or you cannot see it")));
                    }
                }
            }
        }
        if b(doc, "autoresponder") && !old.is_some_and(|o| b(o, "autoresponder")) && !can_email(hc.kernel, hc.ctx) {
            return Err(Error::field("autoresponder", "set up outgoing mail for this server, or install the Mail app, to email respondents"));
        }
        let Some(old) = old else { return Ok(()) };
        // The sites allowed to frame the form follow it to its new address, and allow nothing at the old one.
        if let (Some(was), Some(now)) = (s(old, "slug"), s(doc, "slug"))
            && was != now
            && let Some(id) = embedding_of(hc, &page_of(was)).await?
        {
            let mut patch = Doc::new();
            patch.insert("page".into(), json!(page_of(now)));
            hc.kernel.update_tx(&elevated(hc.ctx), hc.tx, "Embedding", id, patch, None).await?;
        }
        if old.get("owner") != doc.get("owner")
            && let Some(owner) = s(doc, "owner")
        {
            let active: bool =
                sqlx::query_scalar("select exists (select 1 from app_user where tenant_id = $1 and lower(email::text) = lower($2) and is_active)")
                    .bind(tenant)
                    .bind(owner)
                    .fetch_one(&mut **hc.tx)
                    .await?;
            if !active {
                return Err(Error::field("owner", "is not an active user of this workspace"));
            }
        }
        if old.get("owner") != doc.get("owner") || old.get("title") != doc.get("title") {
            sqlx::query("update e_form_response set form_owner = $3, form_title = $4 where tenant_id = $1 and form = $2")
                .bind(tenant)
                .bind(form)
                .bind(s(doc, "owner").map(str::to_lowercase))
                .bind(s(doc, "title"))
                .execute(&mut **hc.tx)
                .await?;
        }
        // Answers stay valid: a question that has answers keeps its type.
        let old_types: Vec<(String, String)> = rows(old, "questions")
            .iter()
            .map(|r| (s(r, "key").unwrap_or_default().to_string(), s(r, "question_type").unwrap_or_default().to_string()))
            .collect();
        for (i, r) in rows(doc, "questions").iter().enumerate() {
            let key = s(r, "key").unwrap_or_default();
            let changed = old_types.iter().any(|(k, t)| k == key && Some(t.as_str()) != s(r, "question_type"));
            if changed && valid_key(key) {
                let answered: bool = sqlx::query_scalar("select exists (select 1 from e_form_response where tenant_id = $1 and form = $2 and answers ? $3)")
                    .bind(tenant)
                    .bind(form)
                    .bind(key)
                    .fetch_one(&mut **hc.tx)
                    .await?;
                if answered {
                    return Err(Error::Validation(vec![
                        FieldError::new("question_type", format!("'{key}' already has answers: add a new question instead of changing its type"))
                            .in_row("questions", i),
                    ]));
                }
            }
        }
        // Turning on "one response per ..." claims the respondents who already answered.
        let rule = s(doc, "one_response_per");
        if rule.is_some() && rule != s(old, "one_response_per") && !b(doc, "anonymous") {
            let (prefix, column) = if rule == Some("Email") { ("email:", "respondent_email") } else { ("user:", "respondent_user") };
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "insert into forms_claim (tenant_id, form_id, claim) \
                 select distinct $1, $2, $3 || lower({column}) from e_form_response \
                 where tenant_id = $1 and form = $2 and status <> 'Spam' and {column} is not null on conflict do nothing"
            )))
            .bind(tenant)
            .bind(form)
            .bind(prefix)
            .execute(&mut **hc.tx)
            .await?;
        }
        Ok(())
    }

    async fn before_delete(&self, hc: &mut HookCtx<'_>, doc: &Doc) -> Result<()> {
        let has_responses: bool = sqlx::query_scalar("select exists (select 1 from e_form_response where tenant_id = $1 and form = $2)")
            .bind(hc.ctx.tenant)
            .bind(id(doc, "id"))
            .fetch_one(&mut **hc.tx)
            .await?;
        if has_responses {
            return Err(Error::Conflict("this form has responses: close it instead, or delete its responses first".into()));
        }
        if let Some(slug) = s(doc, "slug")
            && let Some(id) = embedding_of(hc, &page_of(slug)).await?
        {
            hc.kernel.delete_tx(&elevated(hc.ctx), hc.tx, "Embedding", id, None).await?;
        }
        Ok(())
    }

    /// A collection action has no record: the operation that opens a form by its slug (`api.rs`).
    async fn collection(&self, hc: &mut HookCtx<'_>, name: &str, params: &Value) -> Result<Option<Value>> {
        Ok(match name {
            "open" => Some(crate::api::open(hc, params).await?),
            _ => None,
        })
    }

    async fn action(&self, hc: &mut HookCtx<'_>, name: &str, doc: &Doc, params: &Value) -> Result<Option<Value>> {
        let form = id(doc, "id").ok_or_else(|| Error::internal("form without id"))?;
        match name {
            "publish" | "close" => {
                let mut patch = Doc::new();
                if name == "publish" {
                    patch.insert("status".into(), json!("Published"));
                    patch.insert("published_at".into(), json!(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)));
                } else {
                    patch.insert("status".into(), json!("Closed"));
                }
                let saved = hc.kernel.update_tx(&elevated(hc.ctx), hc.tx, "Form", form, patch, None).await?;
                Ok(Some(json!({"status": saved.get("status"), "slug": saved.get("slug")})))
            }
            "duplicate" => {
                let ent = hc.kernel.entity(hc.ctx, "Form")?;
                let mut copy = ferrum_kernel::doc::copy_for_new(&ent, &hc.ctx.schema, doc);
                // The copy belongs to whoever makes it.
                copy.remove("owner");
                let title: String = format!("{} (copy)", s(doc, "title").unwrap_or("Form")).chars().take(200).collect();
                copy.insert("title".into(), json!(title));
                let created = hc.kernel.insert_tx(hc.ctx, hc.tx, "Form", copy).await?;
                Ok(Some(json!({"entity": "Form", "id": created.get("id"), "slug": created.get("slug")})))
            }
            "send_survey" => {
                let view = FormView::from_doc(doc.clone(), zone(&hc.ctx.schema.timezone))?;
                // Forms' key and the page's address are asked for beside the action's transaction (the vault and the
                // workspace's link host answer on connections of their own), as `prefill_link` does.
                let key = crate::keys::current(hc.kernel, hc.ctx.tenant, crate::keys::INVITATIONS).await?;
                let base = crate::site::page_link(hc.kernel, hc.ctx.tenant, &view.slug, "?i=").await?;
                Ok(Some(crate::invitation::send(hc.kernel, hc.ctx, hc.tx, &view, params, &base, &key).await?))
            }
            "results" => {
                let text = |k: &str| params.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
                let span = crate::analytics::Span::parse(text("from"), text("to"))?;
                let cross = match (text("rows"), text("columns")) {
                    (Some(r), Some(c)) => Some((r, c)),
                    (None, None) => None,
                    _ => return Err(Error::field("columns", "give both the rows and the columns of a cross-tab")),
                };
                Ok(Some(crate::analytics::summary(hc.kernel, hc.ctx, hc.tx, form, span, text("filter"), cross).await?))
            }
            "export" => {
                let text = |k: &str| params.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
                let xlsx = match text("format").unwrap_or("xlsx") {
                    "xlsx" => true,
                    "csv" => false,
                    _ => return Err(Error::field("format", "use xlsx or csv")),
                };
                let span = crate::analytics::Span::parse(text("from"), text("to"))?;
                let (bytes, rows, truncated) =
                    crate::analytics::export_file(hc.kernel, hc.ctx, hc.tx, form, span, text("status"), text("filter"), xlsx).await?;
                let (ext, content_type) = if xlsx { ("xlsx", crate::site::XLSX_TYPE) } else { ("csv", "text/csv; charset=utf-8") };
                let name = format!("{}-responses.{ext}", s(doc, "slug").unwrap_or("form"));
                // ponytail: the file is stored beside the action's transaction (the store takes a connection of its own);
                // one the action then rolls back leaves a file nothing names, as the platform's own documents do.
                let stored = hc.kernel.store_file(hc.ctx, Some(("Form", form)), &name, content_type, &bytes).await?;
                Ok(Some(json!({"file": stored.get("url"), "rows": rows, "truncated": truncated})))
            }
            "allow_embedding" => {
                let view = FormView::from_doc(doc.clone(), zone(&hc.ctx.schema.timezone))?;
                Ok(Some(allow_embedding(hc, &view, params).await?))
            }
            "prefill_link" => {
                let values: serde_json::Map<String, Value> = match params.get("values") {
                    Some(Value::Object(m)) => m.clone(),
                    Some(Value::String(t)) => serde_json::from_str(t).map_err(|_| Error::field("values", "a JSON object of keys and values"))?,
                    _ => return Err(Error::field("values", "a JSON object of keys and values")),
                };
                let view = FormView::from_doc(doc.clone(), zone(&hc.ctx.schema.timezone))?;
                if view.anonymous {
                    return Err(Error::invalid("an anonymous form takes no prefilled links: a link made for one person would single them out"));
                }
                let hidden_keys = view.hidden_keys();
                let mut p = crate::token::Prefill { expires: 0, answers: Default::default(), hidden: hidden_values(&hidden_keys, &values) };
                for (k, v) in &values {
                    match view.def.question(k) {
                        Some(q) => match answers::normalize(q, v, zone(&hc.ctx.schema.timezone)) {
                            Ok(Some((v, _))) => {
                                p.answers.insert(k.clone(), v);
                            }
                            Ok(None) => {}
                            Err(m) => return Err(Error::field("values", format!("{k}: {m}"))),
                        },
                        None if hidden_keys.contains(k) => {}
                        None => return Err(Error::field("values", format!("{k} is neither a question nor a hidden field of this form"))),
                    }
                }
                let days = params.get("days").and_then(Value::as_i64).unwrap_or(30).clamp(1, 365);
                p.expires = Utc::now().timestamp() + days * 86_400;
                // (In the action's transaction: the vault answers on a second connection.)
                let key = crate::keys::current(hc.kernel, hc.ctx.tenant, crate::keys::PREFILL).await?;
                let token = crate::token::prefill_token(key.bytes(), key.version(), form, &p);
                let slug = s(doc, "slug").unwrap_or_default();
                Ok(Some(json!({"prefill": token, "link": format!("f/{slug}?prefill={token}"), "expires_in_days": days})))
            }
            "record_response" => {
                let p = params.as_object().ok_or_else(|| Error::field("answers", "send {\"answers\": {question key: answer}}"))?;
                // An object, or (as the gate passes a declared text parameter) its JSON text.
                let answers: serde_json::Map<String, Value> = match p.get("answers") {
                    Some(Value::Object(m)) => m.clone(),
                    Some(Value::String(t)) => serde_json::from_str(t).map_err(|_| Error::field("answers", "a JSON object of question key → answer"))?,
                    _ => return Err(Error::field("answers", "send the answers as an object of question key → answer")),
                };
                let answers = &answers;
                let email = match p.get("respondent_email") {
                    None | Some(Value::Null) => None,
                    Some(v) => match answers::email(v) {
                        Ok(e) => e,
                        Err(m) => return Err(Error::field("respondent_email", m)),
                    },
                };
                let name = p.get("respondent_name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).map(|n| n.chars().take(200).collect());
                let view = FormView::from_doc(doc.clone(), zone(&hc.ctx.schema.timezone))?;
                let resp = response::enter(hc.kernel, hc.ctx, hc.tx, &view, answers, email, name).await?;
                Ok(Some(json!({"entity": "FormResponse", "id": resp.get("id"), "number": resp.get("number")})))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(v: Value) -> FormView {
        let mut doc = json!({"id": Uuid::now_v7().to_string(), "title": "T", "slug": "t", "status": "Draft", "access": "Public", "kind": "Form"});
        for (k, x) in v.as_object().unwrap() {
            doc[k] = x.clone();
        }
        FormView::from_doc(doc.as_object().unwrap().clone(), chrono_tz::UTC).unwrap()
    }

    fn fields(v: &FormView) -> Vec<String> {
        settings_errors(v).into_iter().map(|e| e.field).collect()
    }

    #[test]
    fn names_are_derived() {
        assert_eq!(slugify("  Customer Survey — 2026! "), "customer-survey-2026");
        assert_eq!(slugify("???"), "form");
        assert_eq!(derive_key("Your e-mail address", 0, &[]), "your_e_mail_address");
        assert_eq!(derive_key("2026 budget", 3, &[]), "q_2026_budget");
        assert_eq!(derive_key("", 3, &[]), "q4");
        assert_eq!(derive_key("Name", 0, &["name".into(), "name_2".into()]), "name_3");
    }

    #[test]
    fn settings_must_agree() {
        let email_q = json!([{"key": "mail", "label": "Mail", "question_type": "email", "required": true}]);
        assert!(fields(&view(json!({"questions": email_q, "one_response_per": "Email", "email_question": "mail"}))).is_empty());
        assert_eq!(fields(&view(json!({"questions": email_q, "one_response_per": "Email"}))), ["email_question"]);
        assert_eq!(fields(&view(json!({"one_response_per": "User"}))), ["one_response_per"], "public forms cannot limit per user");
        assert!(fields(&view(json!({"one_response_per": "User", "access": "Internal", "anonymous": true}))).is_empty(), "anonymous participation");
        assert_eq!(fields(&view(json!({"one_response_per": "Email", "access": "Internal", "anonymous": true}))), ["one_response_per"]);
        assert_eq!(fields(&view(json!({"questions": email_q, "email_question": "mail", "anonymous": true}))), ["email_question"]);
        let hidden = json!([{"key": "x", "label": "X", "question_type": "checkbox"}, {"key": "mail", "label": "Mail", "question_type": "email", "required": true, "visible_if": "answers.x"}]);
        assert_eq!(fields(&view(json!({"questions": hidden, "email_question": "mail"}))), ["email_question"]);
        assert_eq!(fields(&view(json!({"questions": email_q, "autoresponder": true}))), ["email_question", "autoresponder_subject", "autoresponder_message"]);
        assert_eq!(fields(&view(json!({"status": "Published"}))), ["questions"]);
        assert_eq!(fields(&view(json!({"slug": "Bad Slug"}))), ["slug"]);
        assert_eq!(fields(&view(json!({"opens_at": "2026-02-01T00:00:00Z", "closes_at": "2026-01-01T00:00:00Z"}))), ["closes_at"]);
        let quiz = json!([{"key": "a", "label": "A", "question_type": "short_text"}]);
        assert_eq!(fields(&view(json!({"status": "Published", "kind": "Quiz", "questions": quiz}))), ["questions"], "a quiz needs a correct answer");
    }

    #[test]
    fn the_public_definition_hides_grading() {
        let v = view(json!({"kind": "Quiz", "passing_score": "50", "questions": [
            {"key": "a", "label": "A", "question_type": "select", "options": ["x", "y"], "correct_answer": "x", "points": 2}
        ]}));
        let text = v.public().to_string();
        assert!(!text.contains("correct") && !text.contains("points") && !text.contains("passing"), "{text}");
    }

    #[test]
    fn the_public_definition_says_how_to_go_through_it() {
        assert_eq!(view(json!({})).public()["layout"], "pages", "forms made before the setting go page by page");
        assert_eq!(view(json!({"layout": "Pages"})).public()["layout"], "pages");
        assert_eq!(view(json!({"layout": "One question at a time"})).public()["layout"], "single");
    }

    #[test]
    fn availability_follows_status_and_window() {
        let now = Utc::now();
        let open = view(json!({"status": "Published"}));
        assert!(open.accepting(now).is_ok());
        let soon = view(json!({"status": "Published", "opens_at": (now + chrono::Duration::hours(1)).to_rfc3339()}));
        assert!(matches!(soon.accepting(now), Err(Error::Conflict(m)) if m.starts_with("This form opens at")));
        let over = view(json!({"status": "Published", "closes_at": (now - chrono::Duration::hours(1)).to_rfc3339(), "closed_message": "See you next year"}));
        assert!(matches!(over.accepting(now), Err(Error::Conflict(m)) if m == "See you next year"));
        assert!(view(json!({"status": "Closed"})).accepting(now).is_err());
    }
}
