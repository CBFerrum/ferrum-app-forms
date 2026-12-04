//! The forms' HTTP endpoints. Respondents use `/api/site/{tenant}/forms/...` (the public) or
//! `/api/app/forms/...` (signed in; Internal forms only answer there). Owners read analytics,
//! text answers and CSV exports of their forms, signed in. Every respondent request acts with the
//! engine's context after validating its input and returns only what respondents may see; a
//! draft, an Internal form asked for publicly and a wrong slug all answer "not found".
//! See packages/forms/README.md.

use crate::analytics::{self, Span};
use crate::answers::{self, zone};
use crate::engine;
use crate::form::FormView;
use crate::keys;
use crate::model::Kind;
use crate::response::{self, Incoming, Respondent, Source};
use crate::token::{self, Session, SessionError};
use crate::{draft, revise};
use async_trait::async_trait;
use chrono::Utc;
use ferrum_domain::reports::read_tx;
use ferrum_kernel::notify::Audience;
use ferrum_kernel::{Ctx, Doc, Error, Kernel, Result, Site, SiteRequest, SiteResponse, Tx};
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// A spreadsheet's media type.
pub(crate) const XLSX_TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";

/// Answers without files.
const MAX_JSON: usize = 256 * 1024;
/// Answers with files (base64 inflates them by a third).
const MAX_WITH_FILES: usize = 28 << 20;

pub struct FormsSite;

fn query<'a>(req: &'a SiteRequest, k: &str) -> Option<&'a str> {
    req.query.get(k).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty())
}

fn body(req: &SiteRequest, max: usize) -> Result<Map<String, Value>> {
    if req.body.len() > max {
        return Err(Error::invalid(format!("request body larger than {} KB", max / 1024)));
    }
    match serde_json::from_slice::<Value>(&req.body) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err(Error::invalid("the request body must be a JSON object")),
    }
}

fn json_response(status: u16, v: &Value) -> SiteResponse {
    let mut r = SiteResponse::json(status, v);
    r.headers.push(("cache-control".into(), "no-store".into()));
    r
}

fn uuid(seg: &str, what: &str) -> Result<Uuid> {
    seg.parse().map_err(|_| Error::NotFound(what.into()))
}

/// A published (or closed) form by slug, as this caller may see it.
async fn by_slug(k: &Kernel, sys: &Ctx, tx: &mut Tx, slug: &str, signed_in: bool) -> Result<FormView> {
    let not_found = || Error::NotFound("form".into());
    if slug.len() > 80 {
        return Err(not_found());
    }
    let found: Option<Uuid> = sqlx::query_scalar("select id from e_form where tenant_id = $1 and slug = $2")
        .bind(sys.tenant)
        .bind(slug.to_lowercase())
        .fetch_optional(&mut **tx)
        .await?;
    let doc = k.get_tx(sys, tx, "Form", found.ok_or_else(not_found)?, false).await?;
    let view = FormView::from_doc(doc, zone(&sys.schema.timezone))?;
    if view.status == "Draft" || (view.internal && !signed_in) {
        return Err(not_found());
    }
    Ok(view)
}

/// `GET /f/{slug}`: the form to fill, a session token, prefilled answers.
async fn definition(k: &Kernel, sys: &Ctx, req: &SiteRequest, slug: &str) -> Result<Value> {
    definition_with(k, sys, req, slug, true).await
}

/// The page's definition; `count` says whether this opening is a view (the operation that opens a form is not one).
pub(crate) async fn definition_with(k: &Kernel, sys: &Ctx, req: &SiteRequest, slug: &str, count: bool) -> Result<Value> {
    let form = {
        let mut tx = k.db.tenant_tx(sys.tenant).await?;
        let form = by_slug(k, sys, &mut tx, slug, req.user.is_some()).await?;
        tx.commit().await?;
        form
    };
    let now = Utc::now();
    form.accepting(now)?;
    // The language the page asked for, when the form offers it (what is sent keeps the form's own option values).
    // A survey invitation's link: its person's language and prefilled answers; the form says if it is answered.
    let invited = match query(req, "i") {
        Some(t) => Some(crate::invitation::open(k, sys, &form, t).await?),
        None => None,
    };
    let lang = crate::lang::chosen(&form, query(req, "lang").or(invited.as_ref().and_then(|i| i.language.as_deref())));
    // Forms' keys, outside any transaction: the vault answers on a connection of its own.
    let sessions = keys::current(k, sys.tenant, keys::SESSIONS).await?;
    let signed = match query(req, "prefill") {
        Some(t) => token::checked_prefill(k, sys.tenant, form.id, t, now.timestamp()).await?,
        None => None,
    };
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    // Answers kept on the server for this respondent, by the link they were given (not on anonymous forms).
    let resumed = match query(req, "resume") {
        Some(t) if saves(&form) => Some(draft::load(k, sys, &mut tx, &form, t).await?),
        _ => None,
    };
    if let Some(limit) = form.response_limit {
        let n: i64 = sqlx::query_scalar("select count(*) from e_form_response where tenant_id = $1 and form = $2 and status <> 'Spam' and coalesce(payment_status, '') not in ('Failed', 'Expired')")
            .bind(sys.tenant)
            .bind(form.id)
            .fetch_one(&mut *tx)
            .await?;
        if n >= limit {
            return Err(Error::Conflict(form.text("closed_message").unwrap_or("This form has reached its response limit.").to_string()));
        }
    }
    let tz = zone(&sys.schema.timezone);
    // Hidden fields from the link's query (only the form's own), then a signed link's values over them. An anonymous
    // form takes nothing from its links: a value made for one person would single that person out.
    let signed = signed.filter(|_| !form.anonymous);
    let hidden_keys = if form.anonymous { vec![] } else { form.hidden_keys() };
    let mut hidden = crate::form::hidden_values(&hidden_keys, &req.query);
    // A draft kept the link's values it was started with; the link now opened wins over them.
    let kept =
        resumed.as_ref().and_then(|d| d.get("hidden")).and_then(Value::as_object).map(|m| crate::form::hidden_values(&hidden_keys, m)).unwrap_or_default();
    for (key, v) in kept {
        hidden.entry(key).or_insert(v);
    }
    let mut prefill = Map::new();
    for q in form.def.questions.iter().filter(|q| q.allow_prefill && !form.anonymous) {
        let Some(raw) = query(req, &q.key) else { continue };
        let v = match q.kind {
            Kind::MultiSelect => Value::Array(raw.split(',').map(str::trim).filter(|x| !x.is_empty()).map(|x| json!(x)).collect()),
            _ => json!(raw),
        };
        if let Ok(Some((v, _))) = answers::normalize(q, &v, tz) {
            prefill.insert(q.key.clone(), v);
        }
    }
    if let Some(p) = &signed {
        for (k, v) in &p.answers {
            if let Some(q) = form.def.question(k)
                && let Ok(Some((v, _))) = answers::normalize(q, v, tz)
            {
                prefill.insert(k.clone(), v);
            }
        }
        hidden.extend(crate::form::hidden_values(&hidden_keys, &p.hidden));
    }
    let session = Session { issued: now.timestamp(), nonce: token::nonce() };
    if count {
        sqlx::query(
            "insert into forms_view (tenant_id, form_id, day, views) values ($1, $2, $3, 1) \
             on conflict (tenant_id, form_id, day) do update set views = forms_view.views + 1",
        )
        .bind(sys.tenant)
        .bind(form.id)
        .bind(sys.today())
        .execute(&mut *tx)
        .await?;
    }
    let payment = match form.def.payment() {
        Some(_) => {
            // An account that lost what a payment needs after the form was published: the page says so and the owner is told
            // once, instead of each respondent being told to try again after answering.
            if crate::payments::unavailable(sys, &form).is_none()
                && let Some(why) = crate::payments::account_problem(k, sys, &mut tx, &form).await?
            {
                crate::payments::account_broken(sys, &mut tx, &form, &why).await?;
                tx.commit().await?;
                return Err(Error::Unavailable(crate::payments::CANNOT_PAY.into()));
            }
            Some(json!({"currency": crate::payments::currency(k, sys, &mut tx, &form).await?}))
        }
        None => None,
    };
    let work = if form.flag("proof_of_work") { Some(json!({"bits": settings_int(&mut tx, sys, "proof_of_work_bits", 18).await?})) } else { None };
    // The brand the form names (S4's Brand); without one the page wears the one its address gives.
    let brand = match form.text("brand").and_then(|b| b.parse::<Uuid>().ok()) {
        Some(id) => {
            let ws: String = sqlx::query_scalar("select slug from tenant where id = $1").bind(sys.tenant).fetch_one(&mut *tx).await?;
            Some((id, ws))
        }
        None => None,
    };
    tx.commit().await?;
    let brand = match brand {
        Some((id, ws)) => k.brand_by_id(sys.tenant, id).await?.map(|b| b.boot(&ws)),
        None => None,
    };
    if let Some(i) = invited.as_ref().filter(|_| !form.anonymous) {
        for (key, v) in &i.prefill {
            prefill.entry(key.clone()).or_insert(v.clone());
        }
    }
    let invitation = invited.as_ref().map(|i| json!({"state": if i.answered { "answered" } else { "open" }}));
    let draft =
        resumed.as_ref().map(|d| json!({"token": query(req, "resume"), "answers": d.get("answers"), "page": d.get("page"), "revision": d.get("revision")}));
    let mut public = form.public_in(lang.as_deref());
    if let Some(p) = payment {
        public["payment"] = p;
    }
    Ok(json!({"form": public, "token": token::session_token(sessions.bytes(), sessions.version(), form.id, session), "prefill": prefill, "hidden": hidden,
              "prefill_token": signed.as_ref().and(query(req, "prefill")), "proof_of_work": work, "brand": brand, "draft": draft, "invitation": invitation}))
}

/// `POST /f/{slug}/responses` `{token, answers, honeypot?}`.
async fn submit(k: &Kernel, sys: &Ctx, req: &SiteRequest, slug: &str) -> Result<(u16, Value)> {
    submit_with(k, sys, req, slug).await
}

/// The page's send, for the operation that sends answers too (`api.rs`).
pub(crate) async fn submit_with(k: &Kernel, sys: &Ctx, req: &SiteRequest, slug: &str) -> Result<(u16, Value)> {
    let form = {
        let mut tx = k.db.tenant_tx(sys.tenant).await?;
        let form = by_slug(k, sys, &mut tx, slug, req.user.is_some()).await?;
        tx.commit().await?;
        form
    };
    let has_files = form.def.questions.iter().any(|q| q.kind == Kind::File);
    let b = body(req, if has_files { MAX_WITH_FILES } else { MAX_JSON })?;
    let raw_token = b.get("token").and_then(Value::as_str).unwrap_or_default();
    let invalid = || Error::field("token", "reload the form: send the token you received with it");
    let session = token::checked_session(k, sys.tenant, form.id, raw_token).await?.ok_or_else(invalid)?;
    match token::session_age(&session, Utc::now().timestamp()) {
        Ok(()) => {}
        Err(SessionError::Expired) => return Err(Error::field("token", "this page was open too long: reload the form (your answers stay) and send again")),
        Err(SessionError::Invalid) => return Err(invalid()),
    }
    let answers = match b.get("answers") {
        Some(Value::Object(m)) => m.clone(),
        None | Some(Value::Null) => Map::new(),
        Some(_) => return Err(Error::field("answers", "send the answers as an object of question key → answer")),
    };
    if answers.len() > crate::model::MAX_QUESTIONS {
        return Err(Error::field("answers", "too many answers"));
    }
    let honeypot = b.get("honeypot").is_some_and(|v| !answers_blank(v));
    let language = crate::lang::chosen(&form, b.get("language").and_then(Value::as_str));
    // The invitation these answers come through: its link is checked here, where it enters.
    let invitation = match b.get("invitation").and_then(Value::as_str) {
        Some(t) => Some(crate::invitation::open(k, sys, &form, t).await?),
        None => None,
    };
    // The form's hidden fields as the page sent them, a signed link's over them.
    let hidden_keys = if form.anonymous { vec![] } else { form.hidden_keys() };
    let mut hidden = match b.get("hidden") {
        Some(Value::Object(m)) => crate::form::hidden_values(&hidden_keys, m),
        _ => Map::new(),
    };
    let mut signed = Vec::new();
    if let Some(t) = b.get("prefill_token").and_then(Value::as_str)
        && let Some(p) = token::checked_prefill(k, sys.tenant, form.id, t, Utc::now().timestamp()).await?
    {
        let by_link = crate::form::hidden_values(&hidden_keys, &p.hidden);
        signed = by_link.keys().cloned().collect();
        hidden.extend(by_link);
    }
    // The key of the senders' address hashes, taken before any transaction.
    let hashes = keys::current(k, sys.tenant, keys::HASHES).await?;
    if req.user.is_none() {
        guard(k, sys, &form, hashes.bytes(), req, &b, raw_token).await?;
    }
    let respondent = match &req.user {
        Some(u) => Respondent { user: Some(u.user), email: Some(u.email.to_lowercase()), name: Some(u.full_name.clone()).filter(|n| !n.is_empty()) },
        None => Respondent::default(),
    };
    let inc = Incoming {
        source: if req.user.is_some() { Source::SignedIn } else { Source::Public },
        answers: &answers,
        respondent,
        session: Some(session),
        honeypot,
        client_ip: Some(req.client_ip.as_str()),
        hidden,
        signed,
        hashes: Some(hashes.bytes()),
        draft: b.get("draft").and_then(Value::as_str).filter(|_| saves(&form)),
        language: language.as_deref(),
        invitation: invitation.as_ref(),
    };
    let (resp, replayed) = response::submit(k, sys, &form, inc).await?;
    // A quiz's result link, signed outside any transaction.
    let results = if form.quiz { Some(keys::current(k, sys.tenant, keys::RESULTS).await?) } else { None };
    let mut out = response::receipt_in(&form, resp.as_ref(), replayed, results.as_ref(), language.as_deref());
    // The link to change the response, when the form allows it: signed outside any transaction, shown once.
    if let Some(rid) = resp.as_ref().filter(|_| edits(&form)).and_then(|r| ferrum_domain::util::id(r, "id")) {
        let key = keys::current(k, sys.tenant, keys::EDITS).await?;
        out["edit_token"] = json!(token::edit_token(key.bytes(), key.version(), rid, Utc::now().timestamp()));
    }
    Ok((if replayed { 200 } else { 201 }, out))
}

/// Whether respondents may keep unfinished answers on the server: the form allows it and is not anonymous (a draft
/// holds what someone typed, under a link only they have, which an anonymous form has no business keeping).
pub(crate) fn saves(form: &FormView) -> bool {
    form.flag("allow_save") && !form.anonymous
}

/// Whether respondents may change a response by its link.
pub(crate) fn edits(form: &FormView) -> bool {
    !form.anonymous && matches!(form.text("allow_edit"), Some("Until Closed" | "For Days"))
}

/// Where a form's page is for someone reading a mail: `rest` (a query) after the form's own address, through the
/// workspace's link host when it has one. Made outside any transaction.
pub(crate) async fn page_link(k: &Kernel, tenant: Uuid, form_slug: &str, rest: &str) -> Result<String> {
    let (workspace, ..) = k.workspace_brief(tenant).await?;
    let path = format!("/forms/f/{workspace}/{form_slug}{rest}");
    Ok(k.person_link(tenant, Audience::Staff, &path).await.unwrap_or(path))
}

/// Responses (or drafts) of one bucket from one network address this hour, counted by an upsert so that concurrent
/// requests are all counted.
async fn rate(tx: &mut Tx, sys: &Ctx, form: &FormView, bucket: &str) -> Result<i64> {
    let sent: i32 = sqlx::query_scalar(
        "insert into forms_rate (tenant_id, form_id, ip_hash, hour, sent) values ($1, $2, $3, date_trunc('hour', now()), 1) \
         on conflict (tenant_id, form_id, ip_hash, hour) do update set sent = forms_rate.sent + 1 returning sent",
    )
    .bind(sys.tenant)
    .bind(form.id)
    .bind(bucket)
    .fetch_one(&mut **tx)
    .await?;
    Ok(i64::from(sent))
}

/// `PUT /f/{slug}/draft` `{token, draft?, revision?, answers, page?, hidden?, email?}`: keeps a respondent's unfinished
/// answers (the form allows it), answering the link's token the first time. Each answer is checked alone and an invalid
/// one is dropped; files are never kept.
async fn save_draft(k: &Kernel, sys: &Ctx, req: &SiteRequest, slug: &str) -> Result<Value> {
    let form = {
        let mut tx = k.db.tenant_tx(sys.tenant).await?;
        let form = by_slug(k, sys, &mut tx, slug, req.user.is_some()).await?;
        tx.commit().await?;
        form
    };
    form.accepting(Utc::now())?;
    if !saves(&form) {
        return Err(Error::NotFound("endpoint".into()));
    }
    let b = body(req, MAX_JSON)?;
    let raw_token = b.get("token").and_then(Value::as_str).unwrap_or_default();
    let invalid = || Error::field("token", "reload the form: send the token you received with it");
    let session = token::checked_session(k, sys.tenant, form.id, raw_token).await?.ok_or_else(invalid)?;
    if token::session_age(&session, Utc::now().timestamp()).is_err() {
        return Err(Error::field("token", "this page was open too long: reload the form"));
    }
    let raw = match b.get("answers") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };
    let answers = draft::kept_answers(&form, &raw, zone(&sys.schema.timezone));
    let hidden_keys = form.hidden_keys();
    let hidden = match b.get("hidden") {
        Some(Value::Object(m)) => crate::form::hidden_values(&hidden_keys, m),
        _ => Map::new(),
    };
    let email = match b.get("email") {
        None | Some(Value::Null) => None,
        Some(v) => answers::email(v).map_err(|m| Error::field("email", m))?,
    };
    let hashes = keys::current(k, sys.tenant, keys::HASHES).await?;
    // The page's address is made before the transaction; the token joins it where it is known.
    let link = match &email {
        Some(_) => Some(page_link(k, sys.tenant, &form.slug, "?resume=").await?),
        None => None,
    };
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    let limit = settings_int(&mut tx, sys, "drafts_per_hour", 20).await?;
    if limit > 0 && rate(&mut tx, sys, &form, &format!("draft:{}", token::ip_hash(hashes.bytes(), &req.client_ip))).await? > limit {
        tx.commit().await?;
        return Err(Error::TooManyRequests("too many saves from your network: try again in an hour".into()));
    }
    let days = settings_int(&mut tx, sys, "draft_days", 30).await?;
    let mut doc = Doc::new();
    doc.insert("answers".into(), Value::Object(answers));
    doc.insert("hidden".into(), if hidden.is_empty() { Value::Null } else { Value::Object(hidden) });
    doc.insert("page".into(), json!(b.get("page").and_then(Value::as_str).map(|p| p.chars().take(40).collect::<String>())));
    doc.insert("respondent_user".into(), json!(req.user.as_ref().map(|u| u.user.to_string())));
    doc.insert("email".into(), json!(email));
    let revision = b.get("revision").and_then(Value::as_i64).unwrap_or(0);
    let saved = draft::save(k, sys, &mut tx, &form, b.get("draft").and_then(Value::as_str), revision, doc, days).await?;
    let mut mailed = false;
    if let (Some(e), Some(resume), Some(link)) = (&email, &saved.resume, link) {
        mailed = draft::mail_link(k, sys, &mut tx, &form, e, format!("{link}{resume}"), hashes.bytes(), days).await?;
    }
    tx.commit().await?;
    Ok(json!({"draft": saved.resume, "revision": saved.revision, "mailed": mailed}))
}

/// `GET /f/{slug}/edit/{token}` and `PUT` with `{revision, answers}`: a respondent changes the response the link names.
async fn edit(k: &Kernel, sys: &Ctx, req: &SiteRequest, slug: &str, raw_token: &str) -> Result<Value> {
    let form = {
        let mut tx = k.db.tenant_tx(sys.tenant).await?;
        let form = by_slug(k, sys, &mut tx, slug, req.user.is_some()).await?;
        tx.commit().await?;
        form
    };
    let gone = || Error::NotFound("this link has expired".into());
    if !edits(&form) {
        return Err(gone());
    }
    let rid = token::checked_edit(k, sys.tenant, raw_token).await?.ok_or_else(gone)?;
    if req.method != "PUT" {
        let resp = revise::open(k, sys, &form, rid).await?;
        return Ok(json!({"form": form.public(), "response": revise::view(&resp)}));
    }
    // A change is checked once, under the response's row lock, in `revise`: its form, its window, its revision.
    let b = body(req, MAX_JSON)?;
    let raw = match b.get("answers") {
        Some(Value::Object(m)) => m.clone(),
        _ => return Err(Error::field("answers", "send the answers as an object of question key → answer")),
    };
    let revision = b.get("revision").and_then(Value::as_i64).ok_or_else(|| Error::field("revision", "send the revision you opened"))?;
    let saved = revise::revise(k, sys, &form, rid, revision, &raw).await?;
    let record_kept = saved.get("record_id").is_some_and(|v| !v.is_null());
    Ok(json!({"status": "changed", "revision": saved.get("revision"), "record_unchanged": record_kept}))
}

/// A whole-number setting of Forms Settings, its default until the record is saved.
async fn settings_int(tx: &mut Tx, sys: &Ctx, field: &str, default: i64) -> Result<i64> {
    let sql = format!("select {field}::bigint from e_forms_settings where tenant_id = $1 limit 1");
    Ok(sqlx::query_scalar::<_, Option<i64>>(sqlx::AssertSqlSafe(sql)).bind(sys.tenant).fetch_optional(&mut **tx).await?.flatten().unwrap_or(default))
}

/// What a public response passes before it is read: the proof of work the form asks for (the platform's), and at
/// most Forms Settings' responses per address and hour to this form (counted in `forms_rate` by an upsert, so
/// concurrent sends from one address are all counted and none gets past the limit).
async fn guard(k: &Kernel, sys: &Ctx, form: &FormView, key: &[u8], req: &SiteRequest, b: &Map<String, Value>, raw_token: &str) -> Result<()> {
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    if form.flag("proof_of_work") {
        let bits = settings_int(&mut tx, sys, "proof_of_work_bits", 18).await?.clamp(8, 26) as u32;
        let work = b.get("work").and_then(Value::as_str).unwrap_or_default();
        if !ferrum_kernel::guard::work_done(raw_token, work, bits) {
            return Err(Error::field("work", "your browser did not finish the check that keeps robots out: reload the form and send again"));
        }
    }
    let limit = settings_int(&mut tx, sys, "responses_per_hour", 30).await?;
    if limit > 0 {
        let sent: i32 = sqlx::query_scalar(
            "insert into forms_rate (tenant_id, form_id, ip_hash, hour, sent) values ($1, $2, $3, date_trunc('hour', now()), 1) \
             on conflict (tenant_id, form_id, ip_hash, hour) do update set sent = forms_rate.sent + 1 returning sent",
        )
        .bind(sys.tenant)
        .bind(form.id)
        .bind(token::ip_hash(key, &req.client_ip))
        .fetch_one(&mut *tx)
        .await?;
        if i64::from(sent) > limit {
            tx.commit().await?;
            return Err(Error::TooManyRequests("too many responses to this form from your network: try again in an hour".into()));
        }
    }
    tx.commit().await?;
    Ok(())
}

fn answers_blank(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Bool(b) => !b,
        _ => false,
    }
}

/// `GET /results/{token}`: a quiz response's result, while its link is valid.
async fn result(k: &Kernel, sys: &Ctx, raw: &str) -> Result<Value> {
    let not_found = || Error::NotFound("result".into());
    let rid = token::checked_result(k, sys.tenant, raw, Utc::now().timestamp()).await?.ok_or_else(not_found)?;
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    let resp = k.get_tx(sys, &mut tx, "FormResponse", rid, false).await.map_err(|_| not_found())?;
    let form_id = ferrum_domain::util::id(&resp, "form").ok_or_else(not_found)?;
    let form = FormView::from_doc(k.get_tx(sys, &mut tx, "Form", form_id, false).await?, zone(&sys.schema.timezone))?;
    tx.commit().await?;
    if !form.quiz {
        return Err(not_found());
    }
    Ok(json!({"form": {"title": form.title, "slug": form.slug}, "number": resp.get("number"), "result": response::result_view(&form, &resp)}))
}

/// Owner endpoints: analytics of one form for a signed-in caller who may read its responses.
async fn owner(k: &Kernel, user: &Ctx, req: &SiteRequest, form: Uuid, rest: &[&str]) -> Result<SiteResponse> {
    let span = Span::parse(query(req, "from"), query(req, "to"))?;
    let mut tx = read_tx(k, user).await?;
    let out = match rest {
        ["summary"] => {
            let cross = match (query(req, "rows"), query(req, "columns")) {
                (Some(r), Some(c)) => Some((r, c)),
                (None, None) => None,
                _ => return Err(Error::field("columns", "give both the rows and the columns of a cross-tab")),
            };
            json_response(200, &analytics::summary(k, user, &mut tx, form, span, query(req, "filter"), cross).await?)
        }
        ["answers", key] => {
            let limit = match query(req, "limit") {
                None => 50,
                Some(v) => v.parse::<i64>().ok().filter(|n| (1..=200).contains(n)).ok_or_else(|| Error::field("limit", "use 1 to 200"))?,
            };
            json_response(200, &analytics::answers_page(k, user, &mut tx, form, key, limit, query(req, "cursor")).await?)
        }
        ["export.csv"] => {
            let (csv, truncated) = analytics::export_csv(k, user, &mut tx, form, span, query(req, "status"), query(req, "filter")).await?;
            let mut r = SiteResponse::text(200, "text/csv; charset=utf-8", csv);
            r.headers.push(("content-disposition".into(), format!("attachment; filename=\"form-responses-{form}.csv\"")));
            r.headers.push(("cache-control".into(), "no-store".into()));
            r.headers.push(("x-content-type-options".into(), "nosniff".into()));
            if truncated {
                r.headers.push(("x-ferrum-truncated".into(), analytics::MAX_EXPORT.to_string()));
            }
            r
        }
        ["export.xlsx"] => {
            let (book, truncated) = analytics::export_xlsx(k, user, &mut tx, form, span, query(req, "status"), query(req, "filter")).await?;
            let mut headers = vec![
                ("content-disposition".to_string(), format!("attachment; filename=\"form-responses-{form}.xlsx\"")),
                ("cache-control".to_string(), "no-store".to_string()),
                ("x-content-type-options".to_string(), "nosniff".to_string()),
            ];
            if truncated {
                headers.push(("x-ferrum-truncated".into(), analytics::MAX_EXPORT.to_string()));
            }
            SiteResponse { status: 200, content_type: XLSX_TYPE.into(), headers, body: book }
        }
        _ => return Err(Error::NotFound("endpoint".into())),
    };
    tx.rollback().await?;
    Ok(out)
}

#[async_trait]
impl Site for FormsSite {
    fn max_body(&self) -> usize {
        MAX_JSON
    }

    /// A response may carry files, and only the form (read after the body) says whether it does.
    fn max_body_for(&self, method: &str, path: &str) -> usize {
        let p: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        match (method, p.as_slice()) {
            ("POST", ["f", _, "responses"]) => MAX_WITH_FILES,
            _ => self.max_body(),
        }
    }

    async fn handle(&self, k: &Kernel, mut req: SiteRequest) -> Result<SiteResponse> {
        // A person from outside the workspace (a portal account anyone may make) is the public here: not one of the
        // workspace's people an Internal form is for, and held to the public's checks and limits.
        if req.user.as_ref().is_some_and(|u| u.outside) {
            req.user = None;
        }
        let schema = match &req.user {
            Some(u) => u.schema.clone(),
            None => k.registry.schema(req.tenant).await?,
        };
        let sys = engine(req.tenant, schema);
        let path: Vec<&str> = req.path.split('/').filter(|p| !p.is_empty()).collect();
        match (req.method.as_str(), path.as_slice()) {
            ("GET", ["f", slug]) => Ok(json_response(200, &definition(k, &sys, &req, slug).await?)),
            ("POST", ["f", slug, "responses"]) => {
                let (status, v) = submit(k, &sys, &req, slug).await?;
                Ok(json_response(status, &v))
            }
            ("PUT", ["f", slug, "draft"]) => Ok(json_response(200, &save_draft(k, &sys, &req, slug).await?)),
            ("GET" | "PUT", ["f", slug, "edit", token]) => Ok(json_response(200, &edit(k, &sys, &req, slug, token).await?)),
            ("GET", ["results", token]) => Ok(json_response(200, &result(k, &sys, token).await?)),
            ("GET", ["forms", form, rest @ ..]) => match &req.user {
                Some(user) => owner(k, user, &req, uuid(form, "form")?, rest).await,
                None => Err(Error::NotFound("endpoint".into())),
            },
            _ => Err(Error::NotFound("endpoint".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_response_takes_files() {
        for (method, path) in
            [("GET", "f/abc"), ("GET", "results/tok"), ("GET", "forms/abc/export"), ("POST", "f/abc"), ("POST", "f/abc/responses/x"), ("POST", "results/tok")]
        {
            assert_eq!(FormsSite.max_body_for(method, path), MAX_JSON, "{method} {path}");
        }
        for path in ["f/abc/responses", "/f/abc/responses"] {
            assert_eq!(FormsSite.max_body_for("POST", path), MAX_WITH_FILES, "POST {path}");
        }
    }
}
