//! Surveys other apps ask for. An app (Helpdesk when a ticket is solved, HR for an engagement cycle) calls the
//! `send_survey` operation of a published form through the gate: one invitation per event and person, a cooldown per
//! person, a signed link that opens the form once. When it is answered, the app hears of it by the `survey_answered`
//! event, which carries ids and a score, never an answer.
//!
//! An anonymous survey keeps nothing that ties an answer to an invitation: the response holds no invitation, no
//! subject, no person, only the groups (department, location) the invitation named; the invitation is never changed
//! when answered, and "has answered" is a claim in `forms_claim` that has no time and no response; reminders go to every
//! invitation of the form, so mail sent says nothing of who answered.

use crate::answers;
use crate::engine_of;
use crate::form::FormView;
use crate::keys;
use crate::token;
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use ferrum_domain::util::s;
use ferrum_kernel::messages::{self, Message, Recipient};
use ferrum_kernel::vault::Derived;
use ferrum_kernel::{Ctx, Doc, DocHook, Error, HookCtx, Kernel, Result, Tx};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// Group or hidden entries one invitation may name.
const MAX_ATTRIBUTES: usize = 10;

/// An invitation as a respondent's link finds it.
#[derive(Debug, Clone)]
pub struct Invite {
    pub id: Uuid,
    pub answered: bool,
    pub recipient_email: Option<String>,
    pub recipient_name: Option<String>,
    pub language: Option<String>,
    pub subject_entity: Option<String>,
    pub subject_id: Option<String>,
    pub event_key: String,
    /// The groups it names (department, location), as the sender gave them.
    pub attributes: Map<String, Value>,
    /// Answers to show filled (never on an anonymous form).
    pub prefill: Map<String, Value>,
}

fn gone() -> Error {
    Error::NotFound("this survey link has expired, or was withdrawn".into())
}

/// The invitation a link names, for `form`: signed by Forms, of this form, not cancelled, not past its time. One already
/// answered is returned too (the page says so; a second answer is refused where it is written).
pub async fn open(k: &Kernel, sys: &Ctx, form: &FormView, link: &str) -> Result<Invite> {
    let id = token::checked_invitation(k, sys.tenant, link).await?.ok_or_else(gone)?;
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    let doc = k.get_tx(sys, &mut tx, "FormInvitation", id, false).await.map_err(|_| gone())?;
    tx.commit().await?;
    if ferrum_domain::util::id(&doc, "form") != Some(form.id) {
        return Err(gone());
    }
    let status = s(&doc, "status").unwrap_or_default();
    let expires = s(&doc, "expires_at").and_then(|v| DateTime::parse_from_rfc3339(v).ok()).map(|d| d.with_timezone(&Utc));
    if !matches!(status, "Sent" | "Answered") || expires.is_some_and(|t| t <= Utc::now()) {
        return Err(gone());
    }
    let object = |k: &str| doc.get(k).and_then(Value::as_object).cloned().unwrap_or_default();
    let text = |k: &str| s(&doc, k).map(str::to_string);
    Ok(Invite {
        id,
        answered: status == "Answered",
        recipient_email: text("recipient_email"),
        recipient_name: text("recipient_name"),
        language: text("language"),
        subject_entity: text("subject_entity"),
        subject_id: text("subject_id"),
        event_key: text("event_key").unwrap_or_default(),
        attributes: object("attributes"),
        prefill: object("prefill"),
    })
}

/// The invitation a response was given through, for the event a change to it announces (none for a response that came
/// by no invitation, and none on an anonymous survey, which keeps none).
pub async fn of_response(k: &Kernel, sys: &Ctx, tx: &mut Tx, resp: &Doc) -> Result<Option<Invite>> {
    let Some(id) = ferrum_domain::util::id(resp, "invitation") else { return Ok(None) };
    let doc = match k.get_tx(sys, tx, "FormInvitation", id, false).await {
        Ok(d) => d,
        Err(Error::NotFound(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let text = |name: &str| s(&doc, name).map(str::to_string);
    Ok(Some(Invite {
        id,
        answered: true,
        recipient_email: None,
        recipient_name: None,
        language: None,
        subject_entity: text("subject_entity"),
        subject_id: text("subject_id"),
        event_key: text("event_key").unwrap_or_default(),
        attributes: Map::new(),
        prefill: Map::new(),
    }))
}

/// A JSON object given as an object or as its text (the gate passes a declared text parameter as text).
fn object(p: &Value, key: &str) -> Result<Map<String, Value>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        Some(Value::String(t)) if t.trim().is_empty() => Ok(Map::new()),
        Some(Value::String(t)) => match serde_json::from_str::<Value>(t) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(Error::field(key, "a JSON object")),
        },
        Some(_) => Err(Error::field(key, "a JSON object")),
    }
}

/// The groups a form's invitations may fill: its group fields and its hidden fields.
fn allowed_groups(form: &FormView) -> Vec<String> {
    let mut all = form.group_keys();
    all.extend(form.hidden_keys());
    all
}

/// What `send_survey` answered.
struct Answer {
    invitation: Option<Uuid>,
    status: &'static str,
    link: Option<String>,
}

impl Answer {
    fn json(&self) -> Value {
        json!({"invitation": self.invitation.map(|i| i.to_string()), "status": self.status, "link": self.link})
    }
}

/// Asks one person to answer a published form about one event, in the caller's transaction (`link_base` is the form's
/// page with `?i=`, made before it; `key` signs the link). At most one invitation per form, event and person: a second
/// call answers `Already`; a person asked within the form's cooldown, for any event, answers `Cooling`. The caller's
/// rights were checked by the gate (write on the form, or `uses`); the invitation is written as the engine.
pub async fn send(k: &Kernel, ctx: &Ctx, tx: &mut Tx, form: &FormView, p: &Value, link_base: &str, key: &Derived) -> Result<Value> {
    if form.status != "Published" {
        return Err(Error::invalid("the form is not published: nobody can answer it"));
    }
    let sys = engine_of(ctx);
    let get = |name: &str| p.get(name).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty());
    let user = match get("recipient_user") {
        Some(u) => Some(u.parse::<Uuid>().map_err(|_| Error::field("recipient_user", "must be the id of a person of this workspace"))?),
        None => None,
    };
    let email = match get("recipient_email") {
        Some(e) => answers::email(&json!(e)).map_err(|m| Error::field("recipient_email", m))?,
        None => None,
    };
    let recipient_key = match (user, &email) {
        (Some(u), _) => format!("user:{u}"),
        (None, Some(e)) => format!("email:{e}"),
        _ => return Err(Error::invalid("name who is asked: recipient_email or recipient_user")),
    };
    let event_key = get("event_key").ok_or_else(|| Error::field("event_key", "is required"))?;
    if event_key.chars().count() > 200 || event_key.chars().any(char::is_control) {
        return Err(Error::field("event_key", "is one line of at most 200 characters"));
    }
    let (subject_entity, subject_id) = match (get("subject_entity"), get("subject_id")) {
        (None, None) => (None, None),
        (Some(e), Some(i)) => {
            if ctx.schema.entity(e).is_none() {
                return Err(Error::field("subject_entity", "is not a kind of record in this workspace"));
            }
            let id = i.parse::<Uuid>().map_err(|_| Error::field("subject_id", "must be a record's id"))?;
            (Some(e.to_string()), Some(id.to_string()))
        }
        _ => return Err(Error::invalid("give both subject_entity and subject_id, or neither")),
    };
    let delivery = match get("delivery").unwrap_or("Email") {
        d @ ("Email" | "Link") => d,
        _ => return Err(Error::field("delivery", "use Email or Link")),
    };
    let language = crate::lang::chosen(form, get("language"));
    let now = Utc::now();
    let due = match get("send_at") {
        Some(t) => {
            Some(DateTime::parse_from_rfc3339(t).map_err(|_| Error::field("send_at", "a date and time such as 2026-11-21T09:00:00Z"))?.with_timezone(&Utc))
        }
        None => None,
    }
    .filter(|t| *t > now);
    let allowed = allowed_groups(form);
    let mut attributes = Map::new();
    let given = object(p, "attributes")?;
    if given.len() > MAX_ATTRIBUTES {
        return Err(Error::field("attributes", format!("at most {MAX_ATTRIBUTES} entries")));
    }
    for (name, v) in given {
        if !allowed.contains(&name) {
            return Err(Error::field("attributes", format!("'{name}' is not one of the form's group or hidden fields")));
        }
        let text = match v {
            Value::String(t) => t,
            Value::Number(n) => n.to_string(),
            _ => return Err(Error::field("attributes", format!("{name}: a short text"))),
        };
        if text.chars().count() > 100 || text.chars().any(char::is_control) {
            return Err(Error::field("attributes", format!("{name}: one line of at most 100 characters")));
        }
        attributes.insert(name, json!(text));
    }
    let mut prefill = Map::new();
    let tz = answers::zone(&ctx.schema.timezone);
    for (name, v) in object(p, "prefill")? {
        if form.anonymous {
            return Err(Error::field("prefill", "an anonymous survey takes no prefilled answers: they would name the person"));
        }
        let q = form
            .def
            .question(&name)
            .filter(|q| q.allow_prefill)
            .ok_or_else(|| Error::field("prefill", format!("'{name}' is not a question that takes a prefilled answer")))?;
        match answers::normalize(q, &v, tz) {
            Ok(Some((v, _))) => {
                prefill.insert(name, v);
            }
            Ok(None) => {}
            Err(m) => return Err(Error::field("prefill", format!("{name}: {m}"))),
        }
    }
    // One caller at a time for one person and form: the unique index decides which invitation, this lock decides the
    // cooldown's read.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("forms-invite:{}:{}:{recipient_key}", sys.tenant, form.id))
        .execute(&mut **tx)
        .await?;
    let found: Option<(Uuid, String)> =
        sqlx::query_as("select id, delivery from e_form_invitation where tenant_id = $1 and form = $2 and event_key = $3 and recipient_key = $4")
            .bind(sys.tenant)
            .bind(form.id)
            .bind(event_key)
            .bind(&recipient_key)
            .fetch_optional(&mut **tx)
            .await?;
    let link = |id: Uuid| format!("{link_base}{}", token::invitation_token(key.bytes(), key.version(), id));
    if let Some((id, existing)) = found {
        return Ok(Answer { invitation: Some(id), status: "Already", link: (existing == "Link").then(|| link(id)) }.json());
    }
    let cooldown = form.doc.get("survey_cooldown_days").and_then(Value::as_i64).unwrap_or(0).clamp(0, 3650);
    if cooldown > 0 {
        let recent: bool = sqlx::query_scalar(
            "select exists (select 1 from e_form_invitation where tenant_id = $1 and form = $2 and recipient_key = $3 \
             and created_at > now() - make_interval(days => $4::int) and status <> 'Cancelled')",
        )
        .bind(sys.tenant)
        .bind(form.id)
        .bind(&recipient_key)
        .bind(cooldown as i32)
        .fetch_one(&mut **tx)
        .await?;
        if recent {
            return Ok(Answer { invitation: None, status: "Cooling", link: None }.json());
        }
    }
    let id = Uuid::now_v7();
    let days = form.doc.get("invitation_days").and_then(Value::as_i64).unwrap_or(14).clamp(1, 365);
    let starts = due.unwrap_or(now);
    let status = if due.is_some() { "Scheduled" } else { "Sent" };
    let name: Option<String> = get("recipient_name").map(|n| n.chars().take(200).collect());
    let mut doc = Doc::new();
    for (field, v) in [
        ("id", json!(id.to_string())),
        ("form", json!(form.id.to_string())),
        ("form_title", json!(form.title)),
        ("form_owner", json!(form.owner)),
        ("event_key", json!(event_key)),
        ("recipient_key", json!(recipient_key)),
        ("recipient_email", json!(email)),
        ("recipient_name", json!(name)),
        ("recipient_user", json!(user.map(|u| u.to_string()))),
        ("language", json!(language)),
        ("subject_entity", json!(subject_entity)),
        ("subject_id", json!(subject_id)),
        ("delivery", json!(delivery)),
        // Made to go out now, it is Sending until its mail is queued below (the platform's rule for what sends: a state
        // between waiting and done, though nothing outside the transaction ever sees it).
        ("status", json!(if status == "Sent" { "Sending" } else { status })),
        ("send_at", json!(due.map(answers::instant_value))),
        ("sent_at", json!((due.is_none()).then(|| answers::instant_value(now)))),
        ("expires_at", json!(answers::instant_value(starts + Duration::days(days)))),
        ("attributes", if attributes.is_empty() { Value::Null } else { Value::Object(attributes) }),
        ("prefill", if prefill.is_empty() { Value::Null } else { Value::Object(prefill) }),
        ("reminders_sent", json!(0)),
    ] {
        doc.insert(field.into(), v);
    }
    k.insert_tx(&sys, tx, "FormInvitation", doc).await?;
    if status == "Sent" && delivery == "Email" {
        let to = recipient(user, email.as_deref(), language.as_deref());
        mail(k, &sys, tx, form, "forms.survey_invitation", to, link(id), starts + Duration::days(days)).await?;
    }
    if status == "Sent" {
        let mut v = Doc::new();
        v.insert("status".into(), json!("Sent"));
        k.set_values_tx(&sys, tx, "FormInvitation", id, v).await?;
    }
    Ok(Answer { invitation: Some(id), status, link: (delivery == "Link" && status == "Sent").then(|| link(id)) }.json())
}

fn recipient(user: Option<Uuid>, email: Option<&str>, language: Option<&str>) -> Recipient {
    let mut r = match (user, email) {
        (Some(u), _) => Recipient::user(u),
        (None, Some(e)) => Recipient::address(e),
        _ => Recipient::default(),
    };
    r.language = language.map(str::to_string);
    r
}

/// Sends the invitation or its reminder through the platform's message path (consent, opt-out, quiet hours and limits
/// are its). The link is a secret value: sealed while the message waits, and a placeholder in what is kept.
async fn mail(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, template: &str, to: Recipient, link: String, expires: DateTime<Utc>) -> Result<()> {
    let mut values = Map::new();
    values.insert("form_title".into(), json!(form.title));
    values.insert("link".into(), json!(link));
    values.insert("expires_on".into(), json!(expires.date_naive().to_string()));
    if template == "forms.survey_invitation" {
        values.insert("message".into(), json!(form.text("invitation_message").unwrap_or_default()));
    }
    let m = Message { template: template.into(), to: vec![to], values, secret: vec!["link".into()], ..Default::default() };
    messages::send(k, tx, sys, &m).await?;
    Ok(())
}

/// The score a form's metric question gave in `answers`: its number (NPS 0-10; CSAT and CES the question's scale).
pub fn metric(form: &FormView, answers: &Map<String, Value>) -> Option<Decimal> {
    if matches!(form.text("survey_metric"), None | Some("None")) {
        return None;
    }
    let key = form.text("metric_question")?;
    answers.get(key).and_then(Value::as_i64).map(Decimal::from)
}

/// The event a caller hears: the invitation was answered (or its answer changed: the revision says which).
pub async fn announce(tx: &mut Tx, tenant: Uuid, form: &FormView, invite: &Invite, response: Uuid, revision: i64, score: Option<Decimal>) -> Result<()> {
    let payload = json!({
        "form": form.id.to_string(), "invitation": invite.id.to_string(), "response": response.to_string(), "revision": revision,
        "subject_entity": invite.subject_entity, "subject_id": invite.subject_id, "event_key": invite.event_key,
        "metric": form.text("survey_metric").filter(|m| *m != "None"), "metric_score": score.map(|d| d.normalize().to_string()),
    });
    ferrum_kernel::outbox::enqueue(tx, tenant, "forms.survey_answered", Some("FormResponse"), Some(response), payload).await
}

// ───────────────────────────── cancel ─────────────────────────────

/// The `withdraw` action (not `cancel`: the platform keeps that name for the record operation) of an invitation.
pub struct InvitationHook;

#[async_trait]
impl DocHook for InvitationHook {
    async fn action(&self, hc: &mut HookCtx<'_>, name: &str, doc: &Doc, _params: &Value) -> Result<Option<Value>> {
        if name != "withdraw" {
            return Ok(None);
        }
        let id = ferrum_domain::util::id(doc, "id").ok_or_else(|| Error::internal("invitation without id"))?;
        // Under the row's lock, so an answer and a cancel at once are decided one by one: an answered one is not cancelled.
        let status: Option<String> = sqlx::query_scalar("select status from e_form_invitation where tenant_id = $1 and id = $2 for update")
            .bind(hc.ctx.tenant)
            .bind(id)
            .fetch_optional(&mut **hc.tx)
            .await?;
        if !matches!(status.as_deref(), Some("Scheduled" | "Sent")) {
            return Err(Error::invalid("only an invitation waiting to be sent, or sent and not answered, can be cancelled"));
        }
        let mut v = Doc::new();
        v.insert("status".into(), json!("Cancelled"));
        hc.kernel.set_values_tx(&engine_of(hc.ctx), hc.tx, "FormInvitation", id, v).await?;
        Ok(Some(json!({"status": "Cancelled"})))
    }
}

// ───────────────────────────── upkeep ─────────────────────────────

/// Invitations handled per round and step.
const BATCH: i64 = 100;

/// Sends the invitations whose time has come (each under its own row lock, so two replicas send one once). Returns how
/// many.
pub async fn send_scheduled(k: &Kernel, sys: &Ctx) -> Result<u64> {
    let key = keys::current(k, sys.tenant, keys::INVITATIONS).await?;
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    let due: Vec<Uuid> = sqlx::query_scalar(
        "select id from e_form_invitation where tenant_id = $1 and status = 'Scheduled' and send_at <= now() and expires_at > now() \
         order by send_at limit $2 for update skip locked",
    )
    .bind(sys.tenant)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    let mut sent = 0;
    for id in due {
        let doc = k.get_tx(sys, &mut tx, "FormInvitation", id, false).await?;
        let Some(form_id) = ferrum_domain::util::id(&doc, "form") else { continue };
        let form = FormView::from_doc(k.get_tx(sys, &mut tx, "Form", form_id, false).await?, answers::zone(&sys.schema.timezone))?;
        // Sending while its mail is queued, Sent when it is (one transaction: nothing outside sees Sending).
        let mut v = Doc::new();
        v.insert("status".into(), json!("Sending"));
        v.insert("sent_at".into(), json!(answers::instant_value(Utc::now())));
        k.set_values_tx(sys, &mut tx, "FormInvitation", id, v).await?;
        if s(&doc, "delivery") == Some("Email") && form.status == "Published" {
            let base = crate::site::page_link(k, sys.tenant, &form.slug, "?i=").await?;
            let link = format!("{base}{}", token::invitation_token(key.bytes(), key.version(), id));
            let user = s(&doc, "recipient_user").and_then(|u| u.parse().ok());
            let expires = s(&doc, "expires_at").and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or_else(Utc::now);
            let to = recipient(user, s(&doc, "recipient_email"), s(&doc, "language"));
            mail(k, sys, &mut tx, &form, "forms.survey_invitation", to, link, expires).await?;
        }
        let mut v = Doc::new();
        v.insert("status".into(), json!("Sent"));
        k.set_values_tx(sys, &mut tx, "FormInvitation", id, v).await?;
        sent += 1;
    }
    tx.commit().await?;
    Ok(sent)
}

/// Marks the invitations past their time. An anonymous survey's are marked whether answered or not (it never knew).
pub async fn expire(k: &Kernel, sys: &Ctx) -> Result<u64> {
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    let late: Vec<Uuid> = sqlx::query_scalar(
        "select id from e_form_invitation where tenant_id = $1 and status in ('Scheduled', 'Sent') and expires_at <= now() \
         order by expires_at limit $2 for update skip locked",
    )
    .bind(sys.tenant)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    for id in &late {
        let mut v = Doc::new();
        v.insert("status".into(), json!("Expired"));
        k.set_values_tx(sys, &mut tx, "FormInvitation", *id, v).await?;
    }
    tx.commit().await?;
    Ok(late.len() as u64)
}

/// One reminder, at half an invitation's life, to those who have not answered: on a survey that names its people, to
/// invitations not Answered; on an anonymous one, to every invitation of the form (so mail sent says nothing of who
/// answered), worded for all ("if you have answered already, thank you").
pub async fn remind(k: &Kernel, sys: &Ctx) -> Result<u64> {
    let key = keys::current(k, sys.tenant, keys::INVITATIONS).await?;
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    let due: Vec<Uuid> = sqlx::query_scalar(
        "select id from e_form_invitation where tenant_id = $1 and status = 'Sent' and delivery = 'Email' and reminders_sent = 0 \
         and sent_at is not null and expires_at > now() and sent_at + (expires_at - sent_at) / 2 <= now() \
         order by sent_at limit $2 for update skip locked",
    )
    .bind(sys.tenant)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    for id in &due {
        let doc = k.get_tx(sys, &mut tx, "FormInvitation", *id, false).await?;
        let Some(form_id) = ferrum_domain::util::id(&doc, "form") else { continue };
        let form = FormView::from_doc(k.get_tx(sys, &mut tx, "Form", form_id, false).await?, answers::zone(&sys.schema.timezone))?;
        let mut v = Doc::new();
        v.insert("reminders_sent".into(), json!(1));
        k.set_values_tx(sys, &mut tx, "FormInvitation", *id, v).await?;
        if form.status == "Published" {
            let base = crate::site::page_link(k, sys.tenant, &form.slug, "?i=").await?;
            let link = format!("{base}{}", token::invitation_token(key.bytes(), key.version(), *id));
            let user = s(&doc, "recipient_user").and_then(|u| u.parse().ok());
            let expires = s(&doc, "expires_at").and_then(|t| DateTime::parse_from_rfc3339(t).ok()).map(|d| d.with_timezone(&Utc)).unwrap_or_else(Utc::now);
            let to = recipient(user, s(&doc, "recipient_email"), s(&doc, "language"));
            mail(k, sys, &mut tx, &form, "forms.survey_reminder", to, link, expires).await?;
        }
    }
    tx.commit().await?;
    Ok(due.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(extra: Value) -> FormView {
        let mut doc = json!({"id": Uuid::now_v7().to_string(), "title": "T", "slug": "t", "status": "Published", "access": "Public"});
        doc.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap());
        FormView::from_doc(doc.as_object().cloned().unwrap(), chrono_tz::UTC).unwrap()
    }

    #[test]
    fn the_metric_is_the_number_of_its_question() {
        let f = form(json!({"survey_metric": "NPS", "metric_question": "nps"}));
        let answers = json!({"nps": 9}).as_object().cloned().unwrap();
        assert_eq!(metric(&f, &answers), Some(Decimal::from(9)));
        assert_eq!(metric(&form(json!({})), &answers), None, "a form with no metric gives none");
        assert_eq!(metric(&f, &Map::new()), None);
    }

    #[test]
    fn a_recipient_is_a_person_or_an_address() {
        let u = Uuid::now_v7();
        assert_eq!(recipient(Some(u), Some("a@b.test"), Some("fr")).user, Some(u));
        assert_eq!(recipient(None, Some("A@B.test"), None).email.as_deref(), Some("a@b.test"));
    }

    #[test]
    fn objects_come_as_objects_or_text() {
        let p = json!({"a": {"x": 1}, "b": "{\"y\": 2}", "c": "", "d": "[1]"});
        assert_eq!(object(&p, "a").unwrap().len(), 1);
        assert_eq!(object(&p, "b").unwrap()["y"], json!(2));
        assert!(object(&p, "c").unwrap().is_empty() && object(&p, "none").unwrap().is_empty());
        assert!(object(&p, "d").is_err());
    }
}
