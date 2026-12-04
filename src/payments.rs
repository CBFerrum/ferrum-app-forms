//! A payment question (package `forms_payments`): the respondent pays after sending their answers. The amount is worked
//! out on the server (a fixed amount, or a calculated question's exact value: a client never sends it), the response is
//! written Pending and Payments is asked for the payment in the same transaction, through Payments' declared operations
//! (`uses`, Forms' vault handle: `keys::handle_for`). The respondent is sent to Payments' own page (`pay_url`). Nothing
//! follows the response (its record, its notices) until the money is taken. Payments' events are hints: each is claimed
//! once, then the payment is READ and the response moved by what it says now; upkeep reads the payments it waits for, so
//! a lost event changes nothing. Money that lands after the payment ended is Payments' to return, never Forms'.

use crate::answers::Submission;
use crate::form::FormView;
use crate::model::Kind;
use chrono::{Duration, Utc};
use ferrum_domain::util::{id, money, s};
use ferrum_kernel::capability::Invocation;
use ferrum_kernel::outbox::{self, Event};
use ferrum_kernel::{Ctx, Doc, Error, Kernel, Result, Tx, notify, with_retry};
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{Value, json};
use uuid::Uuid;

/// The connector package: present where both Forms and Payments are installed.
pub const PACKAGE: &str = "forms_payments";
/// Payments' operations Forms uses, each declared in the connector's package (`uses`).
const CREATE: &str = "payments.payment_intent.create";
const READ: &str = "payments.payment_intent.read";
const VOID: &str = "payments.payment_intent.void";
const ACCOUNT: &str = "payments.payment_account.read";
/// Who claims Payments' events here (`outbox::first_time`).
const CONSUMER: &str = "forms.payments";
/// What Forms tells Payments a payment is for (one live payment of each purpose per record).
const PURPOSE: &str = "form";
/// Responses read by upkeep in one round, and how old a Pending response is before upkeep reads its payment.
const RECHECK_BATCH: i64 = 200;
const RECHECK_AFTER_MINUTES: i64 = 10;

/// What the respondent is handed: Payments' own page.
pub struct Started {
    pub payment: Uuid,
    pub url: String,
}

/// Payments' operation `capability` on `input`, as Forms, in `tx`, once per `key` (none for a read): the record it made or
/// read, or the action's answer.
async fn call(k: &Kernel, ctx: &Ctx, tx: &mut Tx, capability: &str, input: Value, key: Option<String>) -> Result<Doc> {
    let mut inv = Invocation::new(capability, input);
    if let Some(key) = key {
        inv = inv.key(key);
    }
    Ok(k.call_tx(&crate::keys::handle_for(k, ctx)?, ctx, tx, &inv).await?.result.as_object().cloned().unwrap_or_default())
}

/// The payment account a form's payment question is paid through (the connector's field on `Form`).
fn account_of(form: &FormView) -> Option<Uuid> {
    id(&form.doc, "fpay_account")
}

/// Why a form with a payment question cannot be published or answered here, when it cannot.
pub fn unavailable(ctx: &Ctx, form: &FormView) -> Option<String> {
    if !ctx.schema.packages.iter().any(|p| p == PACKAGE) {
        return Some("a payment question needs the Payments app and Forms' Payments connector (forms_payments) installed".into());
    }
    if account_of(form).is_none() {
        return Some("a payment question needs a payment account: choose one in the form's settings".into());
    }
    None
}

/// What the public page says when the form's payment account cannot take a payment from an unnamed payer.
pub const CANNOT_PAY: &str = "this form cannot take payment right now";

/// What is wrong with the form's payment account for a payer the form does not name, read through Payments' declared read:
/// it cannot be read, it is switched off, or it has no customer for payers nobody names (a form names none, and Payments
/// refuses such a payment). `None`: it can take the payment. The form takes its currency from the account, so there is no
/// currency of the form's own to disagree with.
pub async fn account_problem(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView) -> Result<Option<String>> {
    let Some(account) = account_of(form) else { return Ok(None) };
    let acct = match call(k, sys, tx, ACCOUNT, json!({"id": account.to_string()}), None).await {
        Ok(a) => a,
        Err(e) if e.is_retryable() => return Err(e),
        Err(_) => return Ok(Some("the payment account chosen cannot be read: choose another".into())),
    };
    let name = s(&acct, "account_name").unwrap_or("chosen").to_string();
    Ok(if acct.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
        Some(format!("the payment account {name} is switched off"))
    } else if id(&acct, "default_customer").is_none() {
        Some(format!("the payment account {name} has no customer for payers a form does not name: set its Customer When None Is Named"))
    } else {
        None
    })
}

/// The page found the form's payment account unable to take a payment: its owner is told once (in-app), not each respondent.
pub async fn account_broken(sys: &Ctx, tx: &mut Tx, form: &FormView, why: &str) -> Result<()> {
    let claim = format!("pay-account:{}", account_of(form).map(|a| a.to_string()).unwrap_or_default());
    let fresh = sqlx::query("insert into forms_claim (tenant_id, form_id, claim) values ($1, $2, $3) on conflict do nothing")
        .bind(sys.tenant)
        .bind(form.id)
        .bind(&claim)
        .execute(&mut **tx)
        .await?
        .rows_affected()
        == 1;
    if fresh {
        let title = format!("{} cannot take payment", form.title);
        notify_owner(sys, tx, form, "Form", form.id, &title, why).await?;
    }
    Ok(())
}

/// Whether this submission reaches the form's payment question (a jump to an ending may leave it out).
pub fn asked(form: &FormView, sub: &Submission) -> bool {
    form.def.questions.iter().zip(&sub.visible).any(|(q, shown)| q.kind == Kind::Payment && *shown)
}

/// What the respondent owes for this submission: none when the question is not reached or the amount is nothing. A fixed
/// amount, or the exact value `evaluate` made of the calculated question that gives it; never anything the client sent.
pub fn amount(form: &FormView, sub: &Submission) -> Result<Option<Decimal>> {
    if !asked(form, sub) {
        return Ok(None);
    }
    let q = form.def.payment().ok_or_else(|| Error::internal("a payment without its question"))?;
    let due = match (&q.amount, &q.amount_question) {
        (Some(a), _) => *a,
        (None, Some(key)) => sub.answers.get(key).and_then(Value::as_str).and_then(|t| t.parse::<Decimal>().ok()).unwrap_or(Decimal::ZERO),
        (None, None) => return Err(Error::internal("a payment question without an amount")),
    };
    if due < Decimal::ZERO {
        return Err(Error::field(&q.key, "the amount to pay cannot be less than nothing"));
    }
    Ok((due > Decimal::ZERO).then_some(due))
}

/// Asks Payments for the respondent's payment, in the response's transaction, and returns its page: one payment per
/// response (the key `form-pay:{response}`), open for the form's minutes or as long as the provider needs, if longer. A
/// sum that rounds to nothing in the account's currency asks for no payment (`None`: the caller clears the status). Anything
/// Payments refuses takes the whole response back (the respondent is told to try again and nothing is kept).
pub async fn start(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, resp: &Doc, due: Decimal) -> Result<Option<Started>> {
    let rid = id(resp, "id").ok_or_else(|| Error::internal("response without id"))?;
    let account = account_of(form).ok_or_else(|| Error::internal("a payment without its account"))?;
    // The page checked the account when it was opened (and told the owner); one that broke since is refused the same way.
    if account_problem(k, sys, tx, form).await?.is_some() {
        return Err(Error::Unavailable(CANNOT_PAY.into()));
    }
    let outcome = async {
        let acct = call(k, sys, tx, ACCOUNT, json!({"id": account.to_string()}), None).await?;
        let currency = match id(&acct, "currency") {
            Some(c) => Some(k.get_tx(sys, tx, "Currency", c, false).await?),
            None => None,
        };
        let precision = currency.as_ref().and_then(|c| c.get("precision").and_then(Value::as_i64)).unwrap_or(2).clamp(0, 6) as u32;
        let code = currency.as_ref().and_then(|c| s(c, "code")).unwrap_or_default().to_string();
        let due = due.round_dp_with_strategy(precision, RoundingStrategy::MidpointAwayFromZero);
        if due <= Decimal::ZERO {
            return Ok::<_, Error>(None);
        }
        let minutes = form.doc.get("payment_minutes").and_then(Value::as_i64).unwrap_or(60).max(5);
        let page = minutes.max(acct.get("min_page_minutes").and_then(Value::as_i64).unwrap_or(0));
        let expires = Utc::now() + Duration::minutes(page);
        let title: String = format!("{} {}", form.title, s(resp, "number").unwrap_or_default()).trim().chars().take(200).collect();
        let mut values = json!({
            "account": account.to_string(), "amount": money(due), "description": title,
            "payer_email": resp.get("respondent_email"), "payer_name": resp.get("respondent_name"),
            "source_entity": "FormResponse", "source_id": rid.to_string(), "purpose": PURPOSE,
            "expires_at": expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        });
        // Back to the form's page when it is paid, where the workspace has an https address for it (Payments sends the payer
        // nowhere else; without one the payer stays on the payment page).
        if let Ok(back) = crate::site::page_link(k, sys.tenant, &form.slug, "?paid=1").await
            && back.starts_with("https://")
        {
            values["return_url"] = json!(back);
        }
        let made = call(k, sys, tx, CREATE, json!({"values": values}), Some(format!("form-pay:{rid}"))).await?;
        let (Some(payment), Some(url)) = (id(&made, "id"), s(&made, "pay_url").map(str::to_string)) else {
            return Err(Error::internal("Payments answered without its payment page"));
        };
        let mut v = Doc::new();
        v.insert("payment_ref".into(), json!(payment.to_string()));
        v.insert("payment_amount".into(), money(due));
        v.insert("payment_currency".into(), json!(code));
        k.set_values_tx(sys, tx, "FormResponse", rid, v).await?;
        Ok(Some(Started { payment, url }))
    }
    .await;
    match outcome {
        Ok(started) => Ok(started),
        Err(e) if e.is_retryable() => Err(e),
        Err(e) => {
            tracing::warn!(response = %rid, "forms: Payments refused the payment: {e}");
            Err(Error::Unavailable("payments cannot be taken right now: nothing was kept, try again in a little while".into()))
        }
    }
}

/// The code of the currency a form's payment is asked in (its payment account's), for the page's words "You pay …".
pub async fn currency(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView) -> Result<Option<String>> {
    let Some(account) = account_of(form).filter(|_| sys.schema.packages.iter().any(|p| p == PACKAGE)) else { return Ok(None) };
    let acct = match call(k, sys, tx, ACCOUNT, json!({"id": account.to_string()}), None).await {
        Ok(a) => a,
        Err(e) if e.is_retryable() => return Err(e),
        Err(_) => return Ok(None),
    };
    let Some(c) = id(&acct, "currency") else { return Ok(None) };
    Ok(k.get_tx(sys, tx, "Currency", c, false).await.ok().and_then(|c| s(&c, "code").map(str::to_string)))
}

/// A repeated submit of a response still waiting for its money gets the same payment page again (no second payment).
pub async fn link_again(k: &Kernel, sys: &Ctx, tx: &mut Tx, resp: &Doc) -> Result<Option<String>> {
    let (Some("Pending"), Some(payment)) = (s(resp, "payment_status"), s(resp, "payment_ref")) else { return Ok(None) };
    match call(k, sys, tx, READ, json!({"id": payment}), None).await {
        Ok(p) => Ok(s(&p, "pay_url").map(str::to_string)),
        Err(e) if e.is_retryable() => Err(e),
        Err(_) => Ok(None),
    }
}

/// A response set aside or deleted while it waits for its money: the payment is voided, so nobody pays for a response
/// that no longer counts. A refusal that is not a conflict (it ended already) is left as it is.
pub async fn withdraw(k: &Kernel, ctx: &Ctx, tx: &mut Tx, resp: &Doc) -> Result<()> {
    let (Some("Pending"), Some(payment), Some(rid)) = (s(resp, "payment_status"), s(resp, "payment_ref"), id(resp, "id")) else { return Ok(()) };
    let input = json!({"id": payment, "params": {"reason": "The response was set aside"}});
    match call(k, ctx, tx, VOID, input, Some(format!("form-pay-void:{rid}"))).await {
        Ok(_) => Ok(()),
        Err(e) if e.is_retryable() => Err(e),
        Err(e) => {
            tracing::warn!(response = %rid, "forms: the payment could not be voided: {e}");
            Ok(())
        }
    }
}

/// Moves response `rid` (its row locked by the caller) by what its payment says now. Forward only: `Failed` and `Expired`
/// are final (money that lands later is returned by Payments); a payment taken back by the provider after `Paid` makes the
/// response wait for the money again, and the owner is told. When it moved, the response is followed up in this transaction.
async fn apply(k: &Kernel, sys: &Ctx, tx: &mut Tx, rid: Uuid, state: &str, payment: &str) -> Result<()> {
    let p = call(k, sys, tx, READ, json!({"id": payment}), None).await?;
    let next = match (state, s(&p, "status").unwrap_or_default()) {
        ("Pending", "Captured") => "Paid",
        ("Pending", "Failed") => "Failed",
        ("Pending", "Expired" | "Voided") => "Expired",
        ("Paid", "Processing") => "Pending",
        _ => return Ok(()),
    };
    let mut v = Doc::new();
    v.insert("payment_status".into(), json!(next));
    k.set_values_tx(sys, tx, "FormResponse", rid, v).await?;
    if next == "Pending" {
        let resp = k.get_tx(sys, tx, "FormResponse", rid, false).await?;
        let form = crate::form::FormView::from_doc(
            k.get_tx(sys, tx, "Form", id(&resp, "form").ok_or_else(|| Error::internal("response without form"))?, false).await?,
            crate::answers::zone(&sys.schema.timezone),
        )?;
        let title = format!("The payment of response {} was taken back by the provider", s(&resp, "number").unwrap_or_default());
        notify_owner(sys, tx, &form, "FormResponse", rid, &title, "It waits for the money again.").await?;
        return Ok(());
    }
    crate::response::follow_up(k, sys, tx, rid).await
}

/// The sink of Payments' events about forms: claimed once, then the payment read. An event of another payment moves nothing.
pub async fn settle(k: &Kernel, ev: &Event) -> Result<()> {
    let p = &ev.payload;
    let ours = p.get("source_entity").and_then(Value::as_str) == Some("FormResponse") && p.get("purpose").and_then(Value::as_str) == Some(PURPOSE);
    let topic = ev.topic.strip_prefix("payments.").unwrap_or_default();
    if !ours || !matches!(topic, "intent_captured" | "intent_capture_reversed" | "intent_failed" | "intent_expired" | "intent_voided") {
        return Ok(());
    }
    let (Some(rid), Some(intent)) = (p.get("source_id").and_then(Value::as_str).and_then(|v| v.parse::<Uuid>().ok()), p.get("intent").and_then(Value::as_str))
    else {
        return Ok(());
    };
    let schema = k.registry.schema(ev.tenant_id).await?;
    if !schema.packages.iter().any(|p| p == PACKAGE) {
        return Ok(());
    }
    let sys = crate::engine(ev.tenant_id, schema);
    with_retry(|| async {
        let mut tx = k.db.tenant_tx(ev.tenant_id).await?;
        if outbox::first_time(&mut tx, ev.tenant_id, CONSUMER, ev.id).await? {
            let row: Option<(Option<String>, Option<String>)> =
                sqlx::query_as("select payment_status, payment_ref from e_form_response where tenant_id = $1 and id = $2 for update")
                    .bind(ev.tenant_id)
                    .bind(rid)
                    .fetch_optional(&mut *tx)
                    .await?;
            // Not a response of ours, or another payment's event: nothing moves.
            if let Some((Some(state), Some(made))) = row
                && made == intent
            {
                apply(k, &sys, &mut tx, rid, &state, &made).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    })
    .await
}

/// Upkeep: the payments of responses still waiting are read, so an event that was lost changes nothing.
pub async fn recheck(k: &Kernel, sys: &Ctx) -> Result<u64> {
    if !sys.schema.packages.iter().any(|p| p == PACKAGE) {
        return Ok(0);
    }
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    let waiting: Vec<Uuid> = sqlx::query_scalar(
        "select id from e_form_response where tenant_id = $1 and payment_status = 'Pending' and payment_ref is not null \
         and created_at < now() - make_interval(mins => $2::int) order by created_at limit $3",
    )
    .bind(sys.tenant)
    .bind(RECHECK_AFTER_MINUTES as i32)
    .bind(RECHECK_BATCH)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut moved = 0;
    for rid in waiting {
        let mut tx = k.db.tenant_tx(sys.tenant).await?;
        let row: Option<(Option<String>, Option<String>)> =
            sqlx::query_as("select payment_status, payment_ref from e_form_response where tenant_id = $1 and id = $2 for update skip locked")
                .bind(sys.tenant)
                .bind(rid)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some((Some(state), Some(payment))) = row {
            apply(k, sys, &mut tx, rid, &state, &payment).await?;
            moved += 1;
        }
        tx.commit().await?;
    }
    Ok(moved)
}

/// A notice to the form's owner about a response.
async fn notify_owner(sys: &Ctx, tx: &mut Tx, form: &FormView, entity: &str, record: Uuid, title: &str, body: &str) -> Result<()> {
    let Some(owner) = form.owner.as_deref() else { return Ok(()) };
    let user: Option<Uuid> = sqlx::query_scalar("select id from app_user where tenant_id = $1 and lower(email::text) = lower($2) and is_active")
        .bind(sys.tenant)
        .bind(owner)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(user) = user else { return Ok(()) };
    let title: String = title.chars().take(200).collect();
    notify::send(tx, sys.tenant, user, &title, Some(body), Some(entity), Some(record)).await?;
    Ok(())
}

/// The owner is told once that a response ended without its money (the response made no record).
pub async fn tell_owner(sys: &Ctx, tx: &mut Tx, form: &FormView, resp: &Doc) -> Result<()> {
    let Some(rid) = id(resp, "id") else { return Ok(()) };
    let title = format!("Response {} to {} was not paid", s(resp, "number").unwrap_or_default(), form.title);
    notify_owner(sys, tx, form, "FormResponse", rid, &title, "Nothing was made from it.").await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::answers::{Env, evaluate};

    fn form(questions: Value) -> FormView {
        let doc = json!({"id": Uuid::now_v7().to_string(), "title": "T", "slug": "t", "status": "Published", "access": "Public", "questions": questions,
                         "fpay_account": Uuid::now_v7().to_string()});
        FormView::from_doc(doc.as_object().cloned().unwrap(), chrono_tz::UTC).unwrap()
    }

    #[test]
    fn the_amount_is_the_servers_exact_value_and_never_less_than_nothing() {
        let qty = json!({"key": "qty", "label": "Quantity", "question_type": "number"});
        let total = json!({"key": "total", "label": "Total", "question_type": "calculated", "formula": "[qty] * 250.25"});
        let f = form(json!([qty, total, {"key": "pay", "label": "Your order", "question_type": "payment", "amount_question": "total"}]));
        assert!(f.def_errors.is_empty(), "{:?}", f.def_errors);
        let sub = |qty: i64| evaluate(&f.def, json!({"qty": qty}).as_object().unwrap(), &Env::new(chrono_tz::UTC)).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(amount(&f, &sub(3)).unwrap().map(|a| a.to_string()), Some("750.75".to_string()));
        assert_eq!(amount(&f, &sub(0)).unwrap(), None, "nothing to pay is no payment");
        let fixed = form(json!([qty, {"key": "pay", "label": "Fee", "question_type": "payment", "amount": "99.9"}]));
        let raw = json!({"qty": 1});
        let s = evaluate(&fixed.def, raw.as_object().unwrap(), &Env::new(chrono_tz::UTC)).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(amount(&fixed, &s).unwrap().map(|a| a.to_string()), Some("99.9".to_string()));
    }
}
