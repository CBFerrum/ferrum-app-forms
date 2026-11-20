//! Drafts on the server: a respondent who may save ("Save and finish later") keeps their answers in a `FormDraft` and
//! comes back by a link holding its secret, which is kept only hashed. A draft is not a response: it is checked answer
//! by answer (an invalid one is dropped, files are never kept), it expires after Forms Settings' days, and it goes when
//! the response is sent. Two tabs saving one draft are told apart by its revision.

use crate::answers::{self, zone};
use crate::form::FormView;
use crate::model::MAX_QUESTIONS;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, Utc};
use ferrum_domain::util::s;
use ferrum_kernel::messages::{self, Message, Recipient};
use ferrum_kernel::{Ctx, Doc, Error, Kernel, Result, Tx};
use rand::Rng;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// A resume token: the draft's id and 32 random bytes.
pub struct Resume {
    pub draft: Uuid,
    pub secret: [u8; 32],
}

impl Resume {
    fn new(draft: Uuid) -> Resume {
        let mut secret = [0u8; 32];
        rand::rng().fill(&mut secret);
        Resume { draft, secret }
    }

    pub fn token(&self) -> String {
        URL_SAFE_NO_PAD.encode([self.draft.as_bytes().as_slice(), &self.secret].concat())
    }

    pub fn read(token: &str) -> Option<Resume> {
        let raw = URL_SAFE_NO_PAD.decode(token.trim()).ok()?;
        if raw.len() != 48 {
            return None;
        }
        Some(Resume { draft: Uuid::from_slice(&raw[..16]).ok()?, secret: raw[16..].try_into().ok()? })
    }

    fn hash(&self) -> String {
        hex::encode(Sha256::digest(self.secret))
    }
}

/// Whether two hex digests are equal, in constant time.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The answers a draft keeps: each known answer the respondent sends, checked alone; invalid ones and files dropped.
pub fn kept_answers(form: &FormView, raw: &Map<String, Value>, tz: chrono_tz::Tz) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in raw.iter().take(MAX_QUESTIONS) {
        let Some(q) = form.def.question(k).filter(|q| q.kind.sent() && q.kind != crate::model::Kind::File) else { continue };
        if let Ok(Some((v, _))) = answers::normalize(q, v, tz) {
            out.insert(k.clone(), v);
        }
    }
    out
}

/// A draft as its link reads it: the answers, the page and the revision, while it lasts.
pub async fn load(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, token: &str) -> Result<Doc> {
    let gone = || Error::NotFound("this link has expired: start the form again".into());
    let r = Resume::read(token).ok_or_else(gone)?;
    let row: Option<(Uuid, String)> =
        sqlx::query_as("select form, token_hash from e_form_draft where tenant_id = $1 and id = $2 and expires_at > now()")
            .bind(sys.tenant)
            .bind(r.draft)
            .fetch_optional(&mut **tx)
            .await?;
    match row {
        Some((f, hash)) if f == form.id && same(&hash, &r.hash()) => k.get_tx(sys, tx, "FormDraft", r.draft, false).await,
        _ => Err(gone()),
    }
}

/// What a saved draft answers: its id-and-secret link (only when it was made now), and its revision.
pub struct Saved {
    pub resume: Option<String>,
    pub revision: i64,
}

/// Saves a draft in `tx`: a new one, or the one `token` names at `revision` (409 when another tab saved it since).
pub async fn save(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, token: Option<&str>, revision: i64, body: Doc, days: i64) -> Result<Saved> {
    let expires = answers::instant_value(Utc::now() + Duration::days(days.clamp(1, 365)));
    let Some(token) = token else {
        let id = Uuid::now_v7();
        let r = Resume::new(id);
        let mut doc = body;
        doc.insert("id".into(), json!(id.to_string()));
        doc.insert("form".into(), json!(form.id.to_string()));
        doc.insert("token_hash".into(), json!(r.hash()));
        doc.insert("revision".into(), json!(1));
        doc.insert("expires_at".into(), json!(expires));
        k.insert_tx(sys, tx, "FormDraft", doc).await?;
        return Ok(Saved { resume: Some(r.token()), revision: 1 });
    };
    let gone = || Error::NotFound("this link has expired: start the form again".into());
    let r = Resume::read(token).ok_or_else(gone)?;
    let row: Option<(Uuid, String, i64)> = sqlx::query_as(
        "select form, token_hash, coalesce(revision, 1)::bigint from e_form_draft where tenant_id = $1 and id = $2 and expires_at > now() for update",
    )
    .bind(sys.tenant)
    .bind(r.draft)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((f, hash, stored)) = row.filter(|(f, hash, _)| *f == form.id && same(hash, &r.hash())) else { return Err(gone()) };
    let _ = f;
    let _ = hash;
    if stored != revision {
        return Err(Error::Conflict("these answers were changed in another tab or window: reload to see them".into()));
    }
    let mut patch = body;
    patch.insert("revision".into(), json!(stored + 1));
    patch.insert("expires_at".into(), json!(expires));
    k.set_values_tx(sys, tx, "FormDraft", r.draft, patch).await?;
    Ok(Saved { resume: None, revision: stored + 1 })
}

/// Deletes the draft `token` names, in the response's transaction (a draft of another form, or a wrong secret, is left).
pub async fn spend(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: Uuid, token: &str) -> Result<()> {
    let Some(r) = Resume::read(token) else { return Ok(()) };
    let row: Option<(Uuid, String)> = sqlx::query_as("select form, token_hash from e_form_draft where tenant_id = $1 and id = $2 for update")
        .bind(sys.tenant)
        .bind(r.draft)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some((f, hash)) = row
        && f == form
        && same(&hash, &r.hash())
    {
        k.delete_tx(sys, tx, "FormDraft", r.draft, None).await?;
    }
    Ok(())
}

/// Mails the link to finish to `email`, at most once a day per address and form (the autoresponse's throttle, under
/// its own name), in `tx`. `link` is the page's address with the resume token, made before the transaction. Whether
/// it went.
pub async fn mail_link(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, email: &str, link: String, key: &[u8], days: i64) -> Result<bool> {
    let fresh = sqlx::query(
        "insert into forms_autoresponse (tenant_id, form_id, address_hash) values ($1, $2, $3) \
         on conflict (tenant_id, form_id, address_hash) do update set sent_at = now() \
         where forms_autoresponse.sent_at < now() - interval '1 day'",
    )
    .bind(sys.tenant)
    .bind(form.id)
    .bind(crate::token::address_hash(key, form.id, &format!("resume:{email}")))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if fresh == 0 {
        return Ok(false);
    }
    let mut values = Map::new();
    values.insert("form_title".into(), json!(form.title));
    values.insert("link".into(), json!(link));
    values.insert("expires_on".into(), json!((Utc::now() + Duration::days(days.clamp(1, 365))).date_naive().to_string()));
    let m = Message { template: "forms.resume_link".into(), to: vec![Recipient::address(email)], values, secret: vec!["link".into()], ..Default::default() };
    messages::send(k, tx, sys, &m).await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_links_hold_the_draft_and_a_secret_kept_hashed() {
        let r = Resume::new(Uuid::now_v7());
        let back = Resume::read(&r.token()).unwrap();
        assert_eq!((back.draft, back.secret), (r.draft, r.secret));
        assert_eq!(r.hash().len(), 64);
        assert!(!r.token().contains(&r.hash()));
        assert!(Resume::read("short").is_none() && Resume::read(&"A".repeat(64)).is_none());
        assert!(same("ab", "ab") && !same("ab", "ac") && !same("ab", "abc"));
    }
}

// (to merge above the tests module)
/// Mails the link to finish to `email`, at most once a day per address and form (the autoresponse's throttle, under
/// its own name), in `tx`. Whether it went.
pub async fn mail_link(k: &Kernel, sys: &Ctx, tx: &mut Tx, form: &FormView, email: &str, resume: &str, key: &[u8], days: i64) -> Result<bool> {
    let fresh = sqlx::query(
        "insert into forms_autoresponse (tenant_id, form_id, address_hash) values ($1, $2, $3) \
         on conflict (tenant_id, form_id, address_hash) do update set sent_at = now() \
         where forms_autoresponse.sent_at < now() - interval '1 day'",
    )
    .bind(sys.tenant)
    .bind(form.id)
    .bind(crate::token::address_hash(key, form.id, &format!("resume:{email}")))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if fresh == 0 {
        return Ok(false);
    }
    let mut values = Map::new();
    values.insert("form_title".into(), json!(form.title));
    values.insert("link".into(), json!(format!("{}?resume={resume}", crate::site::public_path(sys, form))));
    values.insert("expires_on".into(), json!((Utc::now() + Duration::days(days)).date_naive().to_string()));
    let m = Message {
        template: "forms.resume_link".into(),
        to: vec![Recipient::address(email)],
        values,
        secret: vec!["link".into()],
        ..Default::default()
    };
    messages::send(k, tx, sys, &m).await?;
    Ok(true)
}
