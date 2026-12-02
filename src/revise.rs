//! A respondent changes their response by the link they got after sending (`allow_edit`): the same checks as a new
//! response, the answers replaced kept as a revision, a quiz graded again, the ending chosen again. A record already
//! made from the response is not changed, and the receipt says so.

use crate::answers::{self, evaluate, grade, instant_value, zone};
use crate::form::{FormView, OnePer};
use chrono::{DateTime, Utc};
use ferrum_domain::util::s;
use ferrum_kernel::value::decimal_value;
use ferrum_kernel::{Ctx, Doc, Error, Kernel, Result, with_retry};
use serde_json::{Map, Value, json};
use uuid::Uuid;

/// Whether a response may still be changed by its link: the form allows it (`Until Closed`: while it is Published;
/// `For Days`: until that many days after it was sent), and it is not spam.
pub fn editable(form: &FormView, resp: &Doc, now: DateTime<Utc>) -> Result<()> {
    let closed = || Error::Forbidden("this response can no longer be changed".into());
    if s(resp, "status") == Some("Spam") {
        return Err(closed());
    }
    match form.text("allow_edit") {
        Some("Until Closed") if form.status == "Published" => Ok(()),
        Some("For Days") => {
            let days = form.doc.get("edit_days").and_then(Value::as_i64).unwrap_or(1).clamp(1, 365);
            let sent = s(resp, "submitted_at").and_then(|v| DateTime::parse_from_rfc3339(v).ok()).map(|d| d.with_timezone(&Utc));
            if sent.is_some_and(|t| now < t + chrono::Duration::days(days)) { Ok(()) } else { Err(closed()) }
        }
        _ => Err(closed()),
    }
}

/// A respondent's change to their response at `revision`, checked as a new response is: the answers they replace are
/// kept as a revision, a quiz is graded again, the ending is chosen again. Under the response's row lock, so of two
/// changes at once one wins and the other is told the response changed. A record already made from it is not changed.
pub async fn revise(k: &Kernel, sys: &Ctx, form: &FormView, rid: Uuid, revision: i64, raw: &Map<String, Value>) -> Result<Doc> {
    let sub = evaluate(&form.def, raw, &answers::Env::new(zone(&sys.schema.timezone))).map_err(Error::Validation)?;
    with_retry(|| async {
        let mut tx = k.db.tenant_tx(sys.tenant).await?;
        let stored: Option<i64> =
            sqlx::query_scalar("select coalesce(revision, 0)::bigint from e_form_response where tenant_id = $1 and id = $2 and form = $3 for update")
                .bind(sys.tenant)
                .bind(rid)
                .bind(form.id)
                .fetch_optional(&mut *tx)
                .await?;
        let stored = stored.ok_or_else(|| Error::NotFound("response".into()))?;
        if stored != revision {
            return Err(Error::Conflict("this response was changed elsewhere since you opened it: reload to see it".into()));
        }
        let resp = k.get_tx(sys, &mut tx, "FormResponse", rid, false).await?;
        editable(form, &resp, Utc::now())?;
        if form.one_per == Some(OnePer::Email)
            && let Some(key) = &form.email_question
            && resp.get("answers").and_then(|a| a.get(key)) != sub.answers.get(key)
        {
            return Err(Error::field(key, "is the address this response is kept under: it cannot be changed"));
        }
        let mut revisions: Vec<Value> = resp.get("revisions").and_then(Value::as_array).cloned().unwrap_or_default();
        revisions.push(json!({"answers": resp.get("answers"), "score": resp.get("score"), "replaced_at": instant_value(Utc::now())}));
        let mut patch = Doc::new();
        patch.insert("answers".into(), Value::Object(sub.answers.clone()));
        patch.insert("ending".into(), json!(sub.ending));
        patch.insert("revision".into(), json!(stored + 1));
        patch.insert("edited_at".into(), json!(instant_value(Utc::now())));
        // The survey's score is read again, and the caller who asked is told the answer changed (the next revision).
        let score = crate::invitation::metric(form, &sub.answers);
        patch.insert("metric_score".into(), score.map_or(Value::Null, decimal_value));
        patch.insert("revisions".into(), Value::Array(revisions));
        if form.quiz {
            let g = grade(&form.def, &sub, form.passing_score);
            patch.insert("score".into(), decimal_value(g.score));
            patch.insert("max_score".into(), decimal_value(g.max));
            patch.insert("quiz_result".into(), json!(g.passed.map(|p| if p { "Passed" } else { "Failed" })));
        }
        let invite = crate::invitation::of_response(k, sys, &mut tx, &resp).await?;
        let saved = k.update_tx(sys, &mut tx, "FormResponse", rid, patch, None).await?;
        if let Some(inv) = &invite {
            crate::invitation::announce(&mut tx, sys.tenant, form, inv, rid, stored + 1, score).await?;
        }
        tx.commit().await?;
        Ok(saved)
    })
    .await
}

/// The response an edit link names, read for its respondent: the answers to change and the revision they are at.
/// Refused (404) when it is of another form, and (403) when the window is closed.
pub async fn open(k: &Kernel, sys: &Ctx, form: &FormView, rid: Uuid) -> Result<Doc> {
    let mut tx = k.db.tenant_tx(sys.tenant).await?;
    let resp = k.get_tx(sys, &mut tx, "FormResponse", rid, false).await.map_err(|_| Error::NotFound("response".into()))?;
    tx.commit().await?;
    if ferrum_domain::util::id(&resp, "form") != Some(form.id) {
        return Err(Error::NotFound("response".into()));
    }
    editable(form, &resp, Utc::now())?;
    Ok(resp)
}

/// What the respondent is shown of a response to change.
pub fn view(resp: &Doc) -> Value {
    json!({"answers": resp.get("answers"), "revision": resp.get("revision").and_then(Value::as_i64).unwrap_or(0), "number": resp.get("number"),
           "edited_at": resp.get("edited_at")})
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
    fn the_window_is_the_forms_to_say() {
        let sent = Utc::now() - chrono::Duration::days(3);
        let resp = json!({"status": "New", "submitted_at": instant_value(sent)}).as_object().cloned().unwrap();
        let now = Utc::now();
        assert!(editable(&form(json!({"allow_edit": "No"})), &resp, now).is_err());
        assert!(editable(&form(json!({"allow_edit": "Until Closed"})), &resp, now).is_ok());
        assert!(editable(&form(json!({"allow_edit": "Until Closed", "status": "Closed"})), &resp, now).is_err());
        assert!(editable(&form(json!({"allow_edit": "For Days", "edit_days": 7})), &resp, now).is_ok());
        assert!(editable(&form(json!({"allow_edit": "For Days", "edit_days": 2})), &resp, now).is_err());
        let spam = json!({"status": "Spam", "submitted_at": instant_value(sent)}).as_object().cloned().unwrap();
        assert!(editable(&form(json!({"allow_edit": "Until Closed"})), &spam, now).is_err());
    }
}
