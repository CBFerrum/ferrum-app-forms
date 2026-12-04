//! The two operations of a custom front end (open a form, send answers to it) through the platform's gate, as a signed-in
//! member calls them. The customer door that lets the public call them is the platform's (API-4) and has its own tests.

use ferrum_kernel::capability::Invocation;
use ferrum_kernel::tenant::NewTenant;
use ferrum_kernel::{Ctx, Db, DbConfig, Doc, Error, HookRegistry, Kernel, KernelSettings};
use ferrum_meta::Catalog;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

fn obj(v: Value) -> Doc {
    v.as_object().cloned().unwrap()
}

fn opener(url: &str) -> ferrum_kernel::vault::Opener {
    ferrum_kernel::vault::Opener {
        database_url: url.to_string(),
        file: "/nonexistent/root.key".into(),
        kdf: ferrum_kernel::vault::Kdf { m_kib: 64, t: 1, p: 1 },
        ..Default::default()
    }
}

struct T {
    k: Arc<Kernel>,
    owner: Ctx,
    /// Who calls the two operations: a Forms User holds no create on responses (only the public makes them), so the
    /// member at the gate is the workspace's administrator.
    caller: Ctx,
}

impl T {
    async fn call(&self, capability: &str, params: Value) -> Result<Value, Error> {
        // An operation that changes something is called under a key (the gate's receipt); a fresh one each call.
        Ok(self.k.invoke(&self.caller, Invocation::new(capability, json!({"params": params})).key(Uuid::now_v7().to_string())).await?.result)
    }
    async fn open(&self, slug: &str) -> Result<Value, Error> {
        self.call("forms.form.open", json!({"slug": slug})).await
    }
    async fn submit(&self, slug: &str, session: &str, answers: Value) -> Result<Value, Error> {
        self.call("forms.form_response.submit_answers", json!({"form": slug, "session": session, "answers": answers.to_string()})).await
    }
    async fn form(&self, v: Value) -> Doc {
        let f = self.k.insert(&self.owner, "Form", obj(v)).await.expect("form");
        let id: Uuid = f["id"].as_str().unwrap().parse().unwrap();
        self.k.run_action(&self.owner, "Form", id, "publish", json!({})).await.expect("published");
        self.k.get(&self.owner, "Form", id, false).await.unwrap()
    }
    async fn responses(&self) -> Vec<Doc> {
        self.k.list(&self.owner, "FormResponse", &Default::default()).await.expect("list").rows
    }
}

async fn setup() -> T {
    let url = std::env::var("FERRUM_FORMS_API_TEST_DATABASE_URL").unwrap_or_else(|_| "postgres://ferrum:ferrum@localhost:5432/ferrum_forms_api_test".into());
    let db = Db::connect(DbConfig { url: url.clone(), max_connections: 10, ..Default::default() }).await.expect("connect");
    sqlx::raw_sql("drop schema if exists vault cascade; drop schema if exists public cascade; create schema public;").execute(&db.pool).await.expect("reset");
    ferrum_kernel::vault::open(&db, opener(&url), false).await.expect("the vault");
    let mut packages = ferrum_domain::packages().expect("platform packages");
    packages.extend(ferrum_app_erp::packages().expect("ERP's packages"));
    // The connectors with Sign and Payments need those apps, which these tests do not use.
    packages.extend(ferrum_app_forms::packages().expect("app packages").into_iter().filter(|p| !matches!(p.name(), "forms_sign" | "forms_payments")));
    let catalog = Catalog::from_packages(packages).expect("catalog");
    let mut hooks = HookRegistry::default();
    ferrum_domain::register(&mut hooks);
    hooks.app("erp", &[], ferrum_app_erp::register);
    hooks.app("forms", &[], ferrum_app_forms::register);
    let k = Kernel::boot(db, catalog, hooks, KernelSettings::default(), None).await.expect("boot");
    ferrum_domain::maintenance(&k).await.expect("partitions");
    let tenant = k
        .create_tenant(NewTenant {
            slug: "acme".into(),
            name: "Acme".into(),
            admin_email: "admin@acme.test".into(),
            admin_password: "Correct-Horse-9".into(),
            admin_name: None,
            packages: vec!["forms".into(), "selling".into()],
            settings: Some(json!({"timezone": "UTC"})),
        })
        .await
        .expect("tenant");
    let session = k.login("acme", "admin@acme.test", "Correct-Horse-9").await.expect("login");
    let admin = k.load_ctx(tenant, session.user, Some(session.token_version), "it".into()).await.expect("ctx");
    let id = k
        .create_user(&admin, "owner@acme.test", "Olivia Owner", Some("Correct-Horse-9"), &["Forms User".to_string(), "Sales User".to_string()], false)
        .await
        .expect("user");
    let owner = k.load_ctx(tenant, id, None, "it".into()).await.expect("ctx");
    T { k, owner, caller: admin }
}

#[test]
fn the_operations_of_a_custom_front_end() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().thread_stack_size(16 << 20).build().unwrap();
    rt.block_on(async { tokio::spawn(scenario()).await.unwrap() });
}

async fn scenario() {
    let t = setup().await;
    open_then_submit_through_the_gate(&t).await;
    a_draft_or_internal_form_is_not_found(&t).await;
    a_second_submit_of_one_session_stores_nothing(&t).await;
    hidden_values_through_the_operation_set_plain_fields_only(&t).await;
}

async fn open_then_submit_through_the_gate(t: &T) {
    t.form(
        json!({"title": "Door Form", "min_fill_seconds": 0, "questions": [{"key": "name", "label": "Name", "question_type": "short_text", "required": true}]}),
    )
    .await;
    let opened = t.open("door-form").await.expect("opened");
    let keys: Vec<&str> = opened["questions"].as_array().unwrap().iter().filter_map(|q| q["key"].as_str()).collect();
    assert_eq!((keys, opened["title"].clone()), (vec!["name"], json!("Door Form")));
    let session = opened["session"].as_str().filter(|s| !s.is_empty()).expect("a session").to_string();
    let receipt = t.submit("door-form", &session, json!({"name": "Asha"})).await.expect("sent");
    assert!(receipt["number"].is_string(), "{receipt}");
    let sent = t.responses().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["source"], json!("Public Link"), "a response through the operation is the public's");
}

/// Guard: the status and access check in the lookup `open` and `submit_answers` share.
async fn a_draft_or_internal_form_is_not_found(t: &T) {
    let draft =
        t.k.insert(&t.owner, "Form", obj(json!({"title": "Still Draft", "questions": [{"key": "a", "label": "A", "question_type": "short_text"}]})))
            .await
            .unwrap();
    let slug = draft["slug"].as_str().unwrap().to_string();
    assert!(matches!(t.open(&slug).await, Err(Error::NotFound(_))), "a draft is not found, never forbidden");
    assert!(matches!(t.submit(&slug, "x", json!({"a": "b"})).await, Err(Error::NotFound(_))));
    t.form(
        json!({"title": "Staff Only", "access": "Internal", "min_fill_seconds": 0, "questions": [{"key": "a", "label": "A", "question_type": "short_text"}]}),
    )
    .await;
    assert!(matches!(t.open("staff-only").await, Err(Error::NotFound(_))), "an internal form is not found");
    assert!(matches!(t.submit("staff-only", "x", json!({"a": "b"})).await, Err(Error::NotFound(_))));
}

async fn a_second_submit_of_one_session_stores_nothing(t: &T) {
    t.form(json!({"title": "Once", "min_fill_seconds": 0, "questions": [{"key": "a", "label": "A", "question_type": "short_text"}]})).await;
    let session = t.open("once").await.unwrap()["session"].as_str().unwrap().to_string();
    let first = t.submit("once", &session, json!({"a": "one"})).await.expect("sent");
    let before = t.responses().await.len();
    let again = t.submit("once", &session, json!({"a": "one"})).await.expect("the same session again");
    assert_eq!(again["number"], first["number"], "the same receipt");
    assert_eq!(t.responses().await.len(), before, "nothing more was stored");
}

/// Guard: `mapping::input` is called with nothing signed on this path, so a link's value is the page's own, never trusted.
async fn hidden_values_through_the_operation_set_plain_fields_only(t: &T) {
    t.form(
        json!({"title": "Hidden", "min_fill_seconds": 0, "hidden_fields": "note", "questions": [{"key": "a", "label": "A", "question_type": "short_text"}]}),
    )
    .await;
    let session = t.open("hidden").await.unwrap()["session"].as_str().unwrap().to_string();
    let receipt = t
        .call(
            "forms.form_response.submit_answers",
            json!({"form": "hidden", "session": session, "answers": "{\"a\": \"x\"}", "hidden": "{\"note\": \"n1\", \"group_id\": \"not-a-form-field\"}"}),
        )
        .await
        .expect("sent");
    let resp = t.responses().await.into_iter().find(|r| r["number"] == receipt["number"]).expect("the response");
    assert_eq!(resp["hidden"], json!({"note": "n1"}), "only the form's own hidden fields are kept");
    assert!(resp["signed_hidden"].is_null(), "nothing came from a signed link");
}
