//! Responses. Every response goes through one pipeline — public link, signed-in user or manual
//! entry: answers checked against the definition, spam kept apart, duplicates and limits decided
//! under concurrency, files stored, the response written by the engine. After commit the follow-up
//! (the record created from it, notifications, the autoresponse) runs once from the outbox.

use crate::answers::{self, Submission, Upload, display, evaluate, grade, instant_value, zone};
use crate::form::{FormView, OnePer};
use crate::invitation::Invite;
use crate::keys;
use crate::mapping;
use crate::token::{self, Session};
use crate::{can_email, engine, engine_of, mail_installed};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use ferrum_domain::util::{elevated, id, rows, s};
use ferrum_kernel::outbox::Event;
use ferrum_kernel::value::decimal_value;
use ferrum_kernel::vault::Derived;
use ferrum_kernel::{Ctx, Doc, DocHook, Error, EventSink, HookCtx, Kernel, Result, Tx, notify, with_retry};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// Spam kept per form and day for review; beyond it bots' submissions are dropped unseen.
pub const SPAM_PER_DAY: i64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Public,
    SignedIn,
    Manual,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Public => "Public Link",
            Source::SignedIn => "Signed In",
            Source::Manual => "Manual Entry",
        }
    }
}

/// Who responds, as far as known (kept with the response unless the form is anonymous).
#[derive(Debug, Clone, Default)]
pub struct Respondent {
    pub user: Option<Uuid>,
    pub email: Option<String>,
    pub name: Option<String>,
}

pub struct Incoming<'a> {
    pub source: Source,
    pub answers: &'a Map<String, Value>,
    pub respondent: Respondent,
    pub session: Option<Session>,
    pub honeypot: bool,
    pub client_ip: Option<&'a str>,
    /// The form's hidden fields as the link passed them (already filtered to the form's keys).
    pub hidden: Map<String, Value>,
    /// The hidden keys whose values came from a signed prefill link: only these fill more than a plain text field.
    pub signed: Vec<String>,
    /// The key of the senders' address hashes (`keys::HASHES`), where there is an address to hash.
    pub hashes: Option<&'a [u8]>,
    /// The resume token of the draft these answers finish: it is deleted with the response, in one transaction.
    pub draft: Option<&'a str>,
    /// The language the form was shown in, when it offers it (`lang::chosen`).
    pub language: Option<&'a str>,
    /// The survey invitation these answers come through (its link was checked).
    pub invitation: Option<&'a Invite>,
}

/// A checked response, ready to write.
struct Prepared {
    doc: Doc,
    uploads: Vec<Upload>,
    claim: Option<String>,
    /// An anonymous form's session: a replay is told apart by a claim on it, never by a value on the response.
    session_claim: Option<String>,
    spam: bool,
    draft: Option<String>,
    /// The invitation: answered once, by a claim made in the response's transaction.
    invite: Option<Invite>,
    /// An anonymous survey's groups the invitation named: kept apart from the response (`forms_group`), never on it.
    groups: Vec<(String, String)>,
    /// The document a signature question has Sign ask the respondent to sign (made before the transaction).
    signature: Option<crate::signature::Document>,
    /// What a payment question asks the respondent to pay (worked out on the server).
    payment: Option<Decimal>,
}

enum Written {
    Saved(Doc),
    /// A repeat of a response already written; `None` for an anonymous form's, which nothing on the response names.
    Replay(Option<Doc>),
    DroppedSpam,
}

/// What a response keeps of when it was sent: the instant, or for an anonymous form only the day (its local midnight),
/// so that the time cannot be matched with when someone was seen answering.
fn sent_at(form: &FormView, now: DateTime<Utc>, tz: Tz) -> DateTime<Utc> {
    if form.anonymous { crate::analytics::local_midnight(now.with_timezone(&tz).date_naive(), tz) } else { now }
}

fn prepare(form: &FormView, inc: &Incoming<'_>, sub: Submission, now: DateTime<Utc>, tz: Tz) -> Result<Prepared> {
    let answer_email = form.email_question.as_ref().and_then(|k| sub.answers.get(k)).and_then(Value::as_str).map(str::to_lowercase);
    // A survey that names its people knows who it asked; an anonymous one keeps nothing of its invitations but their groups.
    let invited = inc.invitation.filter(|_| !form.anonymous);
    let email = inc
        .respondent
        .email
        .clone()
        .map(|e| e.to_lowercase())
        .or(answer_email)
        .or_else(|| invited.and_then(|i| i.recipient_email.as_ref()).map(|e| e.to_lowercase()));
    let metric = crate::invitation::metric(form, &sub.answers);
    let spam_reason = match (inc.source, inc.session) {
        (Source::Manual, _) => None,
        _ if inc.honeypot => Some("the hidden honeypot field was filled"),
        (_, Some(sess)) if form.min_fill_seconds > 0 && now.timestamp() - sess.issued < form.min_fill_seconds => {
            Some("sent faster than a person fills the form")
        }
        _ => None,
    };
    let spam = spam_reason.is_some();
    let claim = match form.one_per {
        _ if spam => None,
        Some(OnePer::Email) => match &email {
            Some(e) => Some(format!("email:{e}")),
            None if inc.source == Source::Manual => None,
            None => return Err(Error::field(form.email_question.as_deref().unwrap_or("respondent_email"), "is required")),
        },
        Some(OnePer::User) => match inc.respondent.user {
            Some(u) => Some(format!("user:{u}")),
            None if inc.source == Source::Manual => None,
            None => return Err(Error::Unauthorized("sign in to respond to this form".into())),
        },
        None => None,
    };
    let keep = !form.anonymous;
    let g = form.quiz.then(|| grade(&form.def, &sub, form.passing_score));
    let ending = sub.ending.clone();
    let mut doc = json!({
        "form": form.id.to_string(),
        "form_title": form.title,
        "form_owner": form.owner,
        "status": if spam { "Spam" } else { "New" },
        "source": inc.source.label(),
        "submitted_at": instant_value(sent_at(form, now, tz)),
        "respondent_email": if keep { email } else { None },
        "respondent_name": if keep { inc.respondent.name.clone().or_else(|| invited.and_then(|i| i.recipient_name.clone())) } else { None },
        "respondent_user": if keep { inc.respondent.user.map(|u| u.to_string()) } else { None },
        "answers": Value::Object(sub.answers),
        // An anonymous form keeps no link values, no time taken and no session: each could single someone out.
        "hidden": kept_hidden(form, inc),
        "invitation": invited.map(|i| i.id.to_string()),
        "subject_entity": invited.and_then(|i| i.subject_entity.clone()),
        "subject_id": invited.and_then(|i| i.subject_id.clone()),
        "metric_score": metric.map(decimal_value),
        "signed_hidden": if inc.signed.is_empty() || !keep { Value::Null } else { json!(inc.signed) },
        "completion_seconds": inc.session.filter(|_| keep).map(|sess| (now.timestamp() - sess.issued).max(0)),
        "ip_hash": inc.client_ip.filter(|_| keep).zip(inc.hashes).map(|(ip, key)| token::ip_hash(key, ip)),
        "spam_reason": spam_reason,
        "ending": ending,
        // A form's language says nothing a person's address does not: it is kept like the rest, never on an anonymous form.
        "language": inc.language.filter(|_| keep),
        "session": inc.session.filter(|_| keep).map(|sess| sess.id()),
    });
    if let Some(g) = g {
        doc["score"] = decimal_value(g.score);
        doc["max_score"] = decimal_value(g.max);
        doc["quiz_result"] = json!(g.passed.map(|p| if p { "Passed" } else { "Failed" }));
        doc["quiz_detail"] = json!(
            g.items
                .iter()
                .map(|i| json!({"key": i.key, "points": decimal_value(i.points), "earned": decimal_value(i.earned), "correct": i.correct}))
                .collect::<Vec<_>>()
        );
    }
    let doc = doc.as_object().cloned().ok_or_else(|| Error::internal("response is not an object"))?;
    let session_claim = inc.session.filter(|_| !keep).map(|sess| format!("session:{}", sess.id()));
    Ok(Prepared {
        doc,
        uploads: sub.uploads,
        claim,
        session_claim,
        spam,
        draft: inc.draft.filter(|_| !spam).map(str::to_string),
        invite: inc.invitation.filter(|_| !spam).cloned(),
        groups: groups_of(form, inc),
        signature: None,
        payment: None,
    })
}

/// The hidden values a response keeps: a link's and the groups an invitation named (a survey's department or location).
/// An anonymous form keeps none on the response at all: its groups go to `forms_group` (see [`groups_of`]).
fn kept_hidden(form: &FormView, inc: &Incoming<'_>) -> Value {
    if form.anonymous {
        return Value::Null;
    }
    let mut kept = inc.hidden.clone();
    if let Some(i) = inc.invitation {
        let mut allowed = form.group_keys();
        allowed.extend(form.hidden_keys());
        for (k, v) in &i.attributes {
            if allowed.contains(k) {
                kept.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    if kept.is_empty() { Value::Null } else { Value::Object(kept) }
}

/// The groups an anonymous survey's invitation named, among the form's group fields: they are kept beside the response,
/// read only as dimensions of counts where cells under the minimum are withheld, and shown with no single response.
fn groups_of(form: &FormView, inc: &Incoming<'_>) -> Vec<(String, String)> {
    let allowed = form.group_keys();
    match inc.invitation.filter(|_| form.anonymous) {
        Some(i) => i.attributes.iter().filter(|(k, _)| allowed.contains(k)).filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect(),
        None => Vec::new(),
    }
}

/// The response of a form session, if one was already written.
async fn by_session(tx: &mut Tx, tenant: Uuid, form: Uuid, session: &str) -> Result<Option<Uuid>> {
    Ok(sqlx::query_scalar("select id from e_form_response where tenant_id = $1 and form = $2 and session = $3")
        .bind(tenant)
        .bind(form)
        .bind(session)
        .fetch_optional(&mut **tx)
        .await?)
}

async fn counted(tx: &mut Tx, tenant: Uuid, form: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar("select count(*) from e_form_response where tenant_id = $1 and form = $2 and status <> 'Spam' and coalesce(payment_status, '') not in ('Failed', 'Expired')")
        .bind(tenant)
        .bind(form)
        .fetch_one(&mut **tx)
        .await?)
}

fn limit_reached(form: &FormView) -> Error {
    Error::Conflict(form.text("closed_message").unwrap_or("This form has reached its response limit.").to_string())
}

fn already() -> Error {
    Error::Conflict("A response was already received from you for this form.".into())
}

/// Cheap checks before files are stored (decided for good when writing).
async fn precheck(k: &Kernel, tenant: Uuid, form: &FormView, p: &Prepared) -> Result<()> {
    if p.spam || (p.claim.is_none() && form.response_limit.is_none()) {
        return Ok(());
    }
    let mut tx = k.db.tenant_tx(tenant).await?;
    if let Some(claim) = &p.claim {
        let taken: bool = sqlx::query_scalar("select exists (select 1 from forms_claim where tenant_id = $1 and form_id = $2 and claim = $3)")
            .bind(tenant)
            .bind(form.id)
            .bind(claim)
            .fetch_one(&mut *tx)
            .await?;
        if taken {
            return Err(already());
        }
    }
    if let Some(limit) = form.response_limit
        && counted(&mut tx, tenant, form.id).await? >= limit
    {
        return Err(limit_reached(form));
    }
    tx.commit().await?;
    Ok(())
}

/// Stores the answers' files (before the response's transaction: storage uses connections of its
/// own) and returns them per question key.
async fn store_files(k: &Kernel, sys: &Ctx, uploads: &[Upload]) -> Result<Vec<(String, Value, Uuid)>> {
    let mut out = Vec::with_capacity(uploads.len());
    for u in uploads {
        let f = k.store_file(sys, None, &u.file_name, &u.content_type, &u.data).await?;
        let fid = f.get("id").and_then(Value::as_str).and_then(|x| x.parse().ok()).ok_or_else(|| Error::internal("stored file without id"))?;
        out.push((u.key.clone(), json!({"id": fid, "file_name": f["file_name"], "content_type": u.content_type, "size": f["size"], "url": f["url"]}), fid));
    }
    Ok(out)
}

/// Files stored for a response that was then refused: their records and bytes go.
async fn discard_files(k: &Kernel, sys: &Ctx, files: &[(String, Value, Uuid)]) {
    for (_, _, fid) in files {
        if let Err(e) = k.remove_file(sys, *fid).await {
            tracing::warn!(file = %fid, "forms: could not discard an upload: {e}");
        }
    }
}

/// Writes a checked response inside `tx`: replay, spam cap, the response limit (the form row
/// locked, so concurrent responses count one by one), the duplicate claim, the response itself
/// and its files.
async fn write(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, p: &Prepared, files: &[(String, Value, Uuid)]) -> Result<Written> {
    let tenant = sys.tenant;
    if let Some(sess) = s(&p.doc, "session")
        && let Some(existing) = by_session(tx, tenant, form.id, sess).await?
    {
        return Ok(Written::Replay(Some(k.get_tx(sys, tx, "FormResponse", existing, false).await?)));
    }
    if let Some(claim) = &p.session_claim {
        let fresh = sqlx::query("insert into forms_claim (tenant_id, form_id, claim) values ($1, $2, $3) on conflict do nothing")
            .bind(tenant)
            .bind(form.id)
            .bind(claim)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        if fresh == 0 {
            return Ok(Written::Replay(None));
        }
    }
    if let Some(inv) = &p.invite {
        // Once per invitation: the claim goes in the response's transaction, so two answers at once are one. On an
        // anonymous survey this claim is all that says someone answered: it has no time and no response.
        let fresh = sqlx::query("insert into forms_claim (tenant_id, form_id, claim) values ($1, $2, $3) on conflict do nothing")
            .bind(tenant)
            .bind(form.id)
            .bind(format!("invite:{}", inv.id))
            .execute(&mut **tx)
            .await?
            .rows_affected();
        if fresh == 0 {
            return Ok(Written::Replay(None));
        }
        if !form.anonymous {
            // A cancelled or expired invitation refuses an answer already on its way: its row is held while this one is written.
            let status: Option<String> = sqlx::query_scalar("select status from e_form_invitation where tenant_id = $1 and id = $2 for update")
                .bind(tenant)
                .bind(inv.id)
                .fetch_optional(&mut **tx)
                .await?;
            if !matches!(status.as_deref(), Some("Sent" | "Answered")) {
                return Err(Error::NotFound("this survey link has expired, or was withdrawn".into()));
            }
        }
    }
    let mut count = None;
    if p.spam {
        let recent: i64 = sqlx::query_scalar(
            "select count(*) from e_form_response where tenant_id = $1 and form = $2 and status = 'Spam' and created_at > now() - interval '1 day'",
        )
        .bind(tenant)
        .bind(form.id)
        .fetch_one(&mut **tx)
        .await?;
        if recent >= SPAM_PER_DAY {
            return Ok(Written::DroppedSpam);
        }
    } else {
        if let Some(limit) = form.response_limit {
            sqlx::query("select 1 from e_form where tenant_id = $1 and id = $2 for update").bind(tenant).bind(form.id).execute(&mut **tx).await?;
            let n = counted(tx, tenant, form.id).await?;
            if n >= limit {
                return Err(limit_reached(form));
            }
            count = Some((n, limit));
        }
        if let Some(claim) = &p.claim {
            let claimed = sqlx::query("insert into forms_claim (tenant_id, form_id, claim) values ($1, $2, $3) on conflict do nothing")
                .bind(tenant)
                .bind(form.id)
                .bind(claim)
                .execute(&mut **tx)
                .await?
                .rows_affected();
            if claimed == 0 {
                return Err(already());
            }
        }
    }
    let mut doc = p.doc.clone();
    if !files.is_empty()
        && let Some(Value::Object(answers)) = doc.get_mut("answers")
    {
        for (key, _, _) in files {
            answers.insert(key.clone(), Value::Array(files.iter().filter(|f| &f.0 == key).map(|f| f.1.clone()).collect()));
        }
    }
    let mut saved = k.insert_tx(sys, tx, "FormResponse", doc).await?;
    let rid = id(&saved, "id").ok_or_else(|| Error::internal("response without id"))?;
    // A signature question: Sign is asked in this transaction, so the response and its request stand or fall together.
    if let Some(document) = &p.signature {
        let started = crate::signature::start(k, sys, tx, form, &saved, document).await?;
        saved.insert("signature_ref".into(), json!(started.request.to_string()));
        saved.insert("sign_url".into(), json!(started.url));
    }
    // A payment question: Payments is asked in this transaction, so the response and its payment stand or fall together.
    if let Some(due) = p.payment {
        match crate::payments::start(k, sys, tx, form, &saved, due).await? {
            Some(started) => {
                saved.insert("payment_ref".into(), json!(started.payment.to_string()));
                saved.insert("pay_url".into(), json!(started.url));
            }
            // It rounds to nothing in the account's currency: nothing is asked, nothing waits.
            None => {
                let mut v = Doc::new();
                v.insert("payment_status".into(), Value::Null);
                k.set_values_tx(sys, tx, "FormResponse", rid, v).await?;
                saved.remove("payment_status");
            }
        }
    }
    if !files.is_empty() {
        let ids: Vec<Uuid> = files.iter().map(|f| f.2).collect();
        sqlx::query(
            "update file_object set entity = 'FormResponse', record_id = $3 where tenant_id = $1 and id = any($2) and entity is null and record_id is null",
        )
        .bind(tenant)
        .bind(&ids)
        .bind(rid)
        .execute(&mut **tx)
        .await?;
    }
    if let Some(inv) = p.invite.as_ref().filter(|_| !form.anonymous) {
        let mut v = Doc::new();
        v.insert("status".into(), json!("Answered"));
        k.set_values_tx(sys, tx, "FormInvitation", inv.id, v).await?;
        let score = s(&p.doc, "metric_score").and_then(|v| v.parse::<Decimal>().ok());
        crate::invitation::announce(tx, tenant, form, inv, rid, 0, score).await?;
    }
    for (name, value) in &p.groups {
        sqlx::query("insert into forms_group (tenant_id, form_id, response_id, name, value) values ($1, $2, $3, $4, $5)")
            .bind(tenant)
            .bind(form.id)
            .bind(rid)
            .bind(name)
            .bind(value)
            .execute(&mut **tx)
            .await?;
    }
    // The answers were sent: the draft they finished goes with them, or never.
    if let Some(token) = &p.draft {
        crate::draft::spend(k, sys, tx, form.id, token).await?;
    }
    if let Some((n, limit)) = count
        && n + 1 >= limit
    {
        let mut v = Doc::new();
        v.insert("status".into(), json!("Closed"));
        k.set_values_tx(sys, tx, "Form", form.id, v).await?;
    }
    Ok(Written::Saved(saved))
}

/// A response from a form's link (public or signed in). Returns the stored response (None when
/// spam beyond the daily cap was dropped) and whether it was a replay of an earlier submit.
pub async fn submit(k: &Kernel, sys: &Ctx, form: &FormView, inc: Incoming<'_>) -> Result<(Option<Doc>, bool)> {
    if let Some(e) = form.def_errors.first() {
        return Err(Error::internal(format!("the stored definition of form {} is invalid: {} {}", form.id, e.field, e.message)));
    }
    let tenant = sys.tenant;
    let now = Utc::now();
    {
        let mut tx = k.db.tenant_tx(tenant).await?;
        // A retried submit gets what the first one got, even if the form has closed since.
        if let Some(sess) = inc.session
            && let Some(existing) = by_session(&mut tx, tenant, form.id, &sess.id()).await?
        {
            let mut doc = k.get_tx(sys, &mut tx, "FormResponse", existing, false).await?;
            relink(k, sys, &mut tx, &mut doc).await?;
            tx.commit().await?;
            return Ok((Some(doc), true));
        }
        tx.commit().await?;
    }
    form.accepting(now)?;
    let session = inc.session;
    let sub = evaluate(&form.def, inc.answers, &answers::Env::new(zone(&sys.schema.timezone))).map_err(Error::Validation)?;
    let signs = inc.source != Source::Manual && crate::signature::asked(form, &sub);
    let owes = if inc.source != Source::Manual { crate::payments::amount(form, &sub)? } else { None };
    let mut p = prepare(form, &inc, sub, now, zone(&sys.schema.timezone))?;
    precheck(k, tenant, form, &p).await?;
    if let Some(due) = owes.filter(|_| !p.spam) {
        p.doc.insert("payment_status".into(), json!("Pending"));
        p.payment = Some(due);
    }
    if signs && !p.spam {
        p.doc.insert("signature_status".into(), json!("Pending"));
        p.signature = Some(crate::signature::render(k, sys, form, &p.doc).await?);
    }
    let files = if p.spam { vec![] } else { store_files(k, sys, &p.uploads).await? };
    let written = with_retry(|| async {
        let mut tx = k.db.tenant_tx(tenant).await?;
        let w = write(k, sys, &mut tx, form, &p, &files).await?;
        tx.commit().await?;
        Ok(w)
    })
    .await;
    match written {
        Ok(Written::Saved(doc)) => Ok((Some(doc), false)),
        Ok(Written::Replay(doc)) => {
            discard_files(k, sys, &files).await;
            crate::signature::discard(k, sys, &p.signature).await;
            let doc = match doc {
                Some(mut d) => {
                    let mut tx = k.db.tenant_tx(tenant).await?;
                    relink(k, sys, &mut tx, &mut d).await?;
                    tx.commit().await?;
                    Some(d)
                }
                None => None,
            };
            Ok((doc, true))
        }
        Ok(Written::DroppedSpam) => Ok((None, false)),
        Err(e) => {
            discard_files(k, sys, &files).await;
            crate::signature::discard(k, sys, &p.signature).await;
            // A concurrent submit of the same session won the race: answer like a replay.
            if matches!(e, Error::Conflict(_))
                && let Some(sess) = session
            {
                let mut tx = k.db.tenant_tx(tenant).await?;
                if let Some(existing) = by_session(&mut tx, tenant, form.id, &sess.id()).await? {
                    let mut doc = k.get_tx(sys, &mut tx, "FormResponse", existing, false).await?;
                    relink(k, sys, &mut tx, &mut doc).await?;
                    tx.commit().await?;
                    return Ok((Some(doc), true));
                }
            }
            Err(e)
        }
    }
}

/// A repeated submit of a response still waiting for its money gets the same payment page again, or for its signature a
/// fresh signing link, so a lost answer strands
/// no one: it is put on the response as `pay_url`, and only there (never stored).
async fn relink(k: &Kernel, sys: &Ctx, tx: &mut Tx, doc: &mut Doc) -> Result<()> {
    if let Some(url) = crate::payments::link_again(k, sys, tx, doc).await? {
        doc.insert("pay_url".into(), json!(url));
    }
    // Waiting for its signature: a fresh link to Sign's page, the form's own page being the way back.
    if s(doc, "signature_status") == Some("Pending") {
        let form_id = id(doc, "form").ok_or_else(|| Error::internal("response without form"))?;
        let form = FormView::from_doc(k.get_tx(sys, tx, "Form", form_id, false).await?, zone(&sys.schema.timezone))?;
        if let Some(url) = crate::signature::link_again(k, sys, tx, &form, doc).await? {
            doc.insert("sign_url".into(), json!(url));
        }
    }
    Ok(())
}

/// A response entered by hand (the form's `record_response` action) inside the action's
/// transaction: the same checks except the opening hours and spam traps. The audit trail names
/// the person who entered it.
pub async fn enter(
    k: &Kernel,
    ctx: &Ctx,
    tx: &mut Tx,
    form: &FormView,
    answers: &Map<String, Value>,
    email: Option<String>,
    name: Option<String>,
) -> Result<Doc> {
    if let Some(e) = form.def_errors.first() {
        return Err(Error::internal(format!("the stored definition of form {} is invalid: {} {}", form.id, e.field, e.message)));
    }
    let mut sys = elevated(ctx);
    sys.request_id = engine_of(ctx).request_id;
    let sub = evaluate(&form.def, answers, &answers::Env::new(zone(&ctx.schema.timezone))).map_err(Error::Validation)?;
    let inc = Incoming {
        source: Source::Manual,
        answers,
        respondent: Respondent { user: None, email, name },
        session: None,
        honeypot: false,
        client_ip: None,
        hidden: Map::new(),
        signed: Vec::new(),
        hashes: None,
        draft: None,
        language: None,
        invitation: None,
    };
    let p = prepare(form, &inc, sub, Utc::now(), zone(&ctx.schema.timezone))?;
    let files = store_files(k, &sys, &p.uploads).await?;
    match write(k, &sys, tx, form, &p, &files).await {
        Ok(Written::Saved(doc) | Written::Replay(Some(doc))) => Ok(doc),
        Ok(Written::Replay(None)) => Err(Error::internal("a manual entry has no session")),
        Ok(Written::DroppedSpam) => Err(Error::internal("a manual entry is never spam")),
        Err(e) => {
            discard_files(k, &sys, &files).await;
            Err(e)
        }
    }
}

// ───────────────────────────── what respondents get back ─────────────────────────────

/// A quiz response's result: score, pass or fail, and per question whether it was right (with
/// the correct answers when the form reveals them).
pub fn result_view(form: &FormView, resp: &Doc) -> Value {
    let dec = |k: &str| s(resp, k).and_then(|v| v.parse::<Decimal>().ok());
    let (score, max) = (dec("score").unwrap_or_default(), dec("max_score").unwrap_or_default());
    let reveal = form.flag("reveal_answers");
    let questions: Vec<Value> = resp
        .get("quiz_detail")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|i| {
                    let key = i["key"].as_str().unwrap_or_default();
                    let q = form.def.question(key);
                    let mut v =
                        json!({"key": key, "label": q.map(|q| q.label.as_str()), "points": i["points"], "earned": i["earned"], "correct": i["correct"]});
                    if reveal {
                        v["correct_answer"] = q.and_then(|q| q.correct.clone()).unwrap_or(Value::Null);
                    }
                    v
                })
                .collect()
        })
        .unwrap_or_default();
    let percent = (max > Decimal::ZERO).then(|| decimal_value(crate::analytics::r2(score * Decimal::ONE_HUNDRED / max)));
    json!({
        "score": decimal_value(score),
        "max_score": decimal_value(max),
        "percent": percent,
        "passed": match s(resp, "quiz_result") { Some("Passed") => json!(true), Some("Failed") => json!(false), _ => Value::Null },
        "questions": questions,
    })
}

/// A form's text with a response's answers piped in (`pipe::fill`): plain text, to escape where it goes into HTML.
fn piped_text(form: &FormView, resp: &Doc, text: &str) -> String {
    let answers = resp.get("answers").and_then(Value::as_object).cloned().unwrap_or_default();
    let hidden = resp.get("hidden").and_then(Value::as_object).cloned().unwrap_or_default();
    let score = s(resp, "score").and_then(|v| v.parse::<Decimal>().ok());
    crate::pipe::fill(text, &form.def, &answers, &hidden, score)
}

/// What a respondent gets after sending, in `lang` (one of the form's languages: its texts, and the ending's, as the owner
/// translated them; none: the form's own). The same for kept spam, so bots learn nothing.
pub fn receipt_in(form: &FormView, resp: Option<&Doc>, replayed: bool, results: Option<&Derived>, lang: Option<&str>) -> Value {
    let piped = |text: &str| match resp {
        Some(r) => piped_text(form, r, text),
        None => crate::pipe::fill(text, &form.def, &Map::new(), &Map::new(), None),
    };
    let confirmation = crate::lang::text(form, "confirmation_message", lang).unwrap_or_else(|| "Thank you! Your response was recorded.".into());
    let mut out = json!({
        "status": "received",
        "message": piped(&confirmation),
        "redirect_url": form.text("redirect_url"),
        "replayed": replayed,
    });
    // The ending reached says what is shown and where respondents go (kept spam reaches one too: bots learn nothing).
    if let Some(e) = resp.and_then(|r| s(r, "ending")).and_then(|k| form.def.questions.iter().find(|q| q.key == k)) {
        let shown = crate::lang::question(form, e, lang);
        let (label, help) = (shown["label"].as_str().unwrap_or_default(), shown["help_text"].as_str());
        out["ending"] = json!({"key": e.key, "title": piped(label), "message": help.map(piped), "redirect_url": e.redirect_url});
        if let Some(m) = help {
            out["message"] = json!(piped(m));
        }
        out["redirect_url"] = json!(e.redirect_url);
    }
    if let Some(r) = resp {
        out["number"] = r.get("number").cloned().unwrap_or(Value::Null);
        // A response waiting for its signature: the page where the respondent signs.
        if let Some(url) = s(r, "sign_url") {
            out["sign_url"] = json!(url);
        }
        // A response waiting for its money: Payments' own page.
        if let Some(url) = s(r, "pay_url") {
            out["pay_url"] = json!(url);
        }
        if form.quiz
            && let Some(rid) = id(r, "id")
        {
            out["result"] = result_view(form, r);
            out["result_token"] = json!(results.map(|key| token::result_token(key.bytes(), key.version(), rid, Utc::now().timestamp())));
        }
    }
    out
}

// ───────────────────────────── follow-up after commit ─────────────────────────────

/// Runs the follow-up of each new response once the response is committed.
pub struct FormsSink;

#[async_trait]
impl EventSink for FormsSink {
    async fn on_event(&self, k: &Kernel, ev: &Event) -> Result<()> {
        if ev.topic.starts_with("payments.intent_") {
            return crate::payments::settle(k, ev).await;
        }
        if crate::signature::is_ending(&ev.topic) {
            return crate::signature::settle(k, ev).await;
        }
        if ev.topic != "FormResponse.created" {
            return Ok(());
        }
        let Some(rid) = ev.record_id else { return Ok(()) };
        if ev.payload.get("doc").is_some_and(|d| d["status"] == json!("Spam")) {
            return Ok(());
        }
        let schema = k.registry.schema(ev.tenant_id).await?;
        if !schema.packages.iter().any(|p| p == crate::PACKAGE) {
            return Ok(());
        }
        let sys = engine(ev.tenant_id, schema);
        with_retry(|| async {
            let mut tx = k.db.tenant_tx(ev.tenant_id).await?;
            follow_up(k, &sys, &mut tx, rid).await?;
            tx.commit().await?;
            Ok(())
        })
        .await
    }
}

/// The follow-up of a response, idempotent: the record (once), then notifications and the
/// autoresponse (once, claimed by `notified_at` in the same transaction). Spam gets none.
pub async fn follow_up(k: &Kernel, sys: &Ctx, tx: &mut Tx, rid: Uuid) -> Result<()> {
    let row: Option<(String, Option<DateTime<Utc>>, Option<String>, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "select status, notified_at, record_id, record_error, signature_status, payment_status from e_form_response where tenant_id = $1 and id = $2 for update",
    )
    .bind(sys.tenant)
    .bind(rid)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((status, notified, record, record_error, signature, payment)) = row else { return Ok(()) };
    if status == "Spam" {
        return Ok(());
    }
    // A signature question: nothing follows until it is given (the sink of Sign's events follows up again when it ends).
    if signature.as_deref() == Some("Pending") || payment.as_deref() == Some("Pending") {
        return Ok(());
    }
    let resp = k.get_tx(sys, tx, "FormResponse", rid, false).await?;
    let form_id = id(&resp, "form").ok_or_else(|| Error::internal("response without form"))?;
    let form = FormView::from_doc(k.get_tx(sys, tx, "Form", form_id, false).await?, zone(&sys.schema.timezone))?;
    // Ended without the money: the owner is told once, and no record is made.
    if matches!(payment.as_deref(), Some("Failed" | "Expired")) {
        if notified.is_none() {
            let mut v = Doc::new();
            v.insert("notified_at".into(), json!(instant_value(Utc::now())));
            k.set_values_tx(sys, tx, "FormResponse", rid, v).await?;
            crate::payments::tell_owner(sys, tx, &form, &resp).await?;
        }
        return Ok(());
    }
    // Ended without the signature: the owner is told once, and no record is made.
    if matches!(signature.as_deref(), Some("Declined" | "Expired")) {
        if notified.is_none() {
            let mut v = Doc::new();
            v.insert("notified_at".into(), json!(instant_value(Utc::now())));
            k.set_values_tx(sys, tx, "FormResponse", rid, v).await?;
            crate::signature::tell_owner(sys, tx, &form, &resp).await?;
        }
        return Ok(());
    }
    if form.text("target_entity").is_some() && record.is_none() && record_error.is_none() {
        let outcome = create_record(k, sys, tx, &form, &resp).await?;
        record_outcome(k, sys, tx, rid, &form, outcome).await?;
    }
    if notified.is_none() {
        let mut v = Doc::new();
        v.insert("notified_at".into(), json!(instant_value(Utc::now())));
        k.set_values_tx(sys, tx, "FormResponse", rid, v).await?;
        // An anonymous form tells nobody when a response came: the moment would say who sent it. Its count shows on
        // the form.
        if !form.anonymous {
            notify_owners(k, sys, tx, &form, &resp).await?;
        }
        autorespond(k, sys, tx, &form, &resp).await?;
    }
    Ok(())
}

async fn record_outcome(k: &Kernel, sys: &Ctx, tx: &mut Tx, rid: Uuid, form: &FormView, outcome: std::result::Result<Uuid, String>) -> Result<()> {
    let mut v = Doc::new();
    match outcome {
        Ok(rec) => {
            v.insert("record_entity".into(), json!(form.text("target_entity")));
            v.insert("record_id".into(), json!(rec.to_string()));
            v.insert("record_error".into(), Value::Null);
        }
        Err(m) => {
            v.insert("record_error".into(), json!(m.chars().take(2000).collect::<String>()));
        }
    }
    k.set_values_tx(sys, tx, "FormResponse", rid, v).await
}

fn describe(e: &Error) -> String {
    match e {
        Error::Validation(fields) => fields.iter().map(|f| format!("{}: {}", f.field, f.message)).collect::<Vec<_>>().join("; "),
        other => other.to_string(),
    }
}

/// Creates the form's record from a response with the engine's context, setting only the mapped
/// fields. A refusal (validation, a duplicate) is returned as text; transient errors propagate so
/// the whole follow-up is retried.
async fn create_record(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, resp: &Doc) -> Result<std::result::Result<Uuid, String>> {
    let target = form.text("target_entity").unwrap_or_default();
    let Some(ent) = sys.schema.entity(target).cloned() else { return Ok(Err(format!("{target} is not installed in this workspace"))) };
    let answers = resp.get("answers").and_then(Value::as_object).cloned().unwrap_or_default();
    let hidden = resp.get("hidden").and_then(Value::as_object).cloned().unwrap_or_default();
    let signed: Vec<String> =
        resp.get("signed_hidden").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let (input, dropped) = mapping::input(&form.def, &ent, &mapping::rows(&form.doc), &answers, &hidden, &signed);
    if !dropped.is_empty() {
        tell_owner_once(sys, tx, form, &ent, &dropped).await?;
    }
    sqlx::query("savepoint forms_record").execute(&mut **tx).await?;
    match k.insert_tx(sys, tx, target, input).await {
        Ok(doc) => {
            sqlx::query("release savepoint forms_record").execute(&mut **tx).await?;
            Ok(Ok(id(&doc, "id").ok_or_else(|| Error::internal("record without id"))?))
        }
        Err(e) if e.is_retryable() || matches!(e, Error::Unavailable(_)) => Err(e),
        Err(e) => {
            sqlx::query("rollback to savepoint forms_record").execute(&mut **tx).await?;
            Ok(Err(describe(&e)))
        }
    }
}

/// Tells the form's owner, once per field, that answers no longer set it: the mapping was saved before answers were
/// kept off links, owner, read-only and grouped fields (D6), and saving the form now refuses it. A claim per field in
/// `forms_claim` makes it once. An anonymous form tells nobody: the moment would say when someone answered.
async fn tell_owner_once(sys: &Ctx, tx: &mut Tx, form: &FormView, ent: &ferrum_meta::EffEntity, fields: &[String]) -> Result<()> {
    if form.anonymous {
        return Ok(());
    }
    let mut labels = Vec::new();
    for f in fields {
        let fresh = sqlx::query("insert into forms_claim (tenant_id, form_id, claim) values ($1, $2, $3) on conflict do nothing")
            .bind(sys.tenant)
            .bind(form.id)
            .bind(format!("refused-field:{f}"))
            .execute(&mut **tx)
            .await?
            .rows_affected()
            == 1;
        if fresh {
            labels.push(ent.field(f).map(|d| d.label()).unwrap_or_else(|| f.clone()));
        }
    }
    let Some(owner) = form.owner.as_deref().filter(|_| !labels.is_empty()) else { return Ok(()) };
    let user: Option<Uuid> = sqlx::query_scalar("select id from app_user where tenant_id = $1 and lower(email::text) = lower($2) and is_active")
        .bind(sys.tenant)
        .bind(owner)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(user) = user else { return Ok(()) };
    let title: String = format!("Answers to {} no longer set {}", form.title, labels.join(", ")).chars().take(200).collect();
    let body = "A respondent's answer may not set a link, an owner, a read-only or a grouped field of the record a form makes. \
                Responses are still taken and their records made without it. Remove the row from the form's field mapping.";
    notify::send(tx, sys.tenant, user, &title, Some(body), Some("Form"), Some(form.id)).await?;
    Ok(())
}

pub(crate) fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// Queues an email through the Mail app, or without it through the server's mailer (one message
/// per address). A refusal is logged, not fatal: the response and its in-app notifications stand.
async fn queue_mail(k: &Kernel, sys: &Ctx, tx: &mut Tx, to: &str, subject: &str, html: String, text: String, response: Uuid) -> Result<bool> {
    if !mail_installed(sys) {
        let subject: String = subject.replace(['\r', '\n'], " ").chars().take(300).collect();
        let mut queued = false;
        for address in to.split(',').map(str::trim).filter(|a| !a.is_empty()) {
            match k.queue_mail(tx, sys.tenant, address, &subject, &html).await {
                Ok(()) => queued = true,
                Err(e) if e.is_retryable() => return Err(e),
                Err(e) => tracing::warn!(%response, "forms: mail to {address} not queued: {}", describe(&e)),
            }
        }
        return Ok(queued);
    }
    let mut c = Doc::new();
    for (key, v) in [
        ("channel", json!("Email")),
        ("direction", json!("Sent")),
        ("recipients", json!(to)),
        ("subject", json!(subject.chars().take(990).collect::<String>())),
        ("content", json!(html)),
        ("text_content", json!(text)),
        ("reference_entity", json!("FormResponse")),
        ("reference_id", json!(response.to_string())),
    ] {
        c.insert(key.into(), v);
    }
    sqlx::query("savepoint forms_mail").execute(&mut **tx).await?;
    match k.insert_tx(sys, tx, "Communication", c).await {
        Ok(_) => {
            sqlx::query("release savepoint forms_mail").execute(&mut **tx).await?;
            Ok(true)
        }
        Err(e) if e.is_retryable() => Err(e),
        Err(e) => {
            sqlx::query("rollback to savepoint forms_mail").execute(&mut **tx).await?;
            tracing::warn!(%response, "forms: mail not queued: {}", describe(&e));
            Ok(false)
        }
    }
}

/// The answers as an HTML table and as text lines (respondent input is escaped).
pub(crate) fn answers_table(form: &FormView, resp: &Doc) -> (String, String) {
    let answers = resp.get("answers").and_then(Value::as_object).cloned().unwrap_or_default();
    let (mut html, mut text) = (String::new(), String::new());
    for q in form.def.answerable() {
        let Some(v) = answers.get(&q.key) else { continue };
        let shown = display(q, v);
        html.push_str(&format!(
            "<tr><th align=\"left\" valign=\"top\" style=\"padding:4px 16px 4px 0\">{}</th><td style=\"padding:4px 0\">{}</td></tr>",
            esc(&q.label),
            esc(&shown).replace('\n', "<br>")
        ));
        text.push_str(&format!("{}: {}\n", q.label, shown));
    }
    (format!("<table cellpadding=\"0\" cellspacing=\"0\">{html}</table>"), text)
}

/// Tells the owner and the listed users — those who may read the response — in the app, and by
/// email when the Mail app is installed.
async fn notify_owners(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, resp: &Doc) -> Result<()> {
    if !form.flag("notify_on_response") {
        return Ok(());
    }
    let mut emails: Vec<String> = form.owner.iter().cloned().collect();
    for r in rows(&form.doc, "notify_users") {
        if let Some(e) = s(&r, "email").map(str::to_lowercase)
            && !emails.contains(&e)
        {
            emails.push(e);
        }
    }
    if emails.is_empty() {
        return Ok(());
    }
    let users: Vec<(Uuid, String)> =
        sqlx::query_as("select id, lower(email::text) from app_user where tenant_id = $1 and lower(email::text) = any($2) and is_active")
            .bind(sys.tenant)
            .bind(&emails)
            .fetch_all(&mut **tx)
            .await?;
    let rid = id(resp, "id").ok_or_else(|| Error::internal("response without id"))?;
    let number = s(resp, "number").unwrap_or_default().to_string();
    let title: String = format!("New response to {}", form.title).chars().take(200).collect();
    let from = s(resp, "respondent_email").map(|e| format!(" from {e}")).unwrap_or_default();
    let body = format!("{number}{from}");
    let mut readers = Vec::new();
    for (user, email) in users {
        let Ok(ctx) = k.load_ctx(sys.tenant, user, None, sys.request_id.clone()).await else { continue };
        if k.get_tx(&ctx, tx, "FormResponse", rid, false).await.is_err() {
            continue;
        }
        notify::send(tx, sys.tenant, user, &title, Some(&body), Some("FormResponse"), Some(rid)).await?;
        readers.push(email);
    }
    if readers.is_empty() || !can_email(k, sys) {
        return Ok(());
    }
    let (table, lines) = answers_table(form, resp);
    let subject = format!("New response to {} ({number})", form.title);
    let html = format!("<p>A new response to <b>{}</b> arrived ({}){}.</p>{table}", esc(&form.title), esc(&number), esc(&from));
    let text = format!("A new response to {} arrived ({number}){from}.\n\n{lines}", form.title);
    queue_mail(k, sys, tx, &readers.join(", "), &subject, html, text, rid).await?;
    Ok(())
}

/// Emails the respondent the form's fixed autoresponse — at most once a day per address and form,
/// so a public form cannot be used to flood a mailbox.
async fn autorespond(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, resp: &Doc) -> Result<()> {
    if !form.flag("autoresponder") || form.anonymous || !can_email(k, sys) {
        return Ok(());
    }
    let answers = resp.get("answers").and_then(Value::as_object);
    let Some(address) = form.email_question.as_ref().and_then(|q| answers?.get(q)).and_then(Value::as_str).map(str::to_string) else { return Ok(()) };
    let rid = id(resp, "id").ok_or_else(|| Error::internal("response without id"))?;
    // (In the follow-up's transaction: the vault answers on a second connection, once per response at most.)
    let key = keys::current(k, sys.tenant, keys::HASHES).await?;
    sqlx::query("savepoint forms_autoresponse").execute(&mut **tx).await?;
    let fresh = sqlx::query(
        "insert into forms_autoresponse (tenant_id, form_id, address_hash) values ($1, $2, $3) \
         on conflict (tenant_id, form_id, address_hash) do update set sent_at = now() \
         where forms_autoresponse.sent_at < now() - interval '1 day'",
    )
    .bind(sys.tenant)
    .bind(form.id)
    .bind(token::address_hash(key.bytes(), form.id, &address))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    let message = piped_text(form, resp, form.text("autoresponder_message").unwrap_or_default());
    let subject = piped_text(form, resp, form.text("autoresponder_subject").unwrap_or("Thank you for your response"));
    let html = format!("<p>{}</p>", esc(&message).replace("\n\n", "</p><p>").replace('\n', "<br>"));
    let queued = fresh > 0 && queue_mail(k, sys, tx, &address, &subject, html, message, rid).await?;
    let end = if queued || fresh == 0 { "release savepoint forms_autoresponse" } else { "rollback to savepoint forms_autoresponse" };
    sqlx::query(end).execute(&mut **tx).await?;
    Ok(())
}

// ───────────────────────────── the FormResponse document ─────────────────────────────

/// "One response per …" claims of a response, released when it is deleted or marked as spam —
/// unless another (non-spam) response of the same respondent still holds them.
async fn release_claims(tx: &mut Tx, tenant: Uuid, doc: &Doc) -> Result<()> {
    let mut claims = Vec::new();
    if let Some(e) = s(doc, "respondent_email") {
        claims.push(format!("email:{}", e.to_lowercase()));
    }
    if let Some(u) = s(doc, "respondent_user") {
        claims.push(format!("user:{u}"));
    }
    if !claims.is_empty() {
        sqlx::query(
            "delete from forms_claim c where c.tenant_id = $1 and c.form_id = $2 and c.claim = any($3) \
             and not exists (select 1 from e_form_response r where r.tenant_id = $1 and r.form = $2 and r.id <> $4 and r.status <> 'Spam' \
             and ('email:' || lower(r.respondent_email) = c.claim or 'user:' || r.respondent_user = c.claim))",
        )
        .bind(tenant)
        .bind(id(doc, "form"))
        .bind(&claims)
        .bind(id(doc, "id"))
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn set_status(hc: &mut HookCtx<'_>, rid: Uuid, status: &str) -> Result<()> {
    let mut v = Doc::new();
    v.insert("status".into(), json!(status));
    hc.kernel.set_values_tx(hc.ctx, hc.tx, "FormResponse", rid, v).await
}

pub struct ResponseHook;

#[async_trait]
impl DocHook for ResponseHook {
    async fn validate(&self, hc: &mut HookCtx<'_>, doc: &Doc) -> Result<()> {
        // Responses are written by the response pipeline only — never typed in, imported or made
        // by automations — so every one was checked against its form.
        if !doc.contains_key("created_at") && !hc.ctx.request_id.starts_with(crate::ENGINE_PREFIX) {
            return Err(Error::Forbidden("form responses are created by the form's links or its Enter a Response action".into()));
        }
        Ok(())
    }

    async fn before_delete(&self, hc: &mut HookCtx<'_>, doc: &Doc) -> Result<()> {
        crate::signature::withdraw(hc.kernel, hc.ctx, hc.tx, doc).await?;
        crate::payments::withdraw(hc.kernel, hc.ctx, hc.tx, doc).await?;
        release_claims(hc.tx, hc.ctx.tenant, doc).await
    }

    /// A collection action has no record: the operation that sends answers to a form by its slug (`api.rs`).
    async fn collection(&self, hc: &mut HookCtx<'_>, name: &str, params: &Value) -> Result<Option<Value>> {
        Ok(match name {
            "submit_answers" => Some(crate::api::submit_answers(hc, params).await?),
            _ => None,
        })
    }

    async fn action(&self, hc: &mut HookCtx<'_>, name: &str, doc: &Doc, _params: &Value) -> Result<Option<Value>> {
        let rid = id(doc, "id").ok_or_else(|| Error::internal("response without id"))?;
        let status = s(doc, "status").unwrap_or("New");
        match name {
            "mark_reviewed" => {
                if status != "New" {
                    return Err(Error::invalid("only new responses can be marked reviewed"));
                }
                set_status(hc, rid, "Reviewed").await?;
                Ok(Some(json!({"status": "Reviewed"})))
            }
            "mark_spam" => {
                set_status(hc, rid, "Spam").await?;
                crate::signature::withdraw(hc.kernel, hc.ctx, hc.tx, doc).await?;
                crate::payments::withdraw(hc.kernel, hc.ctx, hc.tx, doc).await?;
                release_claims(hc.tx, hc.ctx.tenant, doc).await?;
                Ok(Some(json!({"status": "Spam"})))
            }
            "not_spam" => {
                if status != "Spam" {
                    return Err(Error::invalid("this response is not marked as spam"));
                }
                set_status(hc, rid, "New").await?;
                // What spam never got: the record and the notifications.
                follow_up(hc.kernel, &engine_of(hc.ctx), hc.tx, rid).await?;
                Ok(Some(json!({"status": "New"})))
            }
            "create_record" => {
                if s(doc, "record_id").is_some() {
                    return Err(Error::invalid("a record was already created from this response"));
                }
                if status == "Spam" {
                    return Err(Error::invalid("spam creates no records: mark it as not spam first"));
                }
                let sys = engine_of(hc.ctx);
                let form_id = id(doc, "form").ok_or_else(|| Error::internal("response without form"))?;
                let form = FormView::from_doc(hc.kernel.get_tx(&sys, hc.tx, "Form", form_id, false).await?, zone(&hc.ctx.schema.timezone))?;
                let Some(target) = form.text("target_entity").map(str::to_string) else {
                    return Err(Error::invalid("the form creates no records: set its target entity and field mapping first"));
                };
                match create_record(hc.kernel, &sys, hc.tx, &form, doc).await? {
                    Ok(rec) => {
                        record_outcome(hc.kernel, &sys, hc.tx, rid, &form, Ok(rec)).await?;
                        Ok(Some(json!({"entity": target, "id": rec.to_string()})))
                    }
                    Err(m) => Err(Error::invalid(format!("the {target} could not be created: {m}"))),
                }
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(anonymous: bool) -> FormView {
        let doc = json!({"id": Uuid::now_v7().to_string(), "title": "T", "slug": "t", "status": "Published", "access": "Public", "kind": "Form",
                         "anonymous": anonymous, "hidden_fields": "utm_source"});
        FormView::from_doc(doc.as_object().cloned().unwrap(), chrono_tz::UTC).unwrap()
    }

    fn incoming<'a>(answers: &'a Map<String, Value>, hidden: Map<String, Value>) -> Incoming<'a> {
        Incoming {
            source: Source::Public,
            answers,
            respondent: Respondent::default(),
            session: Some(Session { issued: Utc::now().timestamp() - 40, nonce: [7; 16] }),
            honeypot: false,
            client_ip: Some("203.0.113.7"),
            hidden,
            signed: Vec::new(),
            hashes: Some(&[1; 32]),
            draft: None,
            language: None,
            invitation: None,
        }
    }

    #[test]
    fn an_anonymous_response_keeps_no_session_time_or_link_values() {
        let answers = Map::new();
        let hidden = json!({"utm_source": "mail-to-asha"}).as_object().cloned().unwrap();
        let tz: Tz = "America/New_York".parse().unwrap();
        let sub = Submission::default;
        let now = Utc::now();
        let p = prepare(&form(true), &incoming(&answers, hidden.clone()), sub(), now, tz).unwrap();
        for k in ["session", "completion_seconds", "hidden", "ip_hash"] {
            assert!(p.doc[k].is_null(), "{k}: {}", p.doc[k]);
        }
        let sent = DateTime::parse_from_rfc3339(s(&p.doc, "submitted_at").unwrap()).unwrap().with_timezone(&tz);
        assert_eq!((sent.date_naive(), sent.format("%H:%M:%S").to_string()), (now.with_timezone(&tz).date_naive(), "00:00:00".to_string()));
        assert_eq!(p.session_claim.as_deref(), Some(format!("session:{}", hex::encode([7u8; 16])).as_str()), "a replay is told by a claim");
        let kept = prepare(&form(false), &incoming(&answers, hidden), sub(), now, tz).unwrap();
        assert!(
            kept.doc["session"].is_string() && kept.doc["completion_seconds"].as_i64() >= Some(40) && kept.doc["hidden"]["utm_source"] == json!("mail-to-asha")
        );
        assert!(kept.session_claim.is_none());
        assert_eq!(s(&kept.doc, "submitted_at"), Some(instant_value(now).as_str()));
    }
}
