//! The two operations of a custom front end (A11 FO-API): open a form, and send answers to it. They are the public
//! page's own functions under a declared operation's name: nothing here decides anything the page does not. An operation
//! is found by its slug and is the public's, never a signed-in person's (a draft, closed or internal form is not found).

use crate::site;
use ferrum_kernel::{Error, HookCtx, Result, SiteRequest};
use serde_json::{Map, Value, json};

/// The address the page's rate limits count a call under, until the customer door gives the caller's own.
const ADDRESS: &str = "operation";

fn text<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty())
}

fn required<'a>(params: &'a Value, key: &str, what: &str) -> Result<&'a str> {
    text(params, key).ok_or_else(|| Error::field(key, what))
}

/// A JSON object given as text (an operation's parameter).
fn object(params: &Value, key: &str) -> Result<Map<String, Value>> {
    match text(params, key) {
        None => Ok(Map::new()),
        Some(t) => match serde_json::from_str::<Value>(t) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(Error::field(key, "send a JSON object")),
        },
    }
}

fn request(tenant: uuid::Uuid, method: &str, path: String, query: Map<String, Value>, body: Vec<u8>) -> SiteRequest {
    SiteRequest { tenant, user: None, method: method.into(), path, query, headers: Map::new(), body, client_ip: ADDRESS.into() }
}

/// `forms.form.open {slug, language?}`: the form as its link shows it, with a session to send answers under. The view
/// counter is not touched by this path.
pub async fn open(hc: &mut HookCtx<'_>, params: &Value) -> Result<Value> {
    let slug = required(params, "slug", "name the form")?;
    let sys = crate::engine_of(hc.ctx);
    let mut query = Map::new();
    if let Some(lang) = text(params, "language") {
        query.insert("lang".into(), json!(lang));
    }
    let req = request(hc.ctx.tenant, "GET", format!("/f/{slug}"), query, Vec::new());
    let def = site::definition_with(hc.kernel, &sys, &req, slug, false).await?;
    let form = &def["form"];
    // The operation declares `default` as text: a number, a list or a check is given as its JSON text.
    let mut questions = form["questions"].clone();
    for q in questions.as_array_mut().into_iter().flatten() {
        if let Some(d) = q.get_mut("default").filter(|d| !d.is_string() && !d.is_null()) {
            *d = json!(d.to_string());
        }
    }
    Ok(json!({
        "title": form["title"], "description": form["description"], "questions": questions,
        "language": form["language"], "languages": form["languages"],
        "session": def["token"], "proof_of_work": def["proof_of_work"],
    }))
}

/// `forms.form_response.submit_answers {form, session, answers, hidden?, work?}`: the page's own send, with its checks
/// (the minimum fill time, Forms' rate, the proof of work), and its receipt reduced to what the operation declares.
pub async fn submit_answers(hc: &mut HookCtx<'_>, params: &Value) -> Result<Value> {
    let slug = required(params, "form", "name the form")?;
    let session = required(params, "session", "send the session `open` gave")?;
    let answers = object(params, "answers")?;
    if text(params, "answers").is_none() {
        return Err(Error::field("answers", "send a JSON object"));
    }
    let mut body = json!({"token": session, "answers": answers});
    let hidden = object(params, "hidden")?;
    if !hidden.is_empty() {
        body["hidden"] = Value::Object(hidden);
    }
    if let Some(work) = text(params, "work") {
        body["work"] = json!(work);
    }
    let sys = crate::engine_of(hc.ctx);
    let req =
        request(hc.ctx.tenant, "POST", format!("/f/{slug}/responses"), Map::new(), serde_json::to_vec(&body).map_err(|e| Error::internal(e.to_string()))?);
    let (_, receipt) = site::submit_with(hc.kernel, &sys, &req, slug).await?;
    let mut out = Map::new();
    for key in ["number", "message", "redirect_url", "pay_url", "sign_url"] {
        out.insert(key.into(), receipt.get(key).cloned().unwrap_or(Value::Null));
    }
    Ok(Value::Object(out))
}
