//! A signature question (package `forms_sign`): the respondent signs their own answers. Forms renders the answers and the
//! statement they sign as a PDF, hands it to Sign through Sign's declared operations (`uses`, the app's vault handle:
//! `keys::handle_for`) in the response's own transaction, and gives the respondent the signing link in the receipt. The
//! response waits (`signature_status` Pending: no record, no notice) until Sign says the request ended: the sink below
//! moves it once, forward only, and follows the response up. Nothing here names a provider or a country.

use crate::answers::{Submission, zone};
use crate::form::FormView;
use crate::model::Kind;
use crate::response::{answers_table, esc};
use chrono::Utc;
use ferrum_domain::util::{id, s};
use ferrum_kernel::capability::Invocation;
use ferrum_kernel::outbox::Event;
use ferrum_kernel::{Ctx, Doc, Error, Kernel, Result, Tx, notify, with_retry};
use serde_json::{Value, json};
use uuid::Uuid;

/// The connector package: present where both Forms and Sign are installed.
pub const PACKAGE: &str = "forms_sign";
/// Sign's operations Forms uses, each declared in the connector's package (`uses`).
const CREATE: &str = "sign.sign_request.create";
const LINK: &str = "sign.sign_request.signing_link";
const VOID: &str = "sign.sign_request.void";
/// The role Sign knows the respondent by on the request.
const ROLE: &str = "Respondent";
/// How long the signing link opens the respondent's page.
const LINK_MINUTES: i64 = 60;

/// The file Sign is asked to have signed, stored before the response's transaction.
#[derive(Debug, Clone)]
pub struct Document {
    pub file: Uuid,
    pub url: String,
}

/// What the respondent is handed: the page where they sign.
pub struct Started {
    pub request: Uuid,
    pub url: String,
}

/// Why a form with a signature question cannot be published or answered here, when it cannot: the connector is not
/// installed (so Sign's operations are not reachable) or there is no PDF service to make the document.
pub fn unavailable(k: &Kernel, ctx: &Ctx) -> Option<String> {
    if !ctx.schema.packages.iter().any(|p| p == PACKAGE) {
        return Some("a signature question needs the Sign app and Forms' Sign connector (forms_sign) installed".into());
    }
    if !k.pdf_enabled() {
        return Some("a signature question needs a PDF service on this server (FERRUM_PDF_URL): the answers are signed as a document".into());
    }
    None
}

/// Whether this submission reaches the form's signature question (a jump to an ending may leave it out).
pub fn asked(form: &FormView, sub: &Submission) -> bool {
    form.def.questions.iter().zip(&sub.visible).any(|(q, shown)| q.kind == Kind::Signature && *shown)
}

/// The document the respondent signs: the form's title, their answers and the statement, as a PDF kept as a file. It is
/// made before the response's transaction (the PDF service and the store use connections of their own); a refused
/// response takes it away again (`discard`). No PDF service: the respondent is told so (503) and nothing is stored.
pub async fn render(k: &Kernel, sys: &Ctx, form: &FormView, response: &Doc) -> Result<Document> {
    if let Some(why) = unavailable(k, sys) {
        return Err(Error::Unavailable(why));
    }
    let q = form.def.signature().ok_or_else(|| Error::internal("a signature without its question"))?;
    let (table, _) = answers_table(form, response);
    let who = s(response, "respondent_email").map(|e| format!("<p>Signed by {}</p>", esc(e))).unwrap_or_default();
    let help = q.help_text.as_deref().map(|h| format!("<p>{}</p>", esc(h).replace('\n', "<br>"))).unwrap_or_default();
    let html = format!(
        "<html><body style=\"font-family: sans-serif; margin: 24px\"><h1>{}</h1>{table}<hr><p><b>{}</b></p>{help}{who}</body></html>",
        esc(&form.title),
        esc(&q.label)
    );
    let pdf = k.html_to_pdf(&html).await?;
    let name = format!("{}-signature.pdf", form.slug);
    let stored = k.store_file(sys, None, &name, "application/pdf", &pdf).await?;
    let file = stored.get("id").and_then(Value::as_str).and_then(|x| x.parse().ok()).ok_or_else(|| Error::internal("stored file without id"))?;
    let url = stored.get("url").and_then(Value::as_str).ok_or_else(|| Error::internal("stored file without url"))?.to_string();
    Ok(Document { file, url })
}

/// A refused response's document goes.
pub async fn discard(k: &Kernel, sys: &Ctx, document: &Option<Document>) {
    if let Some(d) = document
        && let Err(e) = k.remove_file(sys, d.file).await
    {
        tracing::warn!(file = %d.file, "forms: could not discard a document to sign: {e}");
    }
}

/// Sign's operation `capability` on `input`, as Forms, in `tx`, once per `key`: the record it made or the action's answer.
async fn call(k: &Kernel, ctx: &Ctx, tx: &mut Tx, capability: &str, input: Value, key: String) -> Result<Doc> {
    let inv = Invocation::new(capability, input).key(key);
    Ok(k.call_tx(&crate::keys::handle_for(k, ctx)?, ctx, tx, &inv).await?.result.as_object().cloned().unwrap_or_default())
}

/// Asks Sign for the respondent's signature on `document`, in the response's transaction, and opens their page: one
/// request per response (the key `form-sign:{response}`), its link for an hour. Anything Sign refuses takes the whole
/// response back (the respondent is told to try again and nothing of it is kept); what is only a conflict is retried.
pub async fn start(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, resp: &Doc, document: &Document) -> Result<Started> {
    let rid = id(resp, "id").ok_or_else(|| Error::internal("response without id"))?;
    let email = s(resp, "respondent_email").ok_or_else(|| Error::field(form.email_question.as_deref().unwrap_or("respondent_email"), "is required to sign"))?;
    let statement = form.def.signature().map(|q| q.label.clone()).unwrap_or_default();
    let tomorrow = Utc::now().with_timezone(&zone(&sys.schema.timezone)).date_naive() + chrono::Duration::days(1);
    let values = json!({
        "title": format!("{} {}", form.title, s(resp, "number").unwrap_or_default()).trim(),
        "document": document.url,
        "signing_mode": "Sequential",
        "message": statement,
        "reference_entity": "FormResponse",
        "reference_id": rid.to_string(),
        "signers": [{"role": ROLE, "name": s(resp, "respondent_name").unwrap_or(email), "email": email, "signing_order": 1, "delivery": "Link"}],
        "verify_identity": "None",
        "expires_on": tomorrow.to_string(),
        "send_on_create": true,
    });
    let back = return_url(k, sys.tenant, &form.slug).await;
    let outcome = async {
        let made = call(k, sys, tx, CREATE, json!({"values": values}), format!("form-sign:{rid}")).await?;
        let request = id(&made, "id").ok_or_else(|| Error::internal("a sign request without an id"))?;
        let link = call(k, sys, tx, LINK, link_input(request, &back), format!("form-sign-link:{rid}")).await?;
        let url = link.get("url").and_then(Value::as_str).ok_or_else(|| Error::internal("a signing link without an address"))?.to_string();
        Ok::<_, Error>(Started { request, url })
    }
    .await;
    match outcome {
        Ok(started) => {
            let mut v = Doc::new();
            v.insert("signature_ref".into(), json!(started.request.to_string()));
            k.set_values_tx(sys, tx, "FormResponse", rid, v).await?;
            Ok(started)
        }
        Err(e) if e.is_retryable() => Err(e),
        Err(e) => {
            tracing::warn!(response = %rid, "forms: Sign refused the signature request: {e}");
            Err(Error::Unavailable("the signature cannot be asked for right now: nothing was kept, try again in a little while".into()))
        }
    }
}

/// Where Sign sends the respondent after they sign or decline: the form's own page, when the workspace has an https address
/// for it (Sign sends nobody anywhere else).
async fn return_url(k: &Kernel, tenant: Uuid, slug: &str) -> Option<String> {
    crate::site::page_link(k, tenant, slug, "?signed=1").await.ok().filter(|u| u.starts_with("https://"))
}

/// The `signing_link` call's input: the respondent's turn, for an hour, and the way back when there is one.
fn link_input(request: Uuid, back: &Option<String>) -> Value {
    let mut params = json!({"signer": ROLE, "minutes": LINK_MINUTES});
    if let Some(url) = back {
        params["return_url"] = json!(url);
    }
    json!({"id": request.to_string(), "params": params})
}

/// A repeated submit of a response still waiting for its signature gets a fresh signing link (one a minute at most): a lost
/// answer strands no one. A request that ended, or whose turn it is not, gives none.
pub async fn link_again(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, resp: &Doc) -> Result<Option<String>> {
    let (Some("Pending"), Some(request), Some(rid)) =
        (s(resp, "signature_status"), s(resp, "signature_ref").and_then(|r| r.parse::<Uuid>().ok()), id(resp, "id"))
    else {
        return Ok(None);
    };
    let back = return_url(k, sys.tenant, &form.slug).await;
    let key = format!("form-sign-link:{rid}:{}", Utc::now().timestamp() / 60);
    match call(k, sys, tx, LINK, link_input(request, &back), key).await {
        Ok(link) => Ok(link.get("url").and_then(Value::as_str).map(str::to_string)),
        Err(e) if e.is_retryable() => Err(e),
        Err(_) => Ok(None),
    }
}

/// A response set aside or deleted while it waits for its signature: the request is voided, so nobody signs for a
/// response that no longer counts. A request that already ended cannot be voided and is left as it is.
pub async fn withdraw(k: &Kernel, ctx: &Ctx, tx: &mut Tx, resp: &Doc) -> Result<()> {
    let (Some("Pending"), Some(request), Some(rid)) = (s(resp, "signature_status"), s(resp, "signature_ref"), id(resp, "id")) else { return Ok(()) };
    let input = json!({"id": request, "params": {"reason": "The response was set aside"}});
    match call(k, ctx, tx, VOID, input, format!("form-sign-void:{rid}")).await {
        Ok(_) => Ok(()),
        Err(e) if e.is_retryable() => Err(e),
        Err(e) => {
            tracing::warn!(response = %rid, "forms: the signature request could not be voided: {e}");
            Ok(())
        }
    }
}

/// What a Sign event does to the response it is about: `(sign topic, signature status)`.
fn ending(topic: &str) -> Option<&'static str> {
    match topic {
        "sign.request_completed" => Some("Signed"),
        // A request its sender withdrew, or that could not be sent, is one the respondent did not sign.
        "sign.request_declined" | "sign.request_voided" => Some("Declined"),
        "sign.request_expired" | "sign.request_failed" => Some("Expired"),
        _ => None,
    }
}

/// Whether the sink reads this topic.
pub fn is_ending(topic: &str) -> bool {
    ending(topic).is_some()
}

/// The end of a signature request about a response: the response moves once, forward only, and only when the request is
/// the one Forms made for it (another app's request about the same record changes nothing). A signed response gets
/// Sign's sealed file as its own copy. The response is followed up either way: its record and notices when signed, a
/// notice to the owner and no record when not.
pub async fn settle(k: &Kernel, ev: &Event) -> Result<()> {
    let Some(status) = ending(&ev.topic) else { return Ok(()) };
    let p = &ev.payload;
    let (Some("FormResponse"), Some(rid), Some(request)) = (
        p.get("reference_entity").and_then(Value::as_str),
        p.get("reference_id").and_then(Value::as_str).and_then(|v| v.parse::<Uuid>().ok()),
        p.get("request").and_then(Value::as_str),
    ) else {
        return Ok(());
    };
    let schema = k.registry.schema(ev.tenant_id).await?;
    if !schema.packages.iter().any(|p| p == PACKAGE) {
        return Ok(());
    }
    let sys = crate::engine(ev.tenant_id, schema);
    with_retry(|| async {
        let mut tx = k.db.tenant_tx(ev.tenant_id).await?;
        let row: Option<(Option<String>, Option<String>)> =
            sqlx::query_as("select signature_status, signature_ref from e_form_response where tenant_id = $1 and id = $2 for update")
                .bind(ev.tenant_id)
                .bind(rid)
                .fetch_optional(&mut *tx)
                .await?;
        // Not a response of ours, not the request made for it, or already settled: nothing moves.
        let Some((Some(state), Some(made))) = row else { return Ok(()) };
        if made != request || state != "Pending" {
            return Ok(());
        }
        let mut patch = Doc::new();
        patch.insert("signature_status".into(), json!(status));
        if status == "Signed"
            && let Some(file) = p.get("sealed_document").and_then(Value::as_str).and_then(|u| u.rsplit('/').next()).and_then(|f| f.parse::<Uuid>().ok())
        {
            let copy = k.copy_file(&sys, file, Some(("FormResponse", rid))).await?;
            patch.insert("signed_document".into(), copy.get("url").cloned().unwrap_or(Value::Null));
        }
        k.set_values_tx(&sys, &mut tx, "FormResponse", rid, patch).await?;
        crate::response::follow_up(k, &sys, &mut tx, rid).await?;
        tx.commit().await?;
        Ok(())
    })
    .await
}

/// The owner is told once that a response ended without its signature (the response made no record).
pub async fn tell_owner(sys: &Ctx, tx: &mut Tx, form: &FormView, resp: &Doc) -> Result<()> {
    let Some(owner) = form.owner.as_deref() else { return Ok(()) };
    let user: Option<Uuid> = sqlx::query_scalar("select id from app_user where tenant_id = $1 and lower(email::text) = lower($2) and is_active")
        .bind(sys.tenant)
        .bind(owner)
        .fetch_optional(&mut **tx)
        .await?;
    let (Some(user), Some(rid)) = (user, id(resp, "id")) else { return Ok(()) };
    let how = if s(resp, "signature_status") == Some("Expired") { "was not signed in time" } else { "was not signed" };
    let title: String = format!("A response to {} {how}", form.title).chars().take(200).collect();
    let body = format!("{}: no record was made from it.", s(resp, "number").unwrap_or_default());
    notify::send(tx, sys.tenant, user, &title, Some(&body), Some("FormResponse"), Some(rid)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(questions: Value) -> FormView {
        let doc = json!({"id": Uuid::now_v7().to_string(), "title": "T", "slug": "t", "status": "Published", "access": "Public", "email_question": "mail",
                         "questions": questions});
        FormView::from_doc(doc.as_object().cloned().unwrap(), chrono_tz::UTC).unwrap()
    }

    #[test]
    fn a_signature_is_one_question_after_the_others_and_always_asked() {
        let mail = json!({"key": "mail", "label": "Email", "question_type": "email", "required": true});
        let sig = json!({"key": "sig", "label": "I agree", "question_type": "signature"});
        let more = json!({"key": "more", "label": "More", "question_type": "short_text"});
        let fields = |q: Value| view(q).def_errors.iter().map(|e| (e.field.clone(), e.row.clone())).collect::<Vec<_>>();
        assert!(fields(json!([mail, more, sig])).is_empty());
        assert_eq!(fields(json!([mail, sig, more])), [("question_type".to_string(), Some(("questions".to_string(), 1)))]);
        let again = json!({"key": "again", "label": "Again", "question_type": "signature"});
        assert_eq!(fields(json!([mail, sig, again])), [("question_type".to_string(), Some(("questions".to_string(), 2)))]);
        let cond = json!({"key": "sig", "label": "I agree", "question_type": "signature", "visible_if": "answers.mail == 'x'"});
        assert_eq!(fields(json!([mail, cond])), [("visible_if".to_string(), Some(("questions".to_string(), 1)))]);
        assert!(!view(json!([mail, sig])).def.signature().unwrap().kind.answerable(), "a signature has no answer of its own");
    }

    #[test]
    fn a_jump_or_ending_before_the_signature_leaves_it_out() {
        let form = view(json!([
            {"key": "mail", "label": "Email", "question_type": "email", "required": true},
            {"key": "age", "label": "Age", "question_type": "number"},
            {"key": "minor", "label": "Too young", "question_type": "ending", "visible_if": "answers.age < 18"},
            {"key": "sig", "label": "I agree", "question_type": "signature"}]));
        assert!(form.def_errors.is_empty(), "{:?}", form.def_errors);
        let asked = |age: i64| {
            let raw = json!({"mail": "a@example.test", "age": age}).as_object().cloned().unwrap();
            let sub = crate::answers::evaluate(&form.def, &raw, &crate::answers::Env::new(chrono_tz::UTC)).unwrap_or_else(|e| panic!("{e:?}"));
            super::asked(&form, &sub)
        };
        assert!(asked(30), "reached");
        assert!(!asked(10), "the form ended before it");
    }

    #[test]
    fn a_request_that_ended_moves_the_response_only_forward_to_what_it_says() {
        assert_eq!(ending("sign.request_completed"), Some("Signed"));
        assert_eq!(ending("sign.request_declined"), Some("Declined"));
        assert_eq!(ending("sign.request_voided"), Some("Declined"));
        assert_eq!(ending("sign.request_expired"), Some("Expired"));
        assert_eq!(ending("sign.request_failed"), Some("Expired"));
        assert_eq!(ending("sign.request_sent"), None);
        assert!(!is_ending("FormResponse.created"));
    }
}
