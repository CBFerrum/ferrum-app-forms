//! Forms and Surveys end to end against a real PostgreSQL (`FERRUM_FORMS_TEST_DATABASE_URL`,
//! default `postgres://ferrum:ferrum@localhost:5432/ferrum_forms_test`; the database is reset
//! first), with the Mail app installed and the workspace in New York (DST is tested).
//!
//! Respondents use the package's `Site` exactly as browsers would — public and signed in. Owners
//! use the generic API, document actions, reports and the analytics endpoints. Every important
//! number, status and refusal is asserted: each question type's checks, conditional logic, the
//! records created from responses, quiz scores, closed forms, limits and duplicates under
//! concurrency, exact NPS and distributions, spam, anonymity, notifications and permissions.

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64URL_ENGINE};
use ferrum_kernel::outbox::Event;
use ferrum_kernel::tenant::NewTenant;
use ferrum_kernel::{Ctx, Db, DbConfig, Doc, Error, HookRegistry, Kernel, KernelSettings, ListQuery, Site, SiteRequest, SiteResponse};
use ferrum_meta::Catalog;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

fn obj(v: Value) -> Doc {
    v.as_object().cloned().unwrap()
}

fn uid(doc: &Doc) -> Uuid {
    doc["id"].as_str().unwrap().parse().unwrap()
}

fn b64(data: &[u8]) -> String {
    STANDARD.encode(data)
}

/// Field errors as `field` or `table[row].field`.
fn fields(e: &Error) -> Vec<String> {
    match e {
        Error::Validation(list) => list.iter().map(|f| f.row.as_ref().map_or(f.field.clone(), |(t, i)| format!("{t}[{i}].{}", f.field))).collect(),
        other => panic!("expected a validation error, got {other:?}"),
    }
}

/// A PDF service standing in for Gotenberg: every page it is sent comes back as a one-page PDF.
async fn fake_pdf_renderer() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let n = sock.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                if buf.len() >= end + 4 + len {
                    break;
                }
            }
            let body = pdf("Answers");
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/pdf\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = sock.write_all(head.as_bytes()).await;
            let _ = sock.write_all(&body).await;
        }
    });
    format!("http://{addr}")
}

/// A one-page letter-size PDF.
fn pdf(label: &str) -> Vec<u8> {
    use lopdf::{Dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content = doc.add_object(Stream::new(Dictionary::new(), format!("BT 72 720 Td ({label}) Tj ET").into_bytes()));
    let mut page = Dictionary::new();
    page.set("Type", Object::Name(b"Page".to_vec()));
    page.set("Parent", pages_id);
    page.set("Contents", content);
    page.set("MediaBox", vec![Object::Integer(0), Object::Integer(0), Object::Integer(612), Object::Integer(792)]);
    let kid = Object::Reference(doc.add_object(page));
    let mut tree = Dictionary::new();
    tree.set("Type", Object::Name(b"Pages".to_vec()));
    tree.set("Count", 1);
    tree.set("Kids", vec![kid]);
    doc.objects.insert(pages_id, Object::Dictionary(tree));
    let mut catalog = Dictionary::new();
    catalog.set("Type", Object::Name(b"Catalog".to_vec()));
    catalog.set("Pages", pages_id);
    let catalog = doc.add_object(catalog);
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

/// A link of Forms' own layout (60 bytes) whose MAC is wrong: it parses, so only the signature check refuses it.
fn forged(link: &str) -> String {
    let mut raw = B64URL_ENGINE.decode(link).unwrap();
    assert_eq!(raw.len(), 60);
    *raw.last_mut().unwrap() ^= 1;
    B64URL_ENGINE.encode(raw)
}

/// The server's mailer: what the Mail app hands over when no account is set up.
#[derive(Default)]
struct TestMailer(Mutex<Vec<(String, String, String)>>);

#[async_trait]
impl ferrum_kernel::Mailer for TestMailer {
    async fn send(&self, to: &str, subject: &str, html: &str) -> ferrum_kernel::Result<()> {
        self.0.lock().unwrap().push((to.to_string(), subject.to_string(), html.to_string()));
        Ok(())
    }
}

/// The platform's object storage, in memory.
#[derive(Default)]
struct MemStore(Mutex<HashMap<String, Vec<u8>>>);

#[async_trait]
impl ferrum_kernel::files::FileStore for MemStore {
    async fn put(&self, key: &str, data: &[u8]) -> ferrum_kernel::Result<()> {
        self.0.lock().unwrap().insert(key.to_string(), data.to_vec());
        Ok(())
    }
    async fn get(&self, key: &str) -> ferrum_kernel::Result<Vec<u8>> {
        self.0.lock().unwrap().get(key).cloned().ok_or_else(|| Error::NotFound("object".into()))
    }
    async fn delete(&self, key: &str) -> ferrum_kernel::Result<()> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

#[derive(Clone)]
struct T {
    k: Arc<Kernel>,
    site: Arc<dyn Site>,
    tenant: Uuid,
    admin: Ctx,
    owner: Ctx,
    other: Ctx,
    manager: Ctx,
    staff: Ctx,
    staff2: Ctx,
    mail: Arc<TestMailer>,
    db_url: String,
}

type Res = ferrum_kernel::Result<(u16, Value)>;

impl T {
    async fn raw(&self, user: Option<&Ctx>, method: &str, path: &str, body: Option<Value>) -> ferrum_kernel::Result<SiteResponse> {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let query: Map<String, Value> = query.split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), json!(v))).collect();
        let req = SiteRequest {
            tenant: self.tenant,
            user: user.cloned(),
            method: method.into(),
            path: path.into(),
            query,
            headers: Map::new(),
            body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
            client_ip: "203.0.113.7".into(),
        };
        self.site.handle(&self.k, req).await
    }
    async fn call(&self, user: Option<&Ctx>, method: &str, path: &str, body: Option<Value>) -> Res {
        let r = self.raw(user, method, path, body).await?;
        assert_eq!(r.content_type, "application/json");
        assert!(r.headers.iter().any(|(k, v)| k == "cache-control" && v == "no-store"));
        Ok((r.status, serde_json::from_slice(&r.body).expect("json body")))
    }
    /// Opens a form like a browser: its definition and session token.
    async fn open(&self, user: Option<&Ctx>, slug: &str) -> (Value, String) {
        let (status, v) = self.call(user, "GET", &format!("/f/{slug}"), None).await.unwrap_or_else(|e| panic!("open {slug}: {e:?}"));
        assert_eq!(status, 200);
        let token = v["token"].as_str().unwrap().to_string();
        (v, token)
    }
    async fn send(&self, user: Option<&Ctx>, slug: &str, token: &str, answers: Value) -> Res {
        self.call(user, "POST", &format!("/f/{slug}/responses"), Some(json!({"token": token, "answers": answers}))).await
    }
    /// Opens and sends; the response must be accepted.
    async fn respond(&self, user: Option<&Ctx>, slug: &str, answers: Value) -> Value {
        let (_, token) = self.open(user, slug).await;
        let (status, v) = self.send(user, slug, &token, answers).await.unwrap_or_else(|e| panic!("respond to {slug}: {e:?}"));
        assert_eq!(status, 201, "{v}");
        v
    }
    async fn insert(&self, ctx: &Ctx, entity: &str, v: Value) -> Doc {
        self.k.insert(ctx, entity, obj(v)).await.unwrap_or_else(|e| panic!("insert {entity}: {e:?}"))
    }
    async fn get(&self, entity: &str, id: Uuid) -> Doc {
        self.k.get(&self.admin, entity, id, false).await.unwrap_or_else(|e| panic!("get {entity}: {e:?}"))
    }
    async fn action(&self, ctx: &Ctx, entity: &str, id: Uuid, name: &str, params: Value) -> Value {
        self.k.run_action(ctx, entity, id, name, params).await.unwrap_or_else(|e| panic!("{entity}.{name}: {e:?}"))
    }
    /// A form created by `ctx` and published.
    async fn published(&self, ctx: &Ctx, v: Value) -> Doc {
        let f = self.insert(ctx, "Form", v).await;
        let out = self.action(ctx, "Form", uid(&f), "publish", json!({})).await;
        assert_eq!(out["status"], json!("Published"));
        self.get("Form", uid(&f)).await
    }
    /// The response a receipt names.
    async fn response(&self, receipt: &Value) -> Doc {
        self.find_one("FormResponse", json!({"number": receipt["number"]})).await
    }
    async fn find_one(&self, entity: &str, filters: Value) -> Doc {
        let page = self.list(&self.admin, entity, filters.clone()).await;
        assert_eq!(page.len(), 1, "{entity} {filters}");
        // Lists carry no child tables: read the record itself.
        self.get(entity, uid(&page[0])).await
    }
    async fn list(&self, ctx: &Ctx, entity: &str, filters: Value) -> Vec<Doc> {
        let q = ListQuery { filters: ferrum_kernel::query::parse_filters(&filters).unwrap(), limit: Some(500), ..Default::default() };
        self.k.list(ctx, entity, &q).await.unwrap_or_else(|e| panic!("list {entity}: {e:?}")).rows
    }
    async fn count(&self, sql: &str, id: Uuid) -> i64 {
        let mut tx = self.k.db.tenant_tx(self.tenant).await.unwrap();
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string())).bind(self.tenant).bind(id).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        n
    }
    async fn text(&self, sql: &str, id: Uuid) -> String {
        let mut tx = self.k.db.tenant_tx(self.tenant).await.unwrap();
        let s: Option<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string())).bind(self.tenant).bind(id).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        s.unwrap_or_default()
    }
    async fn exec(&self, sql: &str, id: Uuid) {
        let mut tx = self.k.db.tenant_tx(self.tenant).await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(sql.to_string())).bind(self.tenant).bind(id).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    /// Runs the outbox until it is empty (follow-ups, then the Mail app's deliveries).
    async fn drain(&self) {
        for _ in 0..50 {
            if self.k.dispatch_outbox_once().await.expect("outbox") == 0 {
                return;
            }
        }
        panic!("the outbox does not drain");
    }
    async fn notifications(&self, user: &Ctx, record: Uuid) -> i64 {
        let mut tx = self.k.db.tenant_tx(self.tenant).await.unwrap();
        let n: i64 = sqlx::query_scalar("select count(*) from notification where tenant_id = $1 and user_id = $2 and record_id = $3")
            .bind(self.tenant)
            .bind(user.user)
            .bind(record)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        n
    }
    async fn report(&self, ctx: &Ctx, name: &str, params: &[(&str, String)]) -> Value {
        let p: HashMap<String, String> = params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        ferrum_domain::reports::run(&self.k, ctx, name, &p).await.unwrap_or_else(|e| panic!("report {name}: {e:?}"))
    }
}

async fn user(k: &Kernel, admin: &Ctx, tenant: Uuid, email: &str, name: &str, roles: &[&str]) -> Ctx {
    let roles: Vec<String> = roles.iter().map(|r| r.to_string()).collect();
    let id = k.create_user(admin, email, name, Some("Correct-Horse-9"), &roles, false).await.expect("user");
    k.load_ctx(tenant, id, None, "it".into()).await.expect("ctx")
}

async fn setup() -> T {
    let db_url = std::env::var("FERRUM_FORMS_TEST_DATABASE_URL").unwrap_or_else(|_| "postgres://ferrum:ferrum@localhost:5432/ferrum_forms_test".into());
    let db = Db::connect(DbConfig { url: db_url.clone(), max_connections: 20, ..Default::default() }).await.expect("connect");
    sqlx::raw_sql("drop schema if exists vault cascade; drop schema if exists public cascade; create schema public;").execute(&db.pool).await.expect("reset");
    // The vault, opened as a server opens it (its credential slot, from the address's password), once migrated.
    ferrum_kernel::vault::open(&db, opener(&db_url), false).await.expect("the vault");
    let hooks = hooks();
    let mail = Arc::new(TestMailer::default());
    // A public address: Payments' pages and the ways back from Sign and Payments are https addresses of the installation.
    let settings = KernelSettings { pdf_url: Some(fake_pdf_renderer().await), public_url: Some("https://forms.example.test".into()), ..Default::default() };
    let k = Kernel::boot(db, catalog(), hooks, settings, Some(mail.clone())).await.expect("boot");
    k.set_file_store(Arc::new(MemStore::default()));
    ferrum_domain::maintenance(&k).await.expect("partitions");
    let tenant = k
        .create_tenant(NewTenant {
            slug: "acme".into(),
            name: "Acme".into(),
            admin_email: "admin@acme.test".into(),
            admin_password: "Correct-Horse-9".into(),
            admin_name: None,
            // Selling: forms here make customers (the platform's parties) and touch their credit limit
            // (selling's), and the owner is a Sales User.
            packages: vec!["forms".into(), "comms".into(), "selling".into()],
            settings: Some(json!({"timezone": "America/New_York"})),
        })
        .await
        .expect("tenant");
    let session = k.login("acme", "admin@acme.test", "Correct-Horse-9").await.expect("login");
    let admin = k.load_ctx(tenant, session.user, Some(session.token_version), "it".into()).await.expect("ctx");
    let owner = user(&k, &admin, tenant, "owner@acme.test", "Olivia Owner", &["Forms User", "Sales User"]).await;
    let other = user(&k, &admin, tenant, "other@acme.test", "Oscar Other", &["Forms User"]).await;
    let manager = user(&k, &admin, tenant, "manager@acme.test", "Maya Manager", &["Forms Manager"]).await;
    let staff = user(&k, &admin, tenant, "staff@acme.test", "Staff Member", &[]).await;
    let staff2 = user(&k, &admin, tenant, "staff2@acme.test", "Second Staff", &[]).await;
    let site = k.hooks.site("forms").expect("the forms site").clone();
    T { k, site, tenant, admin, owner, other, manager, staff, staff2, mail, db_url }
}

fn catalog() -> Catalog {
    let mut packages = ferrum_domain::packages().expect("platform packages");
    packages.extend(ferrum_app_erp::packages().expect("ERP's packages"));
    packages.extend(ferrum_app_sign::packages().expect("Sign's packages"));
    packages.extend(ferrum_app_payments::packages().expect("Payments' packages"));
    packages.extend(ferrum_app_forms::packages().expect("app packages"));
    packages.extend(ferrum_app_comms::packages().expect("mail packages"));
    Catalog::from_packages(packages).expect("catalog")
}

/// The apps registered as the server registers them (each as itself, so that it takes its own vault handle).
fn hooks() -> HookRegistry {
    let mut hooks = HookRegistry::default();
    ferrum_domain::register(&mut hooks);
    hooks.app("erp", &[], ferrum_app_erp::register);
    for source in ferrum_app_erp::reports() {
        ferrum_domain::reports::add_source(source);
    }
    // Sign, for the workspaces that have it, and Forms' connector with it, which calls Sign's operations as Forms.
    let sign_packages: Vec<String> = ferrum_app_sign::packages().unwrap().iter().map(|p| p.name().to_string()).collect();
    hooks.app("sign", &sign_packages, ferrum_app_sign::register);
    hooks.own("sign", &sign_packages);
    // Payments, for the workspaces that have it, and Forms' connector with it.
    hooks.app("payments", &[], ferrum_app_payments::register);
    hooks.own("payments", &ferrum_app_payments::packages().unwrap().iter().map(|p| p.name().to_string()).collect::<Vec<_>>());
    hooks.app("forms", &[], ferrum_app_forms::register);
    hooks.own("forms", &ferrum_app_forms::packages().unwrap().iter().map(|p| p.name().to_string()).collect::<Vec<_>>());
    hooks.app("comms", &[], ferrum_app_comms::register);
    for source in ferrum_app_forms::reports() {
        ferrum_domain::reports::add_source(source);
    }
    hooks
}

/// What opens the test's vault: the database password of `url`, with Argon2id kept cheap for tests.
fn opener(url: &str) -> ferrum_kernel::vault::Opener {
    ferrum_kernel::vault::Opener {
        database_url: url.to_string(),
        file: "/nonexistent/root.key".into(),
        kdf: ferrum_kernel::vault::Kdf { m_kib: 64, t: 1, p: 1 },
        ..Default::default()
    }
}

#[test]
fn forms_end_to_end() {
    // Same runtime shape as the server: unoptimized async hook chains need more than 2 MiB.
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().thread_stack_size(16 << 20).build().unwrap();
    rt.block_on(async { tokio::spawn(scenario()).await.unwrap() });
}

async fn scenario() {
    let t = setup().await;
    tables_enforce_row_security(&t).await;
    definitions_are_checked(&t).await;
    let every = every_question_type(&t).await;
    conditional_logic(&t).await;
    records_from_responses(&t).await;
    quizzes(&t).await;
    limits_and_duplicates(&t).await;
    anonymity(&t).await;
    spam(&t).await;
    notifications_and_mail(&t).await;
    analytics_and_exports(&t).await;
    permissions(&t, &every).await;
    manual_entry_and_edits(&t, &every).await;
    hidden_fields_and_signed_prefill(&t).await;
    a_signed_prefill_still_sets_what_it_names(&t).await;
    a_public_forms_mapping_onto_such_a_field_is_refused_when_saved(&t).await;
    a_form_saved_before_the_rule_drops_the_forbidden_value(&t).await;
    keys_in_the_vault(&t).await;
    mapping_by_configuration(&t).await;
    abuse_guards(&t).await;
    a_portal_person_is_the_public(&t).await;
    actions_through_the_gate(&t).await;
    embedding_and_brand(&t).await;
    templates_make_forms(&t).await;
    calculated_answers_and_endings(&t).await;
    drafts_and_edits(&t).await;
    a_portal_person_saves_and_changes_as_the_public(&t).await;
    a_signature_question_goes_through_sign(&t).await;
    a_payment_question_goes_through_payments(&t).await;
    a_form_answers_in_the_respondents_language(&t).await;
    filters_and_cross_tabs(&t).await;
    anonymous_results_refuse_small_groups(&t).await;
    surveys_as_operations(&t).await;
    anonymous_invitation_responses_carry_no_person(&t).await;
    anonymous_groups_never_show_for_a_group_of_one(&t).await;
    maintenance(&t).await;
    // Last: registering Forms again gives the process that kernel's handle.
    a_closed_vault(&t).await;
}

/// Every table Forms' SQL makes holds workspaces' rows, so each enforces row-level security, as the platform's doctor
/// requires of every such table.
async fn tables_enforce_row_security(t: &T) {
    let mut tx = t.k.db.system_tx().await.unwrap();
    let exposed: Vec<String> = sqlx::query_scalar(
        "select relname::text from pg_class where relnamespace = 'public'::regnamespace and relkind = 'r' and relname like 'forms\\_%' \
         and not (relrowsecurity and relforcerowsecurity) order by 1",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(exposed.is_empty(), "without row-level security: {exposed:?}");
}

// ───────────────────────────── keys in the vault (src/keys.rs) ─────────────────────────────

async fn keys_in_the_vault(t: &T) {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
    let callback = t.find_one("Form", json!({"slug": "callback"})).await;
    let fid = uid(&callback);
    // What Forms signs names the version of its key: a session and a result link in four bytes before the MAC (60 bytes),
    // a prefill link as `{body}.v1.{mac}`. What names none is refused like anything else malformed.
    let without = |token: &str| {
        let raw = B64URL.decode(token).unwrap();
        assert_eq!((raw.len(), &raw[24..28]), (60, &1i32.to_be_bytes()[..]));
        B64URL.encode([&raw[..24], &raw[28..]].concat())
    };
    let (_, session) = t.open(None, "callback").await;
    assert_eq!(fields(&t.send(None, "callback", &without(&session), json!({"name": "No Version"})).await.unwrap_err()), ["token"]);
    let link = t.action(&t.owner, "Form", fid, "prefill_link", json!({"values": json!({"name": "Asha"}).to_string()})).await;
    let prefill = link["prefill"].as_str().unwrap().to_string();
    assert_eq!(prefill.split('.').nth(1), Some("v1"));
    let (_, v) = t.call(None, "GET", &format!("/f/callback?prefill={}", prefill.replacen(".v1.", ".", 1)), None).await.unwrap();
    assert!(v["prefill"].as_object().unwrap().is_empty(), "a prefill link without its version fills nothing");
    let r = t.respond(None, "geography-quiz", json!({"capital": "Paris", "sum": 4, "primes": ["2", "3"]})).await;
    let result = r["result_token"].as_str().unwrap().to_string();
    assert!(matches!(t.call(None, "GET", &format!("/results/{}", without(&result)), None).await, Err(Error::NotFound(_))));
    // A new version of Forms' key signs from then on, and what the version before signed keeps working until it expires.
    assert_eq!(t.k.rotate_owner_key(ferrum_kernel::vault::Scope::Workspace(t.tenant), "forms").await.expect("a new version"), 2);
    let (_, fresh) = t.open(None, "callback").await;
    assert_eq!(B64URL.decode(&fresh).unwrap()[24..28], 2i32.to_be_bytes());
    for token in [&session, &fresh] {
        let (status, v) = t.send(None, "callback", token, json!({"name": "Either Version"})).await.unwrap();
        assert_eq!(status, 201, "{v}");
    }
    let (_, v) = t.call(None, "GET", &format!("/f/callback?prefill={prefill}"), None).await.unwrap();
    assert_eq!(v["prefill"]["name"], json!("Asha"), "a prefill link signed before still fills");
    let link = t.action(&t.owner, "Form", fid, "prefill_link", json!({"values": json!({"name": "Asha"}).to_string()})).await;
    assert_eq!(link["prefill"].as_str().unwrap().split('.').nth(1), Some("v2"));
    t.call(None, "GET", &format!("/results/{result}"), None).await.expect("a result link signed before still opens");
    // A sandbox of this workspace (a copy under another id, marked as the platform marks one) has keys of its own: the
    // live workspace's result link does not open the copy.
    let copy =
        t.k.create_tenant(NewTenant {
            slug: "acme-try".into(),
            name: "Acme (sandbox)".into(),
            admin_email: "admin@acme.test".into(),
            admin_password: "Correct-Horse-9".into(),
            admin_name: None,
            packages: vec!["forms".into(), "comms".into(), "selling".into()],
            settings: None,
        })
        .await
        .expect("a workspace for the copy");
    {
        let mut tx = t.k.db.system_tx().await.unwrap();
        for sql in [
            "alter table tenant disable trigger tenant_sandbox_kept",
            "update tenant set sandbox_of = $1, sandbox_from = 'here', sandbox_until = current_date + 30 where id = $2",
            "alter table tenant enable trigger tenant_sandbox_kept",
        ] {
            sqlx::query(sql).bind(t.tenant).bind(copy).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    let in_copy = SiteRequest {
        tenant: copy,
        user: None,
        method: "GET".into(),
        path: format!("/results/{result}"),
        query: Map::new(),
        headers: Map::new(),
        body: vec![],
        client_ip: "203.0.113.7".into(),
    };
    assert!(matches!(t.site.handle(&t.k, in_copy).await, Err(Error::NotFound(_))));
}

/// A replica whose vault is closed: Forms refuses to sign or check, plainly, and signs nothing another way.
async fn a_closed_vault(t: &T) {
    let db = Db::connect(DbConfig { url: t.db_url.clone(), max_connections: 8, ..Default::default() }).await.expect("connect");
    let hooks = hooks();
    let closed = Kernel::boot(db, catalog(), hooks, KernelSettings::default(), None).await.expect("it starts with the vault closed");
    let t = T { k: closed.clone(), site: closed.hooks.site("forms").unwrap().clone(), ..t.clone() };
    // Shaped as version 1 of Forms' key signs them (a wrong MAC: never looked at without a key).
    let now = chrono::Utc::now().timestamp().to_be_bytes();
    let session = B64URL_ENGINE.encode([&now[..], &[0u8; 16], &1i32.to_be_bytes(), &[0u8; 32]].concat());
    let result = B64URL_ENGINE.encode([Uuid::now_v7().as_bytes().as_slice(), &now, &1i32.to_be_bytes(), &[0u8; 32]].concat());
    let refusals = [
        t.call(None, "GET", "/f/callback", None).await.expect_err("no session"),
        t.call(None, "POST", "/f/callback/responses", Some(json!({"token": session, "answers": {"name": "x"}}))).await.expect_err("no check"),
        t.call(None, "GET", &format!("/results/{result}"), None).await.expect_err("no result link"),
    ];
    for e in refusals {
        assert_eq!(e.code(), "unavailable", "{e}");
        assert_eq!(e.to_string(), "Forms cannot sign or check its links right now: its keys are unavailable", "plain, and nothing of how it is set up");
    }
}

// ───────────────────────────── hidden fields and signed prefill (DC-1) ─────────────────────────────

async fn hidden_fields_and_signed_prefill(t: &T) {
    let commercial = t.find_one("CustomerGroup", json!({"group_name": "Commercial"})).await;
    let clash =
        t.k.insert(
            &t.owner,
            "Form",
            obj(json!({"title": "Clash", "hidden_fields": "name, Bad Key",
        "questions": [{"key": "name", "label": "Name", "question_type": "short_text"}]})),
        )
        .await
        .unwrap_err();
    assert_eq!(fields(&clash), ["hidden_fields", "hidden_fields"], "{clash:?}");
    let form = t
        .published(
            &t.owner,
            json!({"title": "Callback", "min_fill_seconds": 0, "hidden_fields": "utm_source, utm_campaign, group_id", "target_entity": "Customer",
                   "questions": [{"key": "name", "label": "Name", "question_type": "short_text", "required": true}],
                   "field_map": [{"target_field": "customer_name", "question": "name"}, {"target_field": "tax_id", "question": "utm_campaign"},
                                 {"target_field": "customer_group", "question": "group_id"}]}),
        )
        .await;
    let fid = uid(&form);
    let (_, v) = t.call(None, "GET", "/f/callback?utm_source=newsletter&utm_campaign=spring&evil=1", None).await.unwrap();
    assert_eq!(v["hidden"], json!({"utm_source": "newsletter", "utm_campaign": "spring"}), "only the form's own hidden fields");
    let link = t.action(&t.owner, "Form", fid, "prefill_link", json!({"values": json!({"name": "Asha", "group_id": commercial["id"]}).to_string()})).await;
    let signed = link["prefill"].as_str().unwrap().to_string();
    assert!(link["link"].as_str().unwrap().starts_with("f/callback?prefill="));
    let (_, v) = t.call(None, "GET", &format!("/f/callback?prefill={signed}&utm_source=web&utm_campaign=spring"), None).await.unwrap();
    assert_eq!(
        (v["prefill"]["name"].clone(), v["hidden"]["group_id"].clone(), v["hidden"]["utm_source"].clone()),
        (json!("Asha"), commercial["id"].clone(), json!("web"))
    );
    let forged = format!("{}x", &signed[..signed.len() - 1]);
    let (_, bad) = t.call(None, "GET", &format!("/f/callback?prefill={forged}"), None).await.unwrap();
    assert!(bad["prefill"].as_object().unwrap().is_empty() && bad["hidden"].as_object().unwrap().is_empty(), "a changed link fills nothing");
    // The page may send other hidden values back; the signed link's win, and unknown keys are dropped.
    let other_group = Uuid::now_v7().to_string();
    let (status, receipt) = t
        .call(
            None,
            "POST",
            "/f/callback/responses",
            Some(json!({"token": v["token"], "answers": {"name": "Asha"}, "prefill_token": signed,
            "hidden": {"utm_source": "web", "utm_campaign": "spring", "group_id": other_group, "evil": "x"}})),
        )
        .await
        .unwrap();
    assert_eq!(status, 201, "{receipt}");
    let resp = t.response(&receipt).await;
    assert_eq!(resp["hidden"], json!({"utm_source": "web", "utm_campaign": "spring", "group_id": commercial["id"]}));
    t.drain().await;
    let resp = t.response(&receipt).await;
    let customer = t.get("Customer", resp["record_id"].as_str().unwrap_or_else(|| panic!("{resp:?}")).parse().unwrap()).await;
    assert_eq!(
        (customer["tax_id"].clone(), customer["customer_group"].clone()),
        (json!("spring"), commercial["id"].clone()),
        "hidden values mapped like answers"
    );
}

// ───────────────────────────── values from outside set plain fields only (D6) ─────────────────────────────

/// A signed prefill link is the form's owner speaking: its hidden values set what they name (a choice, a linked
/// record). The same keys sent by the page alone, which anyone can do, set none of it.
async fn a_signed_prefill_still_sets_what_it_names(t: &T) {
    let commercial = t.find_one("CustomerGroup", json!({"group_name": "Commercial"})).await;
    let form = t
        .published(
            &t.owner,
            json!({"title": "Signed only", "min_fill_seconds": 0, "hidden_fields": "kind, grp, note", "target_entity": "Customer",
                   "questions": [{"key": "name", "label": "Name", "question_type": "short_text", "required": true}],
                   "field_map": [{"target_field": "customer_name", "question": "name"}, {"target_field": "customer_type", "question": "kind"},
                                 {"target_field": "customer_group", "question": "grp"}, {"target_field": "tax_id", "question": "note"}]}),
        )
        .await;
    let link =
        t.action(&t.owner, "Form", uid(&form), "prefill_link", json!({"values": json!({"kind": "Individual", "grp": commercial["id"]}).to_string()})).await;
    let signed = link["prefill"].as_str().unwrap().to_string();
    let send = |body: Value| async move {
        let (_, v) = t.call(None, "GET", "/f/signed-only", None).await.unwrap();
        let mut body = body;
        body["token"] = v["token"].clone();
        let (status, receipt) = t.call(None, "POST", "/f/signed-only/responses", Some(body)).await.unwrap();
        assert_eq!(status, 201, "{receipt}");
        t.drain().await;
        let resp = t.response(&receipt).await;
        t.get("Customer", resp["record_id"].as_str().unwrap_or_else(|| panic!("{resp:?}")).parse().unwrap()).await
    };
    let by_link = send(json!({"answers": {"name": "Signed Co"}, "prefill_token": signed, "hidden": {"kind": "Company", "note": "n1"}})).await;
    assert_eq!(
        (by_link["customer_type"].clone(), by_link["customer_group"].clone(), by_link["tax_id"].clone()),
        (json!("Individual"), commercial["id"].clone(), json!("n1")),
        "the signed link's choice and record, and the page's plain text"
    );
    let by_page = send(json!({"answers": {"name": "Page Co"}, "hidden": {"kind": "Individual", "grp": commercial["id"], "note": "n2"}})).await;
    assert_eq!(
        (by_page["customer_type"].clone(), by_page["customer_group"].clone(), by_page["tax_id"].clone()),
        (json!("Company"), Value::Null, json!("n2")),
        "values the page alone sends set a plain text field only"
    );
}

/// A mapping that would let a respondent set a field they may not is refused when the form is saved, naming the row.
async fn a_public_forms_mapping_onto_such_a_field_is_refused_when_saved(t: &T) {
    // The administrator may write Customer credit limits (the `credit` group): a respondent may not, through a form.
    let e =
        t.k.insert(
            &t.admin,
            "Form",
            obj(json!({"title": "Credit", "hidden_fields": "off", "target_entity": "Customer",
                "questions": [{"key": "name", "label": "Name", "question_type": "short_text", "required": true},
                              {"key": "limit", "label": "Limit", "question_type": "decimal"}],
                "field_map": [{"target_field": "customer_name", "question": "name"}, {"target_field": "credit_limit", "question": "limit"},
                              {"target_field": "disabled", "question": "off"}]})),
        )
        .await;
    let e = match e {
        Err(e) => e,
        Ok(f) => panic!("a form mapping an answer onto the grouped credit limit was saved: {:?}", f["field_map"]),
    };
    assert_eq!(fields(&e), ["field_map[1].question", "field_map[2].question"], "{e:?}");
    let Error::Validation(list) = &e else { unreachable!() };
    assert!(list[0].message.contains("Credit Limit"), "the refusal names the field: {}", list[0].message);
}

/// A form saved before the rule keeps its mapping until its owner edits it; at each response the forbidden value is
/// dropped (the response is taken and its record made), and the owner is told once.
async fn a_form_saved_before_the_rule_drops_the_forbidden_value(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "Before the rule", "min_fill_seconds": 0, "target_entity": "Customer",
                   "questions": [{"key": "name", "label": "Name", "question_type": "short_text", "required": true},
                                 {"key": "limit", "label": "Limit", "question_type": "decimal"}],
                   "field_map": [{"target_field": "customer_name", "question": "name"}, {"target_field": "tax_id", "question": "name"}]}),
        )
        .await;
    let fid = uid(&form);
    // As the mapping stood when such forms were saved: the answer onto the grouped credit limit.
    t.exec(
        "update e_form__field_map set target_field = 'credit_limit', question = 'limit' where tenant_id = $1 and parent_id = $2 and target_field = 'tax_id'",
        fid,
    )
    .await;
    for name in ["Early One", "Early Two"] {
        let r = t.respond(None, "before-the-rule", json!({"name": name, "limit": "5000"})).await;
        t.drain().await;
        let resp = t.response(&r).await;
        assert!(resp["record_error"].is_null(), "{resp:?}");
        let customer = t.get("Customer", resp["record_id"].as_str().unwrap_or_else(|| panic!("{resp:?}")).parse().unwrap()).await;
        assert_eq!(customer["customer_name"], json!(name));
        assert!(!customer["credit_limit"].to_string().contains("5000"), "the respondent set the credit limit: {}", customer["credit_limit"]);
    }
    assert_eq!(t.notifications(&t.owner, fid).await, 1, "the owner is told once, naming the field");
}

// ───────────────────────────── find-or-create and links by configuration (DC-25) ─────────────────────────────

async fn mapping_by_configuration(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "Trade account", "min_fill_seconds": 0, "questions": [
                {"key": "company", "label": "Company", "question_type": "short_text", "required": true},
                {"key": "mail", "label": "Email", "question_type": "email", "required": true},
                {"key": "person", "label": "Your name", "question_type": "short_text", "required": true}]}),
        )
        .await;
    // No code: an automation on the response finds the customer by e-mail or makes it, then the contact linked to it.
    ferrum_kernel::automation::save(
        &t.k,
        &t.admin,
        &obj(json!({"name": "Trade accounts", "entity": "FormResponse", "event": "created",
            "condition": format!("doc.form == '{}' && doc.status == 'New'", uid(&form)),
            "actions": [
                {"type": "find", "entity": "Customer", "by": {"email": "doc.answers.mail"}, "create": {"customer_name": "doc.answers.company"}},
                {"type": "find", "entity": "Contact", "by": {"first_name": "doc.answers.person", "customer": "results[0].id"}, "create": {}}]})),
    )
    .await
    .expect("a mapping by configuration");
    t.respond(None, "trade-account", json!({"company": "Hooli", "mail": "buy@hooli.test", "person": "Gavin"})).await;
    t.respond(None, "trade-account", json!({"company": "Hooli Inc", "mail": "buy@hooli.test", "person": "Jared"})).await;
    t.drain().await;
    let customers = t.list(&t.admin, "Customer", json!({"email": "buy@hooli.test"})).await;
    assert_eq!(customers.len(), 1, "found the second time, not made again");
    assert_eq!(customers[0]["customer_name"], json!("Hooli"));
    let contacts = t.list(&t.admin, "Contact", json!({"customer": customers[0]["id"]})).await;
    let mut names: Vec<&str> = contacts.iter().map(|c| c["first_name"].as_str().unwrap()).collect();
    names.sort();
    assert_eq!(names, ["Gavin", "Jared"], "each linked to the customer");
}

// ───────────────────────────── abuse protection without an outside service (DC-17) ─────────────────────────────

/// A nonce that solves `token` at `bits`, found with the platform's own check.
fn work(token: &str, bits: u32) -> String {
    (0u64..).map(|n| n.to_string()).find(|n| ferrum_kernel::guard::work_done(token, n, bits)).unwrap()
}

async fn abuse_guards(t: &T) {
    let settings = t.list(&t.admin, "FormsSettings", json!({})).await;
    let values = json!({"proof_of_work_bits": 12, "responses_per_hour": 3});
    match settings.first() {
        Some(s) => {
            t.k.update(&t.admin, "FormsSettings", uid(s), obj(values), None).await.unwrap();
        }
        None => {
            t.insert(&t.admin, "FormsSettings", values).await;
        }
    }
    t.published(
        &t.owner,
        json!({"title": "Guarded", "min_fill_seconds": 0, "proof_of_work": true,
        "questions": [{"key": "name", "label": "Name", "question_type": "short_text", "required": true}]}),
    )
    .await;
    let (v, token) = t.open(None, "guarded").await;
    assert_eq!(v["proof_of_work"], json!({"bits": 12}));
    let e = t.send(None, "guarded", &token, json!({"name": "Bot"})).await.unwrap_err();
    assert_eq!(fields(&e), ["work"], "no work, no response");
    // The work of another session does not do for this one.
    let (_, other_token) = t.open(None, "guarded").await;
    let elsewhere = work(&other_token, 12);
    let e = t.call(None, "POST", "/f/guarded/responses", Some(json!({"token": token, "work": elsewhere, "answers": {"name": "Bot"}}))).await.unwrap_err();
    assert_eq!(fields(&e), ["work"], "work done for another token is no work");
    // Five at once from one address, three an hour: three are kept, two refused, none counted twice.
    let mut opened = Vec::new();
    for _ in 0..5 {
        let (_, token) = t.open(None, "guarded").await;
        let w = work(&token, 12);
        opened.push((token, w));
    }
    let send = |i: usize| t.call(None, "POST", "/f/guarded/responses", Some(json!({"token": opened[i].0, "work": opened[i].1, "answers": {"name": "Person"}})));
    let (a, b, c, d, e) = tokio::join!(send(0), send(1), send(2), send(3), send(4));
    let results = [a, b, c, d, e];
    let kept = results.iter().filter(|r| matches!(r, Ok((201, _)))).count();
    let refused = results.iter().filter(|r| matches!(r, Err(Error::TooManyRequests(_)))).count();
    assert_eq!((kept, refused), (3, 2), "{results:?}");
    // Signed-in respondents and later forms are not held to these; the workspace's limit goes back.
    let settings = t.list(&t.admin, "FormsSettings", json!({})).await;
    t.k.update(&t.admin, "FormsSettings", uid(&settings[0]), obj(json!({"responses_per_hour": 30})), None).await.unwrap();
}

/// Someone signed in from outside the workspace (a portal account) is the public to Forms: an Internal form is not
/// theirs, and their responses pass the public's limits and keep no user.
async fn a_portal_person_is_the_public(t: &T) {
    let mut portal = t.staff.clone();
    portal.outside = true;
    t.published(&t.owner, json!({"title": "Staff only", "access": "Internal", "questions": [{"key": "a", "label": "A", "question_type": "short_text"}]})).await;
    assert!(matches!(t.call(Some(&portal), "GET", "/f/staff-only", None).await, Err(Error::NotFound(_))));
    let form = t
        .published(&t.owner, json!({"title": "Open to all", "min_fill_seconds": 0, "questions": [{"key": "a", "label": "A", "question_type": "short_text"}]}))
        .await;
    let r = t.respond(Some(&portal), "open-to-all", json!({"a": "hello"})).await;
    let resp = t.response(&r).await;
    assert!(resp["respondent_user"].is_null() && resp["respondent_email"].is_null(), "{resp:?}");
    assert_eq!(resp["source"], json!("Public Link"));
    assert_eq!(
        t.count("select coalesce(sum(sent), 0)::bigint from forms_rate where tenant_id = $1 and form_id = $2", uid(&form)).await,
        1,
        "counted as the public"
    );
}

/// Agents and other apps enter responses through the gate as people do: the answers as JSON text, a repeat under the
/// same key answering what was done, and a person without the right refused.
async fn actions_through_the_gate(t: &T) {
    use ferrum_kernel::capability::Invocation;
    let form = t
        .published(&t.owner, json!({"title": "By phone", "questions": [{"key": "rating", "label": "Rating", "question_type": "rating", "required": true}]}))
        .await;
    let enter = |params: Value, key: &str| Invocation::new("forms.form.record_response", json!({"id": uid(&form).to_string(), "params": params})).key(key);
    let first = t.k.invoke(&t.owner, enter(json!({"answers": "{\"rating\": 4}", "respondent_name": "Caller"}), "call-1")).await.expect("entered");
    let again = t.k.invoke(&t.owner, enter(json!({"answers": "{\"rating\": 4}", "respondent_name": "Caller"}), "call-1")).await.expect("repeated");
    assert!(first.result["id"].is_string() && again.repeated, "{first:?} {again:?}");
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", uid(&form)).await, 1);
    let other = t.k.invoke(&t.other, enter(json!({"answers": "{\"rating\": 2}"}), "call-3")).await;
    assert!(matches!(other, Err(Error::Forbidden(_) | Error::NotFound(_))), "another user's form: {other:?}");
}

/// Sites a form's owner allows may show it in a frame: the form's own page only, kept in the workspace's Embedding,
/// following the form to a new address; a draft or Internal form cannot be shown elsewhere; the form's brand reaches
/// its page.
async fn embedding_and_brand(t: &T) {
    let form = t.published(&t.owner, json!({"title": "Embedded", "questions": [{"key": "a", "label": "A", "question_type": "short_text"}]})).await;
    let fid = uid(&form);
    let out = t
        .action(
            &t.owner,
            "Form",
            fid,
            "allow_embedding",
            json!({"origins": " https://www.partner.example/ \nhttps://Shop.Example:8443\n\nhttps://www.partner.example"}),
        )
        .await;
    assert_eq!(out, json!({"page": "forms/f/embedded", "origins": ["https://www.partner.example", "https://shop.example:8443"]}));
    assert_eq!(t.k.embedders(t.tenant, "forms/f/embedded").await.unwrap(), ["https://www.partner.example", "https://shop.example:8443"]);
    t.action(&t.owner, "Form", fid, "allow_embedding", json!({"origins": "https://only.example"})).await;
    assert_eq!(t.k.embedders(t.tenant, "forms/f/embedded").await.unwrap(), ["https://only.example"], "a second call replaces");
    for bad in ["http://plain.example", "https://x.example/path", "javascript:alert(1)"] {
        let e = t.k.run_action(&t.owner, "Form", fid, "allow_embedding", json!({"origins": bad})).await.unwrap_err();
        assert!(fields(&e).contains(&"origins".to_string()), "{bad}: {e:?}");
    }
    let e = t.k.run_action(&t.other, "Form", fid, "allow_embedding", json!({"origins": "https://evil.example"})).await;
    assert!(e.is_err(), "another user's form: {e:?}");
    // The address moves: the sites follow, and the old address allows nothing.
    t.k.update(&t.owner, "Form", fid, obj(json!({"slug": "embedded-two"})), None).await.unwrap();
    assert_eq!(t.k.embedders(t.tenant, "forms/f/embedded-two").await.unwrap(), ["https://only.example"]);
    assert!(t.k.embedders(t.tenant, "forms/f/embedded").await.unwrap().is_empty());
    t.action(&t.owner, "Form", fid, "allow_embedding", json!({"origins": ""})).await;
    assert!(t.k.embedders(t.tenant, "forms/f/embedded-two").await.unwrap().is_empty(), "empty: none");
    let draft = t.insert(&t.owner, "Form", json!({"title": "Not yet"})).await;
    assert!(t.k.run_action(&t.owner, "Form", uid(&draft), "allow_embedding", json!({"origins": "https://a.example"})).await.is_err(), "a draft");
    let inside =
        t.published(&t.owner, json!({"title": "Inside", "access": "Internal", "questions": [{"key": "a", "label": "A", "question_type": "short_text"}]})).await;
    assert!(t.k.run_action(&t.owner, "Form", uid(&inside), "allow_embedding", json!({"origins": "https://a.example"})).await.is_err(), "Internal");
    // The brand the form names reaches its page.
    let brand = t.insert(&t.admin, "Brand", json!({"brand_name": "Partner look", "primary_color": "#30a67d"})).await;
    t.k.update(&t.owner, "Form", fid, obj(json!({"brand": uid(&brand).to_string()})), None).await.unwrap();
    let (opened, _) = t.open(None, "embedded-two").await;
    assert_eq!(opened["brand"]["name"], json!("Partner look"));
    assert!(opened["brand"]["css"].as_str().unwrap().starts_with("/_brand/acme/"), "{}", opened["brand"]);
}

/// The starting points every workspace gets are records anyone building forms can list; using one makes a Draft the
/// caller owns, with the template's questions; it needs the right to make forms; a template is checked like a form.
async fn templates_make_forms(t: &T) {
    let names: Vec<String> = t.list(&t.owner, "FormTemplate", json!({})).await.iter().map(|r| r["template_name"].as_str().unwrap().to_string()).collect();
    for name in ["Contact form", "Event registration", "Customer feedback", "Short quiz"] {
        assert!(names.contains(&name.to_string()), "{names:?}");
    }
    let quiz = t.find_one("FormTemplate", json!({"template_name": "Short quiz"})).await;
    let made = t.action(&t.owner, "FormTemplate", uid(&quiz), "use_template", json!({"title": "Friday quiz"})).await;
    let form = t.get("Form", made["id"].as_str().unwrap().parse().unwrap()).await;
    assert_eq!(
        (form["title"].clone(), form["kind"].clone(), form["status"].clone(), form["owner"].clone()),
        (json!("Friday quiz"), json!("Quiz"), json!("Draft"), json!("owner@acme.test"))
    );
    assert_eq!(form["questions"].as_array().unwrap().len(), 3);
    assert_eq!(form["passing_score"], quiz["passing_score"]);
    // The starting points for the surveys other apps send: a course evaluation scores CSAT from its overall question.
    for name in ["IT support satisfaction (CSAT)", "Appointment feedback", "Course evaluation", "Site visit inspection"] {
        assert!(names.contains(&name.to_string()), "{names:?}");
    }
    let course = t.find_one("FormTemplate", json!({"template_name": "Course evaluation"})).await;
    let made = t.action(&t.owner, "FormTemplate", uid(&course), "use_template", json!({})).await;
    let evaluation = t.get("Form", made["id"].as_str().unwrap().parse().unwrap()).await;
    assert_eq!(
        (evaluation["status"].clone(), evaluation["survey_metric"].clone(), evaluation["metric_question"].clone()),
        (json!("Draft"), json!("CSAT"), json!("overall"))
    );
    let staff = t.k.run_action(&t.staff, "FormTemplate", uid(&quiz), "use_template", json!({})).await;
    assert!(staff.is_err(), "without the right to make forms: {staff:?}");
    let e =
        t.k.insert(
            &t.manager,
            "FormTemplate",
            obj(json!({"template_name": "Broken", "questions": [{"key": "a", "label": "A", "question_type": "select", "options": []}]})),
        )
        .await
        .unwrap_err();
    assert!(fields(&e).contains(&"questions[0].options".to_string()), "{e:?}");
}

/// A form works out totals exactly from earlier answers and option values, jumps past what does not apply, ends where
/// its rules say, and shows earlier answers in later text: the response keeps the total and the ending, the receipt
/// says the ending's words with the answers in them, and a total sent by a client is refused.
async fn calculated_answers_and_endings(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "Order", "min_fill_seconds": 0, "confirmation_message": "Thanks {{name}}, your total is {{total}}.",
                   "questions": [
                {"key": "name", "label": "Name", "question_type": "short_text", "required": true},
                {"key": "size", "label": "Size", "question_type": "select", "options": ["S", "L"], "option_values": ["10", "12.50"], "required": true},
                {"key": "qty", "label": "How many {{size}}?", "question_type": "number", "required": true},
                {"key": "total", "label": "Total", "question_type": "calculated", "formula": "[size] * [qty] + 0.1 + 0.2", "decimals": 2},
                {"key": "p2", "label": "Delivery", "question_type": "page_break", "jump_rules": [{"if": "answers.total > 100.0", "to": "big"}]},
                {"key": "address", "label": "Address", "question_type": "long_text", "required": true},
                {"key": "done", "label": "Thank you", "question_type": "ending", "help_text": "We will deliver {{qty}} to you."},
                {"key": "big", "label": "A big order", "question_type": "ending", "help_text": "{{name}}, someone will call you about {{total}}.", "redirect_url": "https://example.com/big"}
            ]}),
        )
        .await;
    let big = t.respond(None, "order", json!({"name": "Asha", "size": "L", "qty": 9})).await;
    assert_eq!(big["ending"]["key"], json!("big"), "{big}");
    assert_eq!(big["message"], json!("Asha, someone will call you about 112.8."));
    assert_eq!(big["redirect_url"], json!("https://example.com/big"));
    let resp = t.response(&big).await;
    assert_eq!((resp["answers"]["total"].clone(), resp["ending"].clone()), (json!("112.8"), json!("big")), "jumped past the required address");
    let small = t.respond(None, "order", json!({"name": "Ravi", "size": "S", "qty": 2, "address": "1 Main St"})).await;
    assert_eq!((small["ending"]["key"].clone(), small["message"].clone()), (json!("done"), json!("We will deliver 2 to you.")));
    let (_, token) = t.open(None, "order").await;
    let e = t.send(None, "order", &token, json!({"name": "Eve", "size": "S", "qty": 1, "total": "0.01", "address": "x"})).await.unwrap_err();
    assert_eq!(fields(&e), ["total"], "a total is never taken from the client");
    let (opened, _) = t.open(None, "order").await;
    let q = &opened["form"]["questions"];
    assert_eq!(
        (q[3]["formula"].clone(), q[1]["option_values"].clone()),
        (json!("[size] * [qty] + 0.1 + 0.2"), json!(["10", "12.5"])),
        "the page can show the running total"
    );
    let e = t.k.update(&t.owner, "Form", uid(&form), obj(json!({"confirmation_message": "Hi {{nobody}}"})), None).await.unwrap_err();
    assert!(fields(&e).contains(&"confirmation_message".to_string()), "a pipe to nothing is refused: {e:?}");
}

/// A respondent keeps unfinished answers on the server and finishes by a link; a draft goes when they send, two tabs
/// cannot overwrite each other, and an address saves only so many an hour. After sending they may change the response
/// within the form's window: the answers they replace are kept, two changes at once let one through, and erasure
/// reaches drafts and the replaced answers.
async fn drafts_and_edits(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "Long survey", "min_fill_seconds": 0, "allow_save": true, "allow_edit": "For Days", "edit_days": 3,
                   "email_question": "mail", "one_response_per": "Email", "questions": [
                {"key": "mail", "label": "Email", "question_type": "email", "required": true},
                {"key": "mood", "label": "Mood", "question_type": "rating", "required": true},
                {"key": "why", "label": "Why", "question_type": "long_text"}]}),
        )
        .await;
    let fid = uid(&form);
    // ── drafts ──
    let (_, token) = t.open(None, "long-survey").await;
    let (_, saved) = t
        .call(None, "PUT", "/f/long-survey/draft", Some(json!({"token": token, "answers": {"mail": "asha@example.test", "mood": 9, "nope": 1}, "page": "p2"})))
        .await
        .unwrap();
    let draft = saved["draft"].as_str().unwrap().to_string();
    assert_eq!(saved["revision"], json!(1));
    let (_, opened) = t.call(None, "GET", &format!("/f/long-survey?resume={draft}"), None).await.unwrap();
    assert_eq!(opened["draft"]["answers"], json!({"mail": "asha@example.test"}), "the invalid rating and the unknown key are not kept: {opened}");
    assert_eq!(opened["draft"]["page"], json!("p2"));
    let again = t
        .call(
            None,
            "PUT",
            "/f/long-survey/draft",
            Some(json!({"token": token, "draft": draft, "revision": 1, "answers": {"mail": "asha@example.test", "mood": 4}})),
        )
        .await
        .unwrap()
        .1;
    assert_eq!(again["revision"], json!(2));
    let stale = t.call(None, "PUT", "/f/long-survey/draft", Some(json!({"token": token, "draft": draft, "revision": 1, "answers": {"mood": 1}}))).await;
    assert!(matches!(stale, Err(Error::Conflict(_))), "another tab saved since: {stale:?}");
    let wrong = format!("{}A", &draft[..draft.len() - 1]);
    assert!(matches!(t.call(None, "GET", &format!("/f/long-survey?resume={wrong}"), None).await, Err(Error::NotFound(_))), "a changed secret opens nothing");
    let (_, sent) = t
        .call(None, "POST", "/f/long-survey/responses", Some(json!({"token": token, "draft": draft, "answers": {"mail": "asha@example.test", "mood": 4}})))
        .await
        .unwrap();
    assert_eq!(t.count("select count(*) from e_form_draft where tenant_id = $1 and form = $2", fid).await, 0, "sending spends the draft");
    // ── edits ──
    let edit = sent["edit_token"].as_str().expect("an edit link").to_string();
    let (_, mine) = t.call(None, "GET", &format!("/f/long-survey/edit/{edit}"), None).await.unwrap();
    assert_eq!((mine["response"]["answers"]["mood"].clone(), mine["response"]["revision"].clone()), (json!(4), json!(0)));
    let bad = forged(&edit);
    assert!(matches!(t.call(None, "GET", &format!("/f/long-survey/edit/{bad}"), None).await, Err(Error::NotFound(_))), "a wrong signature opens nothing");
    let bad_put =
        t.call(None, "PUT", &format!("/f/long-survey/edit/{bad}"), Some(json!({"revision": 0, "answers": {"mail": "asha@example.test", "mood": 1}}))).await;
    assert!(matches!(bad_put, Err(Error::NotFound(_))), "a wrong signature changes nothing: {bad_put:?}");
    let (_, changed) = t
        .call(
            None,
            "PUT",
            &format!("/f/long-survey/edit/{edit}"),
            Some(json!({"revision": 0, "answers": {"mail": "asha@example.test", "mood": 5, "why": "better"}})),
        )
        .await
        .unwrap();
    assert_eq!(changed["revision"], json!(1));
    let resp = t.response(&sent).await;
    assert_eq!((resp["answers"]["mood"].clone(), resp["revision"].clone()), (json!(5), json!(1)));
    assert_eq!(resp["revisions"][0]["answers"]["mood"], json!(4), "the replaced answers are kept");
    let stale =
        t.call(None, "PUT", &format!("/f/long-survey/edit/{edit}"), Some(json!({"revision": 0, "answers": {"mail": "asha@example.test", "mood": 1}}))).await;
    assert!(matches!(stale, Err(Error::Conflict(_))), "{stale:?}");
    let other_mail =
        t.call(None, "PUT", &format!("/f/long-survey/edit/{edit}"), Some(json!({"revision": 1, "answers": {"mail": "eve@example.test", "mood": 1}}))).await;
    assert!(other_mail.is_err(), "the address the response is kept under cannot change: {other_mail:?}");
    let mut tasks = Vec::new();
    for mood in [2, 3] {
        let (t, edit) = (t.clone(), edit.clone());
        tasks.push(tokio::spawn(async move {
            t.call(None, "PUT", &format!("/f/long-survey/edit/{edit}"), Some(json!({"revision": 1, "answers": {"mail": "asha@example.test", "mood": mood}})))
                .await
        }));
    }
    let mut ok = 0;
    for task in tasks {
        if task.await.unwrap().is_ok() {
            ok += 1;
        }
    }
    assert_eq!(ok, 1, "of two changes at once, one goes through");
    // The window: past it, the link changes nothing.
    t.exec("update e_form_response set submitted_at = submitted_at - interval '4 days' where tenant_id = $1 and id = $2", uid(&resp)).await;
    let late =
        t.call(None, "PUT", &format!("/f/long-survey/edit/{edit}"), Some(json!({"revision": 2, "answers": {"mail": "asha@example.test", "mood": 5}}))).await;
    assert!(matches!(late, Err(Error::Forbidden(_))), "{late:?}");
    let late_view = t.call(None, "GET", &format!("/f/long-survey/edit/{edit}"), None).await;
    assert!(matches!(late_view, Err(Error::Forbidden(_))), "past the window the response is not shown either: {late_view:?}");
    assert_eq!(t.get("FormResponse", uid(&resp)).await["revision"], json!(2), "the late change stored nothing");
    // Rate: an address saves at most Forms Settings' drafts an hour.
    let settings = t.list(&t.admin, "FormsSettings", json!({})).await;
    t.k.update(&t.admin, "FormsSettings", uid(&settings[0]), obj(json!({"drafts_per_hour": 2})), None).await.unwrap();
    let mut refused = None;
    for _ in 0..3 {
        let (_, token) = t.open(None, "long-survey").await;
        if let Err(e) = t.call(None, "PUT", "/f/long-survey/draft", Some(json!({"token": token, "answers": {"mood": 3}}))).await {
            refused = Some(e);
        }
    }
    assert!(matches!(refused, Some(Error::TooManyRequests(_))), "{refused:?}");
    t.k.update(&t.admin, "FormsSettings", uid(&settings[0]), obj(json!({"drafts_per_hour": 20})), None).await.unwrap();
    t.exec("delete from forms_rate where tenant_id = $1 and form_id = $2", fid).await;
    // Erasure reaches a draft's address and answers, and the answers a change replaced.
    let (_, token) = t.open(None, "long-survey").await;
    t.call(
        None,
        "PUT",
        "/f/long-survey/draft",
        Some(json!({"token": token, "answers": {"mail": "asha@example.test", "why": "kept for later"}, "email": "asha@example.test"})),
    )
    .await
    .unwrap();
    t.k.erase_personal_data(&t.admin, "asha@example.test", "asked").await.unwrap();
    let left = t.text("select coalesce(string_agg(to_jsonb(d)::text, ' '), '') from e_form_draft d where tenant_id = $1 and form = $2", fid).await;
    assert!(!left.contains("asha@example.test") && !left.contains("kept for later"), "{left}");
    let after = t.get("FormResponse", uid(&resp)).await;
    assert!(after["revisions"].as_array().is_none_or(|r| r.iter().all(|x| x["answers"].is_null())), "{}", after["revisions"]);
    let anonymous = t.k.insert(&t.owner, "Form", obj(json!({"title": "Anon save", "anonymous": true, "allow_save": true}))).await;
    assert!(anonymous.is_err(), "an anonymous form keeps no drafts: {anonymous:?}");
}

/// A signed-in customer (a portal account) is served on a form's page exactly as anyone is: what the link's token
/// allows, nothing from the session: a draft they save and a response they change carry no user.
async fn a_portal_person_saves_and_changes_as_the_public(t: &T) {
    let mut portal = t.staff.clone();
    portal.outside = true;
    let form = t
        .published(
            &t.owner,
            json!({"title": "Customer note", "min_fill_seconds": 0, "allow_save": true, "allow_edit": "Until Closed",
                   "questions": [{"key": "note", "label": "Note", "question_type": "short_text", "required": true}]}),
        )
        .await;
    let fid = uid(&form);
    let (_, token) = t.open(Some(&portal), "customer-note").await;
    let (_, saved) = t.call(Some(&portal), "PUT", "/f/customer-note/draft", Some(json!({"token": token, "answers": {"note": "half"}}))).await.unwrap();
    let resume = saved["draft"].as_str().unwrap().to_string();
    assert_eq!(t.text("select coalesce(respondent_user, '') from e_form_draft where tenant_id = $1 and form = $2", fid).await, "", "the session names no one");
    // The link is the right: the same person, or anyone holding it, finishes it.
    let (_, opened) = t.call(None, "GET", &format!("/f/customer-note?resume={resume}"), None).await.unwrap();
    assert_eq!(opened["draft"]["answers"], json!({"note": "half"}));
    let (_, sent) = t
        .call(Some(&portal), "POST", "/f/customer-note/responses", Some(json!({"token": token, "draft": resume, "answers": {"note": "whole"}})))
        .await
        .unwrap();
    let resp = t.response(&sent).await;
    assert!(resp["respondent_user"].is_null() && resp["respondent_email"].is_null(), "{resp:?}");
    let edit = sent["edit_token"].as_str().unwrap();
    let (status, _) =
        t.call(None, "PUT", &format!("/f/customer-note/edit/{edit}"), Some(json!({"revision": 0, "answers": {"note": "changed"}}))).await.unwrap();
    assert_eq!(status, 200, "a person who holds the link, signed in or not");
    assert!(t.call(Some(&portal), "GET", "/f/customer-note/edit/not-a-token", None).await.is_err(), "no token, no right");
}

/// A form in two languages: the page asks for one the form offers, labels and option labels come in it, what is sent and
/// kept is the form's own option value, a published form needs every text in each language, and a language the form
/// does not offer shows the form's own.
async fn a_form_answers_in_the_respondents_language(t: &T) {
    let questions = json!([
        {"key": "size", "label": "Size", "question_type": "select", "options": ["Small", "Large"], "required": true},
        {"key": "done", "label": "Thank you", "question_type": "ending", "help_text": "Your {{size}} pizza is on its way."}
    ]);
    let fr = json!({"title": "Commande de pizza", "confirmation_message": "Merci !",
                    "questions": {"size": {"label": "Taille", "options": ["Petite", "Grande"]}, "done": {"label": "Merci", "help_text": "Votre pizza arrive."}}});
    let form = t
        .published(&t.owner, json!({"title": "Pizza order", "min_fill_seconds": 0, "languages": "fr", "translations": {"fr": fr}, "questions": questions}))
        .await;
    let (_, french) = t.call(None, "GET", "/f/pizza-order?lang=fr", None).await.unwrap();
    let q = &french["form"]["questions"][0];
    assert_eq!(
        (french["form"]["title"].clone(), french["form"]["language"].clone(), french["form"]["languages"].clone()),
        (json!("Commande de pizza"), json!("fr"), json!(["fr"]))
    );
    assert_eq!(
        (q["label"].clone(), q["option_labels"].clone(), q["options"].clone()),
        (json!("Taille"), json!(["Petite", "Grande"]), json!(["Small", "Large"]))
    );
    let (_, own) = t.call(None, "GET", "/f/pizza-order?lang=de", None).await.unwrap();
    assert_eq!((own["form"]["title"].clone(), own["form"]["language"].clone()), (json!("Pizza order"), Value::Null), "a language the form does not offer");
    let token = french["token"].as_str().unwrap().to_string();
    let refused =
        t.call(None, "POST", "/f/pizza-order/responses", Some(json!({"token": token, "language": "fr", "answers": {"size": "Grande"}}))).await.unwrap_err();
    assert_eq!(fields(&refused), ["size"], "what is sent is the form's own option, not its translation");
    let (_, token) = (0, t.open(None, "pizza-order").await.1);
    let (status, receipt) =
        t.call(None, "POST", "/f/pizza-order/responses", Some(json!({"token": token, "language": "fr", "answers": {"size": "Large"}}))).await.unwrap();
    assert_eq!(status, 201);
    assert_eq!((receipt["ending"]["title"].clone(), receipt["message"].clone()), (json!("Merci"), json!("Votre pizza arrive.")), "{receipt}");
    let resp = t.response(&receipt).await;
    assert_eq!((resp["answers"]["size"].clone(), resp["language"].clone()), (json!("Large"), json!("fr")), "results read alike whatever language was shown");
    // A published form needs every text in each language; a draft may be unfinished.
    let half = t.insert(&t.owner, "Form", json!({"title": "Half done", "languages": "fr, ar", "translations": {"fr": fr}, "questions": questions})).await;
    let e = t.k.run_action(&t.owner, "Form", uid(&half), "publish", json!({})).await.unwrap_err();
    assert!(fields(&e).contains(&"translations".to_string()), "{e:?}");
    let e = t.k.update(&t.owner, "Form", uid(&form), obj(json!({"languages": "fr, not a code"})), None).await.unwrap_err();
    assert!(fields(&e).contains(&"languages".to_string()), "{e:?}");
}

/// Results narrowed by answers and counted across two questions: every number follows the filter, a multi-select
/// choice counts once per choice, the same through the owner's endpoint and the gate, and a spreadsheet's cells are
/// typed.
async fn filters_and_cross_tabs(t: &T) {
    use ferrum_kernel::capability::Invocation;
    let form = t
        .published(
            &t.owner,
            json!({"title": "Customers", "min_fill_seconds": 0, "questions": [
                {"key": "country", "label": "Country", "question_type": "select", "options": ["IN", "US"], "required": true},
                {"key": "likes", "label": "Likes", "question_type": "multi_select", "options": ["a", "b", "c"]},
                {"key": "stars", "label": "Stars", "question_type": "rating"},
                {"key": "note", "label": "Note", "question_type": "short_text"}]}),
        )
        .await;
    let fid = uid(&form);
    for (country, likes, stars, note) in
        [("IN", json!(["a", "b"]), 5, "=1+1"), ("IN", json!(["a"]), 4, ""), ("US", json!(["b", "c"]), 2, ""), ("US", json!(["a", "b", "c"]), 3, "")]
    {
        let mut answers = json!({"country": country, "likes": likes, "stars": stars});
        if !note.is_empty() {
            answers["note"] = json!(note);
        }
        t.respond(None, "customers", answers).await;
    }
    let get = |query: String| {
        let t = t.clone();
        async move { t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/summary{query}"), None).await }
    };
    assert_eq!(get(String::new()).await.unwrap().1["responses"], json!(4));
    let india = get(format!("?filter={}", json!([{"key": "country", "op": "eq", "value": "IN"}]))).await.unwrap().1;
    assert_eq!((india["responses"].clone(), india["filtered"].clone(), india["trend"].clone()), (json!(2), json!(true), json!([])), "{india}");
    assert_eq!(india["questions"][2]["average"], json!("4.5"), "the averages follow the filter");
    for (filter, expect) in [
        (json!([{"key": "stars", "op": "gte", "value": 3}]), 3),
        (json!([{"key": "country", "op": "in", "value": ["IN", "US"]}, {"key": "stars", "op": "lte", "value": 2}]), 1),
        (json!([{"key": "likes", "op": "eq", "value": "c"}]), 2),
        (json!([{"key": "country", "op": "ne", "value": "IN"}]), 2),
        (json!([{"key": "note", "op": "answered"}]), 1),
    ] {
        assert_eq!(get(format!("?filter={filter}")).await.unwrap().1["responses"], json!(expect), "{filter}");
    }
    for bad in [json!([{"key": "nope", "op": "eq", "value": 1}]), json!([{"key": "stars", "op": "like", "value": 1}]), json!({"key": "stars"})] {
        let e = get(format!("?filter={bad}")).await.unwrap_err();
        assert_eq!(fields(&e), ["filter"], "{bad}");
    }
    // A cross-tab counts a multi-select choice once per choice, in the questions' own order.
    let cross = get("?rows=country&columns=likes".into()).await.unwrap().1["crosstab"].clone();
    assert_eq!(
        cross,
        json!({"rows": ["IN", "US"], "columns": ["a", "b", "c"], "cells": [[2, 1, 0], [1, 2, 2]], "row_totals": [3, 5], "column_totals": [3, 3, 2]}),
        "a form that names its people withholds nothing"
    );
    let e = get("?rows=country".into()).await.unwrap_err();
    assert_eq!(fields(&e), ["columns"]);
    let e = get("?rows=country&columns=note".into()).await.unwrap_err();
    assert_eq!(fields(&e), ["columns"], "a text question has no choices to count by");
    // The same through the gate, as an agent would ask.
    let run = |params: Value, key: &str| Invocation::new("forms.form.results", json!({"id": fid.to_string(), "params": params})).key(key);
    let via =
        t.k.invoke(
            &t.owner,
            run(json!({"filter": json!([{"key": "country", "op": "eq", "value": "US"}]).to_string(), "rows": "country", "columns": "stars"}), "res-1"),
        )
        .await
        .expect("results");
    assert_eq!((via.result["responses"].clone(), via.result["crosstab"]["cells"].clone()), (json!(2), json!([[1, 1]])), "{:?}", via.result);
    assert!(matches!(t.k.invoke(&t.other, run(json!({}), "res-2")).await, Err(Error::Forbidden(_) | Error::NotFound(_))), "another user's form");
    // Exports follow the filter; a spreadsheet is a spreadsheet, and its text cells stay text.
    let csv = t
        .raw(Some(&t.owner), "GET", &format!("/forms/{fid}/export.csv?filter={}", json!([{"key": "country", "op": "eq", "value": "IN"}])), None)
        .await
        .unwrap();
    assert_eq!(String::from_utf8(csv.body).unwrap().matches("\r\n").count(), 3, "a header and the two Indian responses");
    let book = t.raw(Some(&t.owner), "GET", &format!("/forms/{fid}/export.xlsx"), None).await.unwrap();
    assert_eq!(book.content_type, "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet");
    assert!(book.body.starts_with(b"PK"));
    let made =
        t.action(&t.owner, "Form", fid, "export", json!({"format": "csv", "filter": json!([{"key": "country", "op": "eq", "value": "US"}]).to_string()})).await;
    assert_eq!(made["rows"], json!(2), "{made}");
    assert!(made["file"].as_str().is_some_and(|f| f.starts_with("/files/")), "{made}");
    let e = t.k.run_action(&t.owner, "Form", fid, "export", json!({"format": "pdf"})).await.unwrap_err();
    assert_eq!(fields(&e), ["format"]);
    assert!(t.k.run_action(&t.other, "Form", fid, "export", json!({})).await.is_err(), "another user's form");
}

/// An anonymous form shows no group of fewer than Forms Settings' minimum: filtered results come back suppressed with
/// nothing in them, a cross-tab's small cells are empty, and its export takes no filter.
async fn anonymous_results_refuse_small_groups(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "Pulse", "anonymous": true, "min_fill_seconds": 0, "questions": [
                {"key": "team", "label": "Team", "question_type": "select", "options": ["Ops", "Dev"], "required": true},
                {"key": "mood", "label": "Mood", "question_type": "rating", "required": true}]}),
        )
        .await;
    let fid = uid(&form);
    for (team, mood) in [("Ops", 4), ("Ops", 4), ("Ops", 4), ("Ops", 4), ("Ops", 4), ("Ops", 5), ("Dev", 1), ("Dev", 2)] {
        t.respond(None, "pulse", json!({"team": team, "mood": mood})).await;
    }
    let sum = |query: String| {
        let t = t.clone();
        async move { t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/summary{query}"), None).await.unwrap().1 }
    };
    let all = sum(String::new()).await;
    assert_eq!((all["responses"].clone(), all["suppressed"].clone(), all["minimum_group"].clone()), (json!(8), json!(false), json!(5)));
    let ops = sum(format!("?filter={}", json!([{"key": "team", "op": "eq", "value": "Ops"}]))).await;
    assert_eq!((ops["responses"].clone(), ops["suppressed"].clone()), (json!(6), json!(false)));
    let dev = sum(format!("?filter={}", json!([{"key": "team", "op": "eq", "value": "Dev"}]))).await;
    assert_eq!(
        (dev["responses"].clone(), dev["suppressed"].clone(), dev["questions"].clone()),
        (Value::Null, json!(true), json!([])),
        "two answered: a group too small to show"
    );
    let cross = sum("?rows=team&columns=mood".into()).await["crosstab"].clone();
    assert_eq!(cross["rows"], json!(["Ops", "Dev"]));
    let cells = cross["cells"].as_array().unwrap();
    assert!(cells[1].as_array().unwrap().iter().all(|c| c.is_null() || c == &json!(0)), "Dev's cells are under the minimum: {cross}");
    assert!(cells[0].as_array().unwrap().iter().any(|c| c == &json!(5)), "a cell of five or more is shown: {cross}");
    let e = t
        .raw(Some(&t.owner), "GET", &format!("/forms/{fid}/export.csv?filter={}", json!([{"key": "team", "op": "eq", "value": "Dev"}])), None)
        .await
        .unwrap_err();
    assert_eq!(fields(&e), ["filter"], "an anonymous form's export takes no filter");
    let csv = t.raw(Some(&t.owner), "GET", &format!("/forms/{fid}/export.csv"), None).await.unwrap();
    let text = String::from_utf8(csv.body).unwrap();
    assert!(!text.contains("respondent_email") && !text.contains("completion_seconds"), "{text}");
    // A workspace may ask for more.
    let settings = t.list(&t.admin, "FormsSettings", json!({})).await;
    t.k.update(&t.admin, "FormsSettings", uid(&settings[0]), obj(json!({"anonymous_min_group": 7})), None).await.unwrap();
    let ops = sum(format!("?filter={}", json!([{"key": "team", "op": "eq", "value": "Ops"}]))).await;
    assert_eq!(ops["suppressed"], json!(true), "six answered, the minimum is seven now");
    t.k.update(&t.admin, "FormsSettings", uid(&settings[0]), obj(json!({"anonymous_min_group": 5})), None).await.unwrap();
}

/// Another app asks for a survey about one event: one invitation per event and person (a repeat under another key
/// answers `Already`), a cooldown per person, a signed link that opens the form and is answered once, the answer
/// announced with its score, a cancelled or late link refused, and a call without the right refused.
async fn surveys_as_operations(t: &T) {
    use ferrum_kernel::capability::Invocation;
    let form = t
        .published(
            &t.owner,
            json!({"title": "After your visit", "kind": "Survey", "min_fill_seconds": 0, "survey_metric": "NPS", "metric_question": "nps", "survey_cooldown_days": 30,
                   "questions": [{"key": "nps", "label": "Recommend us?", "question_type": "nps", "required": true},
                                 {"key": "why", "label": "Why?", "question_type": "long_text", "allow_prefill": true}]}),
        )
        .await;
    let fid = uid(&form);
    let subject = Uuid::now_v7();
    let ask = |params: Value, key: &str| Invocation::new("forms.form.send_survey", json!({"id": fid.to_string(), "params": params})).key(key);
    let params = |event: &str, email: &str| json!({"event_key": event, "recipient_email": email, "delivery": "Link", "subject_entity": "Customer", "subject_id": subject.to_string(), "prefill": "{\"why\": \"Fast\"}"});
    let first = t.k.invoke(&t.owner, ask(params("visit:1", "Asha@Example.test"), "s-1")).await.expect("sent").result;
    assert_eq!(first["status"], json!("Sent"), "{first}");
    let link = first["link"].as_str().expect("a link for delivery Link").to_string();
    assert!(link.contains("?i="), "{link}");
    let stored = t.get("FormInvitation", first["invitation"].as_str().unwrap().parse().unwrap()).await;
    assert_eq!(stored["status"], json!("Sent"), "made to go out now, it is Sent in the transaction that queues its mail");
    assert_eq!(t.count("select count(*) from e_form_invitation where tenant_id = $1 and form = $2 and status = 'Sending'", fid).await, 0);
    let again = t.k.invoke(&t.owner, ask(params("visit:1", "asha@example.test"), "s-2")).await.expect("again").result;
    assert_eq!(
        (again["status"].clone(), again["invitation"].clone(), again["link"].clone()),
        (json!("Already"), first["invitation"].clone(), json!(link)),
        "one per event and person"
    );
    let repeated = t.k.invoke(&t.owner, ask(params("visit:1", "Asha@Example.test"), "s-1")).await.expect("repeated");
    assert!(repeated.repeated, "a repeat under the caller's key");
    let cooling = t.k.invoke(&t.owner, ask(params("visit:2", "asha@example.test"), "s-3")).await.expect("cooling").result;
    assert_eq!(cooling["status"], json!("Cooling"), "asked lately, whatever the event: {cooling}");
    assert_eq!(t.count("select count(*) from e_form_invitation where tenant_id = $1 and form = $2", fid).await, 1);
    let other_person = t.k.invoke(&t.owner, ask(params("visit:2", "ravi@example.test"), "s-4")).await.expect("another person").result;
    assert_eq!(other_person["status"], json!("Sent"));
    assert!(
        matches!(t.k.invoke(&t.other, ask(params("visit:3", "x@example.test"), "s-5")).await, Err(Error::Forbidden(_) | Error::NotFound(_))),
        "another user's form"
    );
    let e = t.k.invoke(&t.owner, ask(json!({"event_key": "visit:9"}), "s-6")).await.unwrap_err();
    assert!(matches!(e, Error::Invalid(_)), "a recipient is needed: {e:?}");
    let e =
        t.k.invoke(
            &t.owner,
            ask(json!({"event_key": "v", "recipient_email": "a@b.test", "subject_entity": "NoSuchThing", "subject_id": subject.to_string()}), "s-7"),
        )
        .await
        .unwrap_err();
    assert_eq!(fields(&e), ["subject_entity"]);
    // The link opens the form for that person and answers once.
    let token = link.split("?i=").nth(1).unwrap().to_string();
    let (_, opened) = t.call(None, "GET", &format!("/f/after-your-visit?i={token}"), None).await.unwrap();
    assert_eq!((opened["invitation"]["state"].clone(), opened["prefill"]["why"].clone()), (json!("open"), json!("Fast")), "{opened}");
    let session = opened["token"].as_str().unwrap().to_string();
    let sent = |session: &str| {
        let t = t.clone();
        let (session, token) = (session.to_string(), token.clone());
        async move {
            t.call(None, "POST", "/f/after-your-visit/responses", Some(json!({"token": session, "invitation": token, "answers": {"nps": 9, "why": "Quick"}})))
                .await
        }
    };
    let (status, receipt) = sent(&session).await.unwrap();
    assert_eq!(status, 201, "{receipt}");
    let resp = t.response(&receipt).await;
    assert_eq!(
        (resp["invitation"].clone(), resp["subject_entity"].clone(), resp["subject_id"].clone(), resp["metric_score"].clone()),
        (first["invitation"].clone(), json!("Customer"), json!(subject.to_string()), json!("9"))
    );
    assert_eq!(resp["respondent_email"], json!("asha@example.test"), "a survey that names its people knows who it asked");
    let inv = t.get("FormInvitation", first["invitation"].as_str().unwrap().parse().unwrap()).await;
    assert_eq!(inv["status"], json!("Answered"));
    // The caller hears of it, with the score and nothing of the answers.
    let events = t
        .text("select string_agg(payload::text, ' ') from outbox where tenant_id = $1 and topic = 'forms.survey_answered' and record_id = $2", uid(&resp))
        .await;
    assert!(
        events.contains("\"metric_score\": \"9\"") && events.contains("\"subject_entity\": \"Customer\"") && events.contains(&subject.to_string()),
        "{events}"
    );
    assert!(!events.contains("Quick") && !events.contains("asha@"), "{events}");
    // A second answer through the same link, from another page, stores nothing.
    let fresh = t.call(None, "GET", &format!("/f/after-your-visit?i={token}"), None).await.unwrap().1;
    assert_eq!(fresh["invitation"]["state"], json!("answered"));
    let (status, again) = sent(fresh["token"].as_str().unwrap()).await.unwrap();
    assert_eq!((status, again["replayed"].clone()), (200, json!(true)), "{again}");
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", fid).await, 1);
    // A change by the respondent's edit link says so by the event again (next revision): checked with the edit tests.
    // Another form's link, a forged one and a cancelled one open nothing.
    assert!(matches!(t.call(None, "GET", "/f/after-your-visit?i=forged", None).await, Err(Error::NotFound(_))));
    let ravi = other_person["invitation"].as_str().unwrap().parse().unwrap();
    let ravi_link = other_person["link"].as_str().unwrap().to_string();
    let ravi_token = ravi_link.split("?i=").nth(1).unwrap().to_string();
    assert!(t.call(None, "GET", &format!("/f/after-your-visit?i={ravi_token}"), None).await.is_ok());
    assert!(
        matches!(t.call(None, "GET", &format!("/f/after-your-visit?i={}", forged(&ravi_token)), None).await, Err(Error::NotFound(_))),
        "a link of the right layout with a wrong signature opens nothing"
    );
    t.action(&t.owner, "FormInvitation", ravi, "withdraw", json!({})).await;
    assert!(
        matches!(t.call(None, "GET", &format!("/f/after-your-visit?i={ravi_token}"), None).await, Err(Error::NotFound(_))),
        "a cancelled invitation's link is refused"
    );
    assert!(t.k.run_action(&t.owner, "FormInvitation", uid(&inv), "withdraw", json!({})).await.is_err(), "an answered one is not cancelled");
    // A late one: its time passed, so the link is refused and upkeep marks it.
    let late = t.k.invoke(&t.owner, ask(params("visit:4", "late@example.test"), "s-8")).await.expect("late").result;
    let late_id: Uuid = late["invitation"].as_str().unwrap().parse().unwrap();
    let late_token = late["link"].as_str().unwrap().split("?i=").nth(1).unwrap().to_string();
    t.exec("update e_form_invitation set expires_at = now() - interval '1 hour' where tenant_id = $1 and id = $2", late_id).await;
    assert!(matches!(t.call(None, "GET", &format!("/f/after-your-visit?i={late_token}"), None).await, Err(Error::NotFound(_))));
    ferrum_app_forms::maintenance(&t.k, t.tenant).await.expect("maintenance");
    assert_eq!(t.get("FormInvitation", late_id).await["status"], json!("Expired"));
    // A survey set for later waits, then goes by upkeep, once.
    let later = t.k.invoke(&t.owner, ask(json!({"event_key": "visit:5", "recipient_email": "later@example.test", "send_at": (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339()}), "s-9")).await.expect("later").result;
    assert_eq!(later["status"], json!("Scheduled"));
    let later_id: Uuid = later["invitation"].as_str().unwrap().parse().unwrap();
    t.exec("update e_form_invitation set send_at = now() - interval '1 minute' where tenant_id = $1 and id = $2", later_id).await;
    ferrum_app_forms::maintenance(&t.k, t.tenant).await.expect("maintenance");
    assert_eq!(t.get("FormInvitation", later_id).await["status"], json!("Sent"));
    t.drain().await;
    // Erasure reaches the invitation's person.
    t.k.erase_personal_data(&t.admin, "later@example.test", "asked").await.unwrap();
    assert!(t.get("FormInvitation", later_id).await["recipient_email"].is_null());
}

/// An anonymous survey keeps nothing that ties an answer to a person: the response holds only the groups the
/// invitation named, the invitation is not changed by being answered, a second answer stores nothing, reminders go to
/// everyone, and no event tells who answered.
async fn anonymous_invitation_responses_carry_no_person(t: &T) {
    use ferrum_kernel::capability::Invocation;
    let form = t
        .published(
            &t.owner,
            json!({"title": "Engagement 2026", "kind": "Survey", "anonymous": true, "min_fill_seconds": 0, "group_fields": "department",
                   "questions": [{"key": "mood", "label": "Mood", "question_type": "rating", "required": true}]}),
        )
        .await;
    let fid = uid(&form);
    let ask = |email: &str, key: &str| {
        Invocation::new(
            "forms.form.send_survey",
            json!({"id": fid.to_string(), "params": {"event_key": "cycle-1", "recipient_email": email, "delivery": "Link",
            "attributes": "{\"department\": \"Ops\"}"}}),
        )
        .key(key)
    };
    let asha = t.k.invoke(&t.owner, ask("asha@example.test", "a-1")).await.expect("asha").result;
    t.k.invoke(&t.owner, ask("ravi@example.test", "a-2")).await.expect("ravi");
    let asha_id: Uuid = asha["invitation"].as_str().unwrap().parse().unwrap();
    let token = asha["link"].as_str().unwrap().split("?i=").nth(1).unwrap().to_string();
    let e =
        t.k.invoke(
            &t.owner,
            Invocation::new(
                "forms.form.send_survey",
                json!({"id": fid.to_string(), "params": {"event_key": "c", "recipient_email": "x@example.test", "prefill": "{\"mood\": 3}"}}),
            )
            .key("a-3"),
        )
        .await
        .unwrap_err();
    assert_eq!(fields(&e), ["prefill"], "{e:?}");
    assert!(format!("{e:?}").contains("an anonymous survey takes no prefilled answers"), "refused because the survey is anonymous: {e:?}");
    let e =
        t.k.invoke(
            &t.owner,
            Invocation::new(
                "forms.form.send_survey",
                json!({"id": fid.to_string(), "params": {"event_key": "c", "recipient_email": "x@example.test", "attributes": "{\"salary\": \"9\"}"}}),
            )
            .key("a-4"),
        )
        .await
        .unwrap_err();
    assert_eq!(fields(&e), ["attributes"], "only the form's own groups");
    let invitation_before = t.text("select to_jsonb(i)::text from e_form_invitation i where tenant_id = $1 and id = $2", asha_id).await;
    let (_, opened) = t.call(None, "GET", &format!("/f/engagement-2026?i={token}"), None).await.unwrap();
    assert!(opened["hidden"].as_object().is_none_or(|h| h.is_empty()), "the groups are not sent to the page: {opened}");
    let post = |session: String| {
        let (t, token) = (t.clone(), token.clone());
        async move {
            t.call(None, "POST", "/f/engagement-2026/responses", Some(json!({"token": session, "invitation": token, "answers": {"mood": 4}}))).await.unwrap()
        }
    };
    let (status, receipt) = post(opened["token"].as_str().unwrap().to_string()).await;
    assert_eq!(status, 201, "{receipt}");
    let resp = t.find_one("FormResponse", json!({"form": fid.to_string()})).await;
    for k in
        ["respondent_email", "respondent_name", "respondent_user", "ip_hash", "session", "completion_seconds", "invitation", "subject_entity", "subject_id"]
    {
        assert!(resp[k].is_null(), "{k} must not be kept: {}", resp[k]);
    }
    assert!(resp["hidden"].is_null(), "a group is never on a response of an anonymous form: {}", resp["hidden"]);
    assert_eq!(
        t.text("select string_agg(name || '=' || value, ',') from forms_group where tenant_id = $1 and response_id = $2", uid(&resp)).await,
        "department=Ops",
        "kept beside it, for counts"
    );
    let row = t.text("select to_jsonb(r)::text from e_form_response r where tenant_id = $1 and id = $2", uid(&resp)).await;
    for identifying in ["asha@example.test", &asha_id.to_string(), "203.0.113.7", "Ops"] {
        assert!(!row.contains(identifying), "{identifying} in {row}");
    }
    let audit = t
        .text(
            "select string_agg(coalesce(diff::text, '') || ' ' || coalesce(actor::text, ''), ' ') from audit_event where tenant_id = $1 and record_id = $2",
            uid(&resp),
        )
        .await;
    assert!(!audit.contains("asha@example.test") && !audit.contains(&asha_id.to_string()), "{audit}");
    assert_eq!(
        t.text("select to_jsonb(i)::text from e_form_invitation i where tenant_id = $1 and id = $2", asha_id).await,
        invitation_before,
        "answering does not change the invitation: not its status, its time, its version"
    );
    assert_eq!(
        t.count("select count(*) from outbox where tenant_id = $1 and topic = 'forms.survey_answered' and payload ->> 'form' = (select $2::uuid::text)", fid)
            .await,
        0,
        "no event names who answered"
    );
    // A second answer through the same link stores nothing and answers as the first did.
    let (_, opened) = t.call(None, "GET", &format!("/f/engagement-2026?i={token}"), None).await.unwrap();
    let (status, again) = post(opened["token"].as_str().unwrap().to_string()).await;
    assert_eq!((status, again["replayed"].clone()), (200, json!(true)), "{again}");
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", fid).await, 1);
    // Reminders go to every invitation that was mailed, whoever answered: what was sent says nothing of who answered. (One
    // given as a link has no mail to remind by.)
    let mut mailed = Vec::new();
    for (n, email) in ["m1@example.test", "m2@example.test"].into_iter().enumerate() {
        let made = t
            .k
            .invoke(
                &t.owner,
                Invocation::new(
                    "forms.form.send_survey",
                    json!({"id": fid.to_string(), "params": {"event_key": "cycle-1", "recipient_email": email, "delivery": "Email", "attributes": "{\"department\": \"Dev\"}"}}),
                )
                .key(format!("m-{n}")),
            )
            .await
            .expect("mailed")
            .result;
        mailed.push(made["invitation"].as_str().unwrap().parse::<Uuid>().unwrap());
    }
    t.exec("update e_form_invitation set sent_at = now() - interval '8 days', expires_at = now() + interval '6 days' where tenant_id = $1 and form = (select $2::uuid)", fid).await;
    ferrum_app_forms::maintenance(&t.k, t.tenant).await.expect("maintenance");
    let reminded = |id: Uuid| {
        let t = t.clone();
        async move { t.text("select reminders_sent::text from e_form_invitation where tenant_id = $1 and id = $2", id).await }
    };
    assert_eq!((reminded(mailed[0]).await, reminded(mailed[1]).await, reminded(asha_id).await), ("1".to_string(), "1".to_string(), "0".to_string()));
    // The groups can be asked for in results, but one response is a group too small to show: nothing of it comes back.
    let sum = t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/summary?rows=department&columns=mood"), None).await.unwrap().1;
    assert_eq!((sum["suppressed"].clone(), sum["crosstab"].clone(), sum["responses"].clone()), (json!(true), Value::Null, Value::Null), "{sum}");
}

/// A group of one never shows: not on a response, in the list, an export, the plain results, an event, nor as a count under
/// the minimum; a withheld cell is not found again by subtraction.
async fn anonymous_groups_never_show_for_a_group_of_one(t: &T) {
    use ferrum_kernel::capability::Invocation;
    let form = t
        .published(
            &t.owner,
            json!({"title": "Pulse by team", "anonymous": true, "min_fill_seconds": 0, "group_fields": "department",
                   "questions": [{"key": "mood", "label": "Mood", "question_type": "rating", "required": true}]}),
        )
        .await;
    let fid = uid(&form);
    let mut n = 0;
    for (department, mood, times) in [("Ops", 4, 6), ("Ops", 5, 1), ("Dev", 4, 6), ("Legal", 4, 1)] {
        for _ in 0..times {
            n += 1;
            let sent =
                t.k.invoke(
                    &t.owner,
                    Invocation::new(
                        "forms.form.send_survey",
                        json!({"id": fid.to_string(), "params": {"event_key": "pulse", "recipient_email": format!("p{n}@example.test"),
                    "delivery": "Link", "attributes": json!({"department": department}).to_string()}}),
                    )
                    .key(format!("g-{n}")),
                )
                .await
                .expect("sent")
                .result;
            let link = sent["link"].as_str().unwrap().to_string();
            let token = link.split("?i=").nth(1).unwrap().to_string();
            let session = t.call(None, "GET", &format!("/f/pulse-by-team?i={token}"), None).await.unwrap().1["token"].as_str().unwrap().to_string();
            let (status, _) = t
                .call(None, "POST", "/f/pulse-by-team/responses", Some(json!({"token": session, "invitation": token, "answers": {"mood": mood}})))
                .await
                .unwrap();
            assert_eq!(status, 201);
        }
    }
    let sum = |q: String| {
        let t = t.clone();
        async move { t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/summary{q}"), None).await.unwrap().1 }
    };
    // Nowhere next to a single response, or beside the plain numbers.
    let everything = [
        serde_json::to_string(&t.list(&t.admin, "FormResponse", json!({"form": fid.to_string()})).await).unwrap(),
        String::from_utf8(t.raw(Some(&t.owner), "GET", &format!("/forms/{fid}/export.csv"), None).await.unwrap().body).unwrap(),
        sum(String::new()).await.to_string(),
        t.text("select string_agg(to_jsonb(r)::text, ' ') from e_form_response r where tenant_id = $1 and form = $2", fid).await,
        t.text("select coalesce(string_agg(payload::text, ' '), '') from outbox where tenant_id = $1 and topic like 'FormResponse.%' and payload::text like '%' || $2::text || '%'", fid).await,
    ];
    for place in &everything {
        assert!(!place.contains("Legal") && !place.contains("Ops") && !place.contains("Dev"), "a group value beside a response: {place}");
    }
    // As counts: a group of one is a withheld cell, with the totals that would give it away.
    let cross = sum("?rows=department&columns=mood".into()).await["crosstab"].clone();
    let at = |label: &str| cross["rows"].as_array().unwrap().iter().position(|r| r == label).unwrap();
    let (ops, dev, legal) = (at("Ops"), at("Dev"), at("Legal"));
    let cell = |r: usize, c: &str| cross["cells"][r][cross["columns"].as_array().unwrap().iter().position(|x| x == c).unwrap()].clone();
    assert_eq!(
        (cell(ops, "4"), cell(ops, "5"), cell(dev, "4"), cell(legal, "4"), cell(dev, "5")),
        (json!(6), Value::Null, json!(6), Value::Null, json!(0)),
        "{cross}"
    );
    assert_eq!(
        (cross["row_totals"][ops].clone(), cross["row_totals"][dev].clone(), cross["row_totals"][legal].clone()),
        (Value::Null, json!(6), Value::Null),
        "{cross}"
    );
    let c4 = cross["columns"].as_array().unwrap().iter().position(|x| x == "4").unwrap();
    assert_eq!(cross["column_totals"][c4], Value::Null, "the column of a withheld cell shows no total: 13 less 12 would be the one");
    // A filter on a group of one is too small; on a bigger one, the question's counts under the minimum are withheld too.
    let legal_only = sum(format!("?filter={}", json!([{"key": "department", "op": "eq", "value": "Legal"}]))).await;
    assert_eq!((legal_only["suppressed"].clone(), legal_only["responses"].clone()), (json!(true), Value::Null));
    let ops_only = sum(format!("?filter={}", json!([{"key": "department", "op": "eq", "value": "Ops"}]))).await;
    assert_eq!(ops_only["responses"], json!(7));
    let mood = &ops_only["questions"][0];
    assert!(mood["answered"].is_null() && mood["average"].is_null(), "{mood}");
    assert!(mood["distribution"].as_array().unwrap().iter().any(|d| d["value"] == json!(5) && d["count"].is_null() && d["percent"].is_null()), "{mood}");
    assert_eq!(
        t.count("select count(*) from outbox where tenant_id = $1 and topic = 'forms.survey_answered' and payload ->> 'form' = (select $2::uuid::text)", fid)
            .await,
        0
    );
}

// ───────────────────────────── definitions ─────────────────────────────

async fn definitions_are_checked(t: &T) {
    let o = &t.owner;
    let e =
        t.k.insert(
            o,
            "Form",
            obj(json!({"title": "Broken", "one_response_per": "User", "email_question": "mail", "questions": [
                {"key": "pick", "label": "Pick", "question_type": "select"},
                {"key": "pick", "label": "Again", "question_type": "short_text", "pattern": "(x"},
                {"label": "Cond", "question_type": "number", "visible_if": "answers.later > 1"},
                {"key": "later", "label": "Later", "question_type": "rating", "max_value": "12"},
                {"key": "mail", "label": "Mail", "question_type": "email"}
            ]})),
        )
        .await
        .unwrap_err();
    let f = fields(&e);
    for want in [
        "questions[0].options",
        "questions[1].key",
        "questions[1].pattern",
        "questions[2].visible_if",
        "questions[3].max_value",
        "one_response_per",
        "email_question",
    ] {
        assert!(f.contains(&want.to_string()), "{want} missing from {f:?}");
    }
    let bad = |v: Value| {
        let k = t.k.clone();
        let o = o.clone();
        async move { fields(&k.insert(&o, "Form", obj(v)).await.unwrap_err()) }
    };
    assert_eq!(bad(json!({"title": "R", "redirect_url": "javascript:alert(1)"})).await, ["redirect_url"], "redirects are http(s) only");
    assert_eq!(bad(json!({"title": "L", "logo": format!("/files/{}", Uuid::now_v7())})).await, ["logo"], "a logo must be a public image");
    assert_eq!(bad(json!({"title": "N", "notify_users": [{"email": "nobody@acme.test"}]})).await, ["notify_users[0].email"]);
    assert_eq!(bad(json!({"title": "T", "target_entity": "Nope"})).await, ["target_entity"]);
    assert_eq!(bad(json!({"title": "T", "target_entity": "FormResponse"})).await, ["target_entity"], "a form cannot create responses");
    let f = bad(json!({"title": "Map", "target_entity": "Customer",
        "questions": [{"key": "name", "label": "Name", "question_type": "short_text"}, {"key": "size", "label": "Size", "question_type": "dropdown", "options": ["Small", "Large"]}],
        "field_map": [
            {"target_field": "nonexistent", "question": "name"},
            {"target_field": "email", "question": "name"},
            {"target_field": "customer_type", "question": "size"},
            {"target_field": "payment_terms_days", "value": "soon"},
            {"target_field": "tax_id"}
        ]}))
    .await;
    assert_eq!(
        f,
        ["field_map[0].target_field", "field_map[1].question", "field_map[2].question", "field_map[3].value", "field_map[4].question", "field_map"],
        "unknown field, a text answer for an email, options the select lacks, a bad fixed value, nothing mapped, the required name unmapped"
    );
    // Records are created with the engine's rights: owners may only map to what they may write.
    let leads = json!({"title": "Leads", "target_entity": "Customer", "questions": [{"key": "name", "label": "Name", "question_type": "short_text", "required": true}],
        "field_map": [{"target_field": "customer_name", "question": "name"}]});
    let e = t.k.insert(&t.other, "Form", obj(leads.clone())).await.unwrap_err();
    assert!(matches!(&e, Error::Validation(v) if v[0].field == "target_entity" && v[0].message.contains("not permitted")), "{e:?}");
    let mut credit = leads.clone();
    credit["questions"].as_array_mut().unwrap().push(json!({"key": "limit", "label": "Limit", "question_type": "decimal"}));
    credit["field_map"].as_array_mut().unwrap().push(json!({"target_field": "credit_limit", "question": "limit"}));
    let e = t.k.insert(o, "Form", obj(credit.clone())).await.unwrap_err();
    // FO-D6: an answer may never set a grouped field, whoever saves the form, so that refusal now comes first.
    assert_eq!(fields(&e), ["field_map[1].question"], "no respondent sets the credit limit");
    credit["field_map"][1] = json!({"target_field": "credit_limit", "value": "100"});
    let e = t.k.insert(o, "Form", obj(credit)).await.unwrap_err();
    assert_eq!(fields(&e), ["field_map[1].target_field"], "the owner cannot write Customer credit limits themselves");

    // Keys and the address are derived; the owner is the creator.
    let f = t
        .insert(o, "Form", json!({"title": "Customer Survey 2026!", "questions": [{"label": "Your e-mail", "question_type": "email"}, {"label": "Your e-mail", "question_type": "short_text"}]}))
        .await;
    assert_eq!((f["slug"].clone(), f["status"].clone(), f["owner"].clone()), (json!("customer-survey-2026"), json!("Draft"), json!("owner@acme.test")));
    let keys: Vec<&str> = f["questions"].as_array().unwrap().iter().map(|q| q["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["your_e_mail", "your_e_mail_2"]);
    let again = t.insert(o, "Form", json!({"title": "Customer Survey 2026!"})).await;
    assert_eq!(again["slug"], json!("customer-survey-2026-2"));
    let taken = t.k.insert(o, "Form", obj(json!({"title": "X", "slug": "customer-survey-2026"}))).await.unwrap_err();
    assert_eq!(fields(&taken), ["slug"], "addresses are unique");
    let empty = t.k.run_action(o, "Form", uid(&again), "publish", json!({})).await.unwrap_err();
    assert_eq!(fields(&empty), ["questions"], "nothing to answer");
}

// ───────────────────────────── every question type ─────────────────────────────

fn every_answers() -> Value {
    json!({"name": "  Asha Rao ", "bio": "Line one\r\nLine two", "mail": "Asha@Example.COM", "phone": "+1 (212) 555-0100", "age": "42",
           "budget": "1,250.50", "start": "2026-11-02", "slot": "09:30:00", "meet": "2026-03-08T03:30", "plan": "Enterprise",
           "colors": ["Blue", "Red"], "agree": "yes", "size": "M", "stars": 9, "nps": 10, "likert": "Agree",
           "grid": {"Speed": "Good", "Price": "Ok"}, "rank": ["Z", "X", "Y"]})
}

async fn every_question_type(t: &T) -> Doc {
    let o = &t.owner;
    let form = t
        .published(
            o,
            json!({"title": "Every Type", "kind": "Survey", "email_question": "mail", "min_fill_seconds": 0, "questions": [
                {"key": "name", "label": "Name", "question_type": "short_text", "required": true, "max_length": 80, "allow_prefill": true},
                {"key": "bio", "label": "Bio", "question_type": "long_text"},
                {"key": "mail", "label": "Email", "question_type": "email", "required": true},
                {"key": "phone", "label": "Phone", "question_type": "phone"},
                {"key": "age", "label": "Age", "question_type": "number", "min_value": "18", "max_value": "120"},
                {"key": "budget", "label": "Budget", "question_type": "decimal", "min_value": "0"},
                {"key": "start", "label": "Start", "question_type": "date", "min_value": "2026-01-01"},
                {"key": "slot", "label": "Slot", "question_type": "time", "min_value": "09:00", "max_value": "17:00"},
                {"key": "meet", "label": "Meeting", "question_type": "datetime"},
                {"key": "plan", "label": "Plan", "question_type": "select", "options": ["Basic", "Pro"], "allow_other": true},
                {"key": "colors", "label": "Colours", "question_type": "multi_select", "options": ["Red", "Green", "Blue"], "max_value": "2", "allow_prefill": true},
                {"key": "agree", "label": "I agree", "question_type": "checkbox", "required": true},
                {"key": "size", "label": "Size", "question_type": "dropdown", "options": ["S", "M", "L"]},
                {"key": "stars", "label": "Stars", "question_type": "rating", "max_value": "10"},
                {"key": "nps", "label": "Recommend", "question_type": "nps"},
                {"key": "likert", "label": "Easy to use", "question_type": "likert"},
                {"key": "grid", "label": "Grid", "question_type": "matrix", "options": ["Bad", "Ok", "Good"], "matrix_rows": ["Speed", "Price"], "required": true},
                {"key": "rank", "label": "Rank", "question_type": "ranking", "options": ["X", "Y", "Z"]},
                {"key": "cv", "label": "CV", "question_type": "file", "accept": "pdf"},
                {"key": "p2", "label": "Thanks", "question_type": "page_break"},
                {"key": "note", "label": "That's all", "question_type": "statement"}
            ]}),
        )
        .await;
    assert_eq!(form["slug"], json!("every-type"));
    let (def, token) = t.open(None, "every-type?name=Asha&colors=Red,Blue&age=30").await;
    assert_eq!(def["form"]["questions"].as_array().unwrap().len(), 21);
    assert_eq!(def["prefill"], json!({"name": "Asha", "colors": ["Red", "Blue"]}), "only questions that allow it are prefilled");
    let text = def.to_string();
    assert!(!text.contains("owner@acme.test") && !text.contains("field_map") && !text.contains("notify"), "{text}");

    // Every wrong answer names its question; the session stays usable until a response is written.
    let base = every_answers();
    let exe = json!([{"file_name": "run.exe", "content_base64": b64(b"MZ\x90\x00")}]);
    let fake_pdf = json!([{"file_name": "cv.pdf", "content_base64": b64(b"MZ\x90\x00 renamed")}]);
    let cases: Vec<(&str, Value)> = vec![
        ("mail", json!("not-an-email")),
        ("phone", json!("call me")),
        ("age", json!(17)),
        ("budget", json!("-1")),
        ("start", json!("2025-12-31")),
        ("slot", json!("18:00")),
        ("meet", json!("2026-03-08T02:30")),
        ("size", json!("XL")),
        ("colors", json!(["Red", "Green", "Blue"])),
        ("agree", json!(false)),
        ("stars", json!(11)),
        ("nps", json!(-1)),
        ("likert", json!("Meh")),
        ("grid", json!({"Speed": "Good"})),
        ("rank", json!(["X", "Y"])),
        ("cv", exe),
        ("cv", fake_pdf),
        ("bogus", json!(1)),
    ];
    for (key, value) in cases {
        let mut a = base.clone();
        a[key] = value.clone();
        let e = t.send(None, "every-type", &token, a).await.unwrap_err();
        assert_eq!(fields(&e), [key], "{key} = {value}");
    }
    let mut missing = base.clone();
    missing.as_object_mut().unwrap().remove("name");
    let e = t.send(None, "every-type", &token, missing).await.unwrap_err();
    assert!(matches!(&e, Error::Validation(v) if v[0].field == "name" && v[0].message == "is required"), "{e:?}");
    let forged = t.send(None, "every-type", "not-a-token", base.clone()).await.unwrap_err();
    assert_eq!(fields(&forged), ["token"]);

    // A valid response, normalized on the server.
    let mut a = base.clone();
    a["cv"] = json!([{"file_name": "cv.pdf", "content_base64": b64(b"%PDF-1.4 test")}]);
    let (status, receipt) = t.send(None, "every-type", &token, a.clone()).await.unwrap();
    assert_eq!(status, 201);
    assert_eq!((receipt["status"].clone(), receipt["replayed"].clone()), (json!("received"), json!(false)));
    assert!(receipt["number"].as_str().unwrap().starts_with("RESP-"));
    let resp = t.response(&receipt).await;
    let mut answers = resp["answers"].clone();
    let cv = answers.as_object_mut().unwrap().remove("cv").unwrap();
    assert_eq!(
        answers,
        json!({"name": "Asha Rao", "bio": "Line one\nLine two", "mail": "asha@example.com", "phone": "+1 (212) 555-0100", "age": 42,
               "budget": "1250.5", "start": "2026-11-02", "slot": "09:30", "meet": "2026-03-08T07:30:00.000Z", "plan": "Enterprise",
               "colors": ["Red", "Blue"], "agree": true, "size": "M", "stars": 9, "nps": 10, "likert": "Agree",
               "grid": {"Speed": "Good", "Price": "Ok"}, "rank": ["Z", "X", "Y"]}),
        "03:30 on the morning New York springs forward is 07:30 UTC (EDT)"
    );
    assert_eq!((cv[0]["file_name"].clone(), cv[0]["content_type"].clone(), cv[0]["size"].clone()), (json!("cv.pdf"), json!("application/pdf"), json!(13)));
    let file: Uuid = cv[0]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(cv[0]["url"], json!(format!("/files/{file}")));
    let (name, ctype, data) = t.k.read_file(&t.owner, file).await.expect("the owner downloads the upload");
    assert_eq!((name.as_str(), ctype.as_str(), data.as_slice()), ("cv.pdf", "application/pdf", b"%PDF-1.4 test".as_slice()));
    assert!(t.k.read_file(&t.other, file).await.is_err(), "uploads follow the response's access");
    assert_eq!(
        (resp["respondent_email"].clone(), resp["source"].clone(), resp["status"].clone()),
        (json!("asha@example.com"), json!("Public Link"), json!("New"))
    );
    let ip_hash = resp["ip_hash"].as_str().unwrap();
    assert!(ip_hash.len() == 32 && ip_hash.chars().all(|c| c.is_ascii_hexdigit()), "a keyed hash, never the address: {ip_hash}");
    assert!(resp["completion_seconds"].as_i64().is_some_and(|s| (0..60).contains(&s)));
    assert!(resp["created_by"].is_null(), "written by the engine");

    // A retried submit returns the first result.
    let (status, replay) = t.send(None, "every-type", &token, a).await.unwrap();
    assert_eq!((status, replay["number"].clone(), replay["replayed"].clone()), (200, receipt["number"].clone(), json!(true)));
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", uid(&form)).await, 1);
    form
}

async fn conditional_logic(t: &T) {
    t.published(
        &t.owner,
        json!({"title": "Membership", "min_fill_seconds": 0, "questions": [
            {"key": "member", "label": "Are you a member?", "question_type": "checkbox"},
            {"key": "member_id", "label": "Member id", "question_type": "short_text", "required": true, "visible_if": "answers.member == true"},
            {"key": "why", "label": "Why not?", "question_type": "page_break", "visible_if": "answers.member != true"},
            {"key": "reason", "label": "Reason", "question_type": "long_text", "required": true},
            {"key": "end", "label": "Last page", "question_type": "page_break"},
            {"key": "rating", "label": "Rating", "question_type": "rating", "required": true}
        ]}),
    )
    .await;
    let r = t.respond(None, "membership", json!({"member": true, "member_id": "M-7", "reason": "ignored", "rating": 4})).await;
    assert_eq!(t.response(&r).await["answers"], json!({"member": true, "member_id": "M-7", "rating": 4}), "members skip the 'why not' page");
    let (_, token) = t.open(None, "membership").await;
    let e = t.send(None, "membership", &token, json!({"member": false, "rating": 3})).await.unwrap_err();
    assert_eq!(fields(&e), ["reason"], "the hidden member id is not required; the shown reason is");
    let r = t.send(None, "membership", &token, json!({"member": false, "member_id": "forged", "reason": "Too pricey", "rating": 2})).await.unwrap().1;
    assert_eq!(t.response(&r).await["answers"], json!({"member": false, "reason": "Too pricey", "rating": 2}), "answers to hidden questions are dropped");
}

// ───────────────────────────── records ─────────────────────────────

async fn records_from_responses(t: &T) {
    let commercial = t.find_one("CustomerGroup", json!({"group_name": "Commercial"})).await;
    t.published(
        &t.owner,
        json!({"title": "Contact Us", "min_fill_seconds": 0, "target_entity": "Customer", "questions": [
            {"key": "company", "label": "Company", "question_type": "short_text"},
            {"key": "kind", "label": "Kind", "question_type": "dropdown", "options": ["Company", "Individual"], "required": true},
            {"key": "mail", "label": "Email", "question_type": "email", "required": true},
            {"key": "phone", "label": "Phone", "question_type": "phone"},
            {"key": "terms", "label": "Payment days", "question_type": "number"},
            {"key": "address", "label": "Address", "question_type": "long_text"},
            {"key": "inactive", "label": "Not active yet", "question_type": "checkbox"}
        ], "field_map": [
            {"target_field": "customer_name", "question": "company"},
            {"target_field": "customer_type", "question": "kind"},
            {"target_field": "email", "question": "mail"},
            {"target_field": "phone", "question": "phone"},
            {"target_field": "payment_terms_days", "question": "terms"},
            {"target_field": "billing_address", "question": "address"},
            {"target_field": "customer_group", "value": commercial["id"]},
            {"target_field": "disabled", "question": "inactive"}
        ]}),
    )
    .await;
    let r = t
        .respond(
            None,
            "contact-us",
            json!({"company": "Globex Ltd", "kind": "Company", "mail": "Ops@Globex.test", "terms": 45, "address": "1 Main St\nSpringfield", "inactive": false}),
        )
        .await;
    let before = t.response(&r).await;
    assert!(before["record_id"].is_null(), "records are created after the response commits");
    t.drain().await;
    let resp = t.response(&r).await;
    assert_eq!((resp["record_entity"].clone(), resp["record_error"].clone()), (json!("Customer"), Value::Null));
    let customer = t.get("Customer", resp["record_id"].as_str().unwrap().parse().unwrap()).await;
    assert_eq!(customer["customer_name"], json!("Globex Ltd"));
    assert_eq!(customer["customer_type"], json!("Company"));
    assert_eq!(customer["email"], json!("ops@globex.test"));
    assert_eq!(customer["payment_terms_days"], json!(45));
    assert_eq!(customer["billing_address"], json!("1 Main St\nSpringfield"));
    assert_eq!(customer["customer_group"], commercial["id"]);
    assert_eq!(customer["disabled"], json!(false));
    assert!(customer["phone"].is_null() && customer["tax_id"].is_null(), "only mapped, answered fields are set");
    assert!(customer["number"].as_str().unwrap().starts_with("CUST-") && customer["created_by"].is_null());
    let again = t.k.run_action(&t.owner, "FormResponse", uid(&resp), "create_record", json!({})).await.unwrap_err();
    assert!(matches!(again, Error::Invalid(_)), "a record is created once: {again:?}");
    // A response the target refuses keeps the reason; the owner can retry after fixing the cause.
    let r = t.respond(None, "contact-us", json!({"kind": "Individual", "mail": "x@y.test"})).await;
    t.drain().await;
    let failed = t.response(&r).await;
    assert!(failed["record_id"].is_null());
    assert!(failed["record_error"].as_str().unwrap().contains("Customer Name is required"), "{}", failed["record_error"]);
    let retry = t.k.run_action(&t.owner, "FormResponse", uid(&failed), "create_record", json!({})).await.unwrap_err();
    assert!(matches!(retry, Error::Invalid(ref m) if m.contains("could not be created")), "{retry:?}");
    assert_eq!(t.list(&t.admin, "Customer", json!({"email": "x@y.test"})).await.len(), 0);
}

// ───────────────────────────── quizzes ─────────────────────────────

async fn quizzes(t: &T) {
    t.published(
        &t.owner,
        json!({"title": "Geography Quiz", "kind": "Quiz", "passing_score": "60", "reveal_answers": true, "min_fill_seconds": 0, "questions": [
            {"key": "capital", "label": "Capital of France?", "question_type": "short_text", "correct_answer": ["Paris"], "points": "2"},
            {"key": "sum", "label": "2 + 2", "question_type": "number", "correct_answer": 4},
            {"key": "primes", "label": "Primes", "question_type": "multi_select", "options": ["2", "3", "4"], "correct_answer": ["2", "3"], "points": "1.5"},
            {"key": "essay", "label": "Why?", "question_type": "long_text"}
        ]}),
    )
    .await;
    let (def, _) = t.open(None, "geography-quiz").await;
    let text = def.to_string();
    assert!(!text.contains("correct") && !text.contains("points") && !text.contains("passing") && !text.contains("Paris"), "{text}");
    let r = t.respond(None, "geography-quiz", json!({"capital": "  paris ", "sum": 4, "primes": ["2"], "essay": "Because"})).await;
    let result = &r["result"];
    assert_eq!(
        (result["score"].clone(), result["max_score"].clone(), result["percent"].clone(), result["passed"].clone()),
        (json!("3"), json!("4.5"), json!("66.67"), json!(true))
    );
    let marks: Vec<(Value, Value, Value)> =
        result["questions"].as_array().unwrap().iter().map(|q| (q["key"].clone(), q["correct"].clone(), q["earned"].clone())).collect();
    assert_eq!(marks, [(json!("capital"), json!(true), json!("2")), (json!("sum"), json!(true), json!("1")), (json!("primes"), json!(false), json!("0"))]);
    assert_eq!(result["questions"][2]["correct_answer"], json!(["2", "3"]), "revealed after submitting");
    let stored = t.response(&r).await;
    assert_eq!((stored["score"].clone(), stored["max_score"].clone(), stored["quiz_result"].clone()), (json!("3"), json!("4.5"), json!("Passed")));
    let token = r["result_token"].as_str().unwrap();
    let (_, later) = t.call(None, "GET", &format!("/results/{token}"), None).await.unwrap();
    assert_eq!(&later["result"], result, "the result link shows the same result");
    let mut forged = token.to_string();
    forged.replace_range(5..6, if &forged[5..6] == "A" { "B" } else { "A" });
    assert!(matches!(t.call(None, "GET", &format!("/results/{forged}"), None).await, Err(Error::NotFound(_))));
    let r = t.respond(None, "geography-quiz", json!({"capital": "Lyon", "sum": 5, "primes": ["2", "3"]})).await;
    assert_eq!((r["result"]["score"].clone(), r["result"]["percent"].clone(), r["result"]["passed"].clone()), (json!("1.5"), json!("33.33"), json!(false)));
    assert_eq!(t.response(&r).await["quiz_result"], json!("Failed"));
}

// ───────────────────────────── limits and duplicates ─────────────────────────────

async fn limits_and_duplicates(t: &T) {
    let mail_form = |title: &str, extra: Value| {
        let mut v = json!({"title": title, "email_question": "mail", "min_fill_seconds": 0, "closed_message": "Registration is full",
            "questions": [{"key": "mail", "label": "Email", "question_type": "email", "required": true}]});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    };
    // Three seats, eight people at once: exactly three get in, and the form closes.
    let workshop = t.published(&t.owner, mail_form("Workshop", json!({"response_limit": 3, "one_response_per": "Email"}))).await;
    let mut tokens = Vec::new();
    for _ in 0..8 {
        tokens.push(t.open(None, "workshop").await.1);
    }
    let mut tasks = Vec::new();
    for (i, token) in tokens.into_iter().enumerate() {
        let t = t.clone();
        tasks.push(tokio::spawn(async move { t.send(None, "workshop", &token, json!({"mail": format!("p{i}@x.test")})).await }));
    }
    let mut outcomes = Vec::new();
    for task in tasks {
        outcomes.push(match task.await.unwrap() {
            Ok((s, _)) => s,
            Err(Error::Conflict(m)) => {
                assert_eq!(m, "Registration is full");
                409
            }
            Err(e) => panic!("{e:?}"),
        });
    }
    assert_eq!((outcomes.iter().filter(|s| **s == 201).count(), outcomes.iter().filter(|s| **s == 409).count()), (3, 5), "{outcomes:?}");
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", uid(&workshop)).await, 3);
    assert_eq!(t.get("Form", uid(&workshop)).await["status"], json!("Closed"), "the limit closes the form");
    assert!(matches!(t.call(None, "GET", "/f/workshop", None).await, Err(Error::Conflict(m)) if m == "Registration is full"));

    // One response per email, six attempts at once.
    let once = t.published(&t.owner, mail_form("Survey Once", json!({"one_response_per": "Email"}))).await;
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let token = t.open(None, "survey-once").await.1;
        let t = t.clone();
        tasks.push(tokio::spawn(async move { t.send(None, "survey-once", &token, json!({"mail": "same@x.test"})).await }));
    }
    let mut won = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok((201, _)) => won += 1,
            Err(Error::Conflict(m)) => assert!(m.contains("already"), "{m}"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(won, 1);
    let token = t.open(None, "survey-once").await.1;
    assert!(matches!(t.send(None, "survey-once", &token, json!({"mail": "SAME@X.test"})).await, Err(Error::Conflict(_))), "emails compare in lower case");
    assert_eq!(t.count("select count(*) from forms_claim where tenant_id = $1 and form_id = $2", uid(&once)).await, 1);

    // The same session sent three times at once is one response.
    let ping = t
        .published(&t.owner, json!({"title": "Ping", "min_fill_seconds": 0, "questions": [{"key": "msg", "label": "Message", "question_type": "short_text"}]}))
        .await;
    let token = t.open(None, "ping").await.1;
    let mut tasks = Vec::new();
    for _ in 0..3 {
        let (t, token) = (t.clone(), token.clone());
        tasks.push(tokio::spawn(async move { t.send(None, "ping", &token, json!({"msg": "hello"})).await.unwrap() }));
    }
    let mut statuses: Vec<u16> = Vec::new();
    let mut numbers = Vec::new();
    for task in tasks {
        let (s, v) = task.await.unwrap();
        statuses.push(s);
        numbers.push(v["number"].clone());
    }
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 200, 201]);
    assert!(numbers.iter().all(|n| *n == numbers[0]));
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", uid(&ping)).await, 1);

    // Opening hours.
    let yesterday = (chrono::Utc::now() - chrono::Duration::days(1)).to_rfc3339();
    let tomorrow = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    t.published(
        &t.owner,
        mail_form(
            "Past",
            json!({"opens_at": (chrono::Utc::now() - chrono::Duration::days(2)).to_rfc3339(), "closes_at": yesterday, "closed_message": "We are closed"}),
        ),
    )
    .await;
    assert!(matches!(t.call(None, "GET", "/f/past", None).await, Err(Error::Conflict(m)) if m == "We are closed"));
    t.published(&t.owner, mail_form("Future", json!({"opens_at": tomorrow}))).await;
    assert!(matches!(t.call(None, "GET", "/f/future", None).await, Err(Error::Conflict(m)) if m.starts_with("This form opens at")));
    t.insert(&t.owner, "Form", mail_form("Secret Draft", json!({}))).await;
    assert!(matches!(t.call(None, "GET", "/f/secret-draft", None).await, Err(Error::NotFound(_))), "drafts do not exist for respondents");
    assert!(matches!(t.call(None, "GET", "/f/no-such-form", None).await, Err(Error::NotFound(_))));

    // Internal forms: signed-in users only, once each.
    t.published(
        &t.owner,
        json!({"title": "Staff Only", "access": "Internal", "one_response_per": "User", "min_fill_seconds": 0,
        "questions": [{"key": "lunch", "label": "Lunch?", "question_type": "select", "options": ["Veg", "Non-veg"], "required": true}]}),
    )
    .await;
    assert!(matches!(t.call(None, "GET", "/f/staff-only", None).await, Err(Error::NotFound(_))), "the same answer as a wrong address");
    let r = t.respond(Some(&t.staff), "staff-only", json!({"lunch": "Veg"})).await;
    let resp = t.response(&r).await;
    assert_eq!(
        (resp["respondent_email"].clone(), resp["respondent_name"].clone(), resp["respondent_user"].clone(), resp["source"].clone()),
        (json!("staff@acme.test"), json!("Staff Member"), json!(t.staff.user.to_string()), json!("Signed In"))
    );
    let token = t.open(Some(&t.staff), "staff-only").await.1;
    assert!(matches!(t.send(Some(&t.staff), "staff-only", &token, json!({"lunch": "Non-veg"})).await, Err(Error::Conflict(_))));
    t.respond(Some(&t.staff2), "staff-only", json!({"lunch": "Non-veg"})).await;
}

// ───────────────────────────── anonymity ─────────────────────────────

async fn anonymity(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "Engagement", "kind": "Survey", "access": "Internal", "anonymous": true, "one_response_per": "User", "min_fill_seconds": 0,
                   "questions": [{"key": "mood", "label": "Mood", "question_type": "rating", "required": true}, {"key": "comment", "label": "Comment", "question_type": "long_text"}]}),
        )
        .await;
    let r = t.respond(Some(&t.staff), "engagement", json!({"mood": 4, "comment": "Fine"})).await;
    let resp = t.response(&r).await;
    for k in ["respondent_email", "respondent_name", "respondent_user", "ip_hash", "created_by", "updated_by"] {
        assert!(resp[k].is_null(), "{k} must not be kept: {}", resp[k]);
    }
    let rid = uid(&resp);
    let staff_id = t.staff.user.to_string();
    let traces = [
        t.text("select to_jsonb(r)::text from e_form_response r where tenant_id = $1 and id = $2", rid).await,
        t.text("select string_agg(coalesce(actor::text, '') || ' ' || coalesce(diff::text, '') || ' ' || coalesce(request_id, ''), ' ') from audit_event where tenant_id = $1 and record_id = $2", rid).await,
        t.text("select string_agg(payload::text, ' ') from outbox where tenant_id = $1 and record_id = $2", rid).await,
    ];
    for trace in &traces {
        assert!(!trace.is_empty());
        for identifying in [staff_id.as_str(), "staff@acme.test", "Staff Member", "203.0.113.7"] {
            assert!(!trace.contains(identifying), "{identifying} found in {trace}");
        }
    }
    // Who took part is known (to refuse a second response), never which answers were theirs.
    let token = t.open(Some(&t.staff), "engagement").await.1;
    assert!(matches!(t.send(Some(&t.staff), "engagement", &token, json!({"mood": 1})).await, Err(Error::Conflict(_))));
    // (A session's claim tells a repeated send apart; like the user's, it names no response and no time.)
    assert_eq!(
        t.text("select string_agg(claim, ',') from forms_claim where tenant_id = $1 and form_id = $2 and claim not like 'session:%'", uid(&form)).await,
        format!("user:{staff_id}")
    );
    let mut tasks = Vec::new();
    for _ in 0..4 {
        let token = t.open(Some(&t.staff2), "engagement").await.1;
        let t = t.clone();
        tasks.push(tokio::spawn(async move { t.send(Some(&t.staff2), "engagement", &token, json!({"mood": 5})).await }));
    }
    let mut ok = 0;
    for task in tasks {
        if task.await.unwrap().is_ok() {
            ok += 1;
        }
    }
    assert_eq!(ok, 1, "one response per person, even at once");
    let e = t.k.insert(&t.owner, "Form", obj(json!({"title": "Anon mail", "anonymous": true, "one_response_per": "Email"}))).await.unwrap_err();
    assert!(fields(&e).contains(&"one_response_per".to_string()));
    anonymous_responses_keep_nothing_that_singles_out(t, &resp).await;
    anonymous_replay_stores_nothing_new(t).await;
    anonymous_forms_refuse_link_values(t).await;
    anonymous_results_show_the_day_only(t, uid(&form), &resp).await;
}

/// The local date in New York of an instant the app returned, and whether it is that day's midnight there.
fn ny_day(at: &str) -> (String, bool) {
    let tz: chrono_tz::Tz = "America/New_York".parse().unwrap();
    let local = chrono::DateTime::parse_from_rfc3339(at).unwrap().with_timezone(&tz);
    (local.format("%Y-%m-%d").to_string(), local.format("%H:%M:%S%.f").to_string() == "00:00:00")
}

/// An anonymous response holds nothing that could single its sender out: no session, no time taken, no link values,
/// the day it came and not the moment, and nobody is told the moment it came.
async fn anonymous_responses_keep_nothing_that_singles_out(t: &T, resp: &Doc) {
    for k in ["session", "completion_seconds", "hidden"] {
        assert!(resp[k].is_null(), "{k} must not be kept: {}", resp[k]);
    }
    let (_, midnight) = ny_day(resp["submitted_at"].as_str().unwrap());
    assert!(midnight, "only the day is kept: {}", resp["submitted_at"]);
    t.drain().await;
    assert_eq!(t.notifications(&t.owner, uid(resp)).await, 0, "no notice says when it came");
}

/// A repeated send of one session stores nothing new, though the response names no session.
async fn anonymous_replay_stores_nothing_new(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "Quiet poll", "kind": "Survey", "anonymous": true, "min_fill_seconds": 0,
                   "questions": [{"key": "pick", "label": "Pick", "question_type": "select", "options": ["A", "B"], "required": true}]}),
        )
        .await;
    let (_, token) = t.open(None, "quiet-poll").await;
    let (first, _) = t.send(None, "quiet-poll", &token, json!({"pick": "A"})).await.unwrap();
    let (again, receipt) = t.send(None, "quiet-poll", &token, json!({"pick": "B"})).await.unwrap();
    assert_eq!((first, again, receipt["replayed"].clone(), receipt["status"].clone()), (201, 200, json!(true), json!("received")));
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", uid(&form)).await, 1);
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and form = $2 and session is not null", uid(&form)).await, 0);
}

/// An anonymous form takes no values from its links: no hidden fields, no answers filled by a link, no signed prefill.
async fn anonymous_forms_refuse_link_values(t: &T) {
    let q = json!([{"key": "dept", "label": "Department", "question_type": "short_text", "allow_prefill": true}]);
    let e = t.k.insert(&t.owner, "Form", obj(json!({"title": "Anon links", "anonymous": true, "hidden_fields": "utm_source"}))).await.unwrap_err();
    assert!(fields(&e).contains(&"hidden_fields".to_string()), "{e:?}");
    let e = t.k.insert(&t.owner, "Form", obj(json!({"title": "Anon prefill", "anonymous": true, "questions": q}))).await.unwrap_err();
    assert!(fields(&e).contains(&"questions[0].allow_prefill".to_string()), "{e:?}");
    let form = t
        .published(
            &t.owner,
            json!({"title": "Anon plain", "anonymous": true, "questions": [{"key": "dept", "label": "Department", "question_type": "short_text"}]}),
        )
        .await;
    let e = t.k.run_action(&t.owner, "Form", uid(&form), "prefill_link", json!({"values": "{\"dept\": \"Sales\"}"})).await.unwrap_err();
    assert!(e.to_string().contains("anonymous"), "{e:?}");
}

/// Where Forms shows or exports an anonymous form's responses, it gives the day, never a moment or the time taken.
async fn anonymous_results_show_the_day_only(t: &T, form: Uuid, resp: &Doc) {
    let created: String = t
        .text("select to_char(created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS') from e_form_response where tenant_id = $1 and id = $2", uid(resp))
        .await;
    let r = t.raw(Some(&t.owner), "GET", &format!("/forms/{form}/export.csv"), None).await.unwrap();
    let csv = String::from_utf8(r.body).unwrap();
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    assert!(!header.contains("completion_seconds"), "{header}");
    let row = lines.find(|l| l.contains(resp["number"].as_str().unwrap())).unwrap();
    let (day, _) = ny_day(resp["submitted_at"].as_str().unwrap());
    assert_eq!(row.split(',').nth(1), Some(day.as_str()), "{row}");
    assert!(!csv.contains(&created), "the exact moment is never exported");
    let page = t.call(Some(&t.owner), "GET", &format!("/forms/{form}/answers/comment"), None).await.unwrap().1;
    let at = page["answers"][0]["submitted_at"].as_str().unwrap();
    assert!(ny_day(at).1 && !at.contains(&created), "{at}");
}

// ───────────────────────────── spam ─────────────────────────────

async fn spam(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "Spammy", "min_fill_seconds": 2, "response_limit": 1, "target_entity": "Customer",
                   "questions": [{"key": "name", "label": "Name", "question_type": "short_text", "required": true}],
                   "field_map": [{"target_field": "customer_name", "question": "name"}]}),
        )
        .await;
    let fid = uid(&form);
    let (_, token) = t.open(None, "spammy").await;
    let (status, bot) = t
        .call(None, "POST", "/f/spammy/responses", Some(json!({"token": token, "answers": {"name": "Bot"}, "honeypot": "http://spam.example"})))
        .await
        .unwrap();
    assert_eq!((status, bot["status"].clone()), (201, json!("received")), "bots learn nothing");
    let (_, token) = t.open(None, "spammy").await;
    let fast = t.send(None, "spammy", &token, json!({"name": "Speedy"})).await.unwrap().1;
    let (bot, fast) = (t.response(&bot).await, t.response(&fast).await);
    assert_eq!((bot["status"].clone(), fast["status"].clone()), (json!("Spam"), json!("Spam")));
    assert!(bot["spam_reason"].as_str().unwrap().contains("honeypot") && fast["spam_reason"].as_str().unwrap().contains("faster"));
    t.drain().await;
    assert_eq!(t.notifications(&t.owner, uid(&bot)).await + t.notifications(&t.owner, uid(&fast)).await, 0, "spam notifies nobody");
    assert!(t.get("FormResponse", uid(&bot)).await["record_id"].is_null(), "and creates nothing");
    assert_eq!(t.get("Form", fid).await["status"], json!("Published"), "spam does not use up the limit");
    let (_, token) = t.open(None, "spammy").await;
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    let real = t.send(None, "spammy", &token, json!({"name": "Patient Person"})).await.unwrap().1;
    let real = t.response(&real).await;
    assert_eq!(real["status"], json!("New"));
    assert!(real["completion_seconds"].as_i64().unwrap() >= 2);
    assert_eq!(t.get("Form", fid).await["status"], json!("Closed"));
    t.drain().await;
    assert_eq!(t.notifications(&t.owner, uid(&real)).await, 1);
    let summary = t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/summary"), None).await.unwrap().1;
    assert_eq!((summary["responses"].clone(), summary["spam"].clone()), (json!(1), json!(2)));
    // A false positive is released: the record and the notification it missed follow.
    let out = t.action(&t.owner, "FormResponse", uid(&bot), "not_spam", json!({})).await;
    assert_eq!(out["status"], json!("New"));
    let bot = t.get("FormResponse", uid(&bot)).await;
    let customer = t.get("Customer", bot["record_id"].as_str().unwrap().parse().unwrap()).await;
    assert_eq!(customer["customer_name"], json!("Bot"));
    assert_eq!(t.notifications(&t.owner, uid(&bot)).await, 1);
    t.action(&t.owner, "FormResponse", uid(&real), "mark_spam", json!({})).await;
    assert_eq!(t.get("FormResponse", uid(&real)).await["status"], json!("Spam"));
    t.action(&t.owner, "FormResponse", uid(&bot), "mark_reviewed", json!({})).await;
    assert_eq!(t.get("FormResponse", uid(&bot)).await["status"], json!("Reviewed"));
}

// ───────────────────────────── notifications and mail ─────────────────────────────

async fn notifications_and_mail(t: &T) {
    t.published(
        &t.owner,
        json!({"title": "Feedback", "email_question": "mail", "min_fill_seconds": 0, "notify_users": [{"email": "manager@acme.test"}, {"email": "staff@acme.test"}],
               "autoresponder": true, "autoresponder_subject": "Thanks for your feedback", "autoresponder_message": "Thanks & see you <soon>\nThe team",
               "questions": [{"key": "mail", "label": "Email", "question_type": "email", "required": true}, {"key": "text", "label": "Feedback", "question_type": "long_text"}]}),
    )
    .await;
    // Mail queued by earlier scenarios (the released spam's notification) goes out first.
    t.drain().await;
    t.mail.0.lock().unwrap().clear();
    let r = t.respond(None, "feedback", json!({"mail": "Fan@Example.test", "text": "<b>Great</b>"})).await;
    t.drain().await;
    let resp = t.response(&r).await;
    let rid = uid(&resp);
    assert_eq!((t.notifications(&t.owner, rid).await, t.notifications(&t.manager, rid).await), (1, 1));
    assert_eq!(t.notifications(&t.staff, rid).await, 0, "listed, but not allowed to read responses");
    assert_eq!(t.notifications(&t.other, rid).await, 0);
    let mails = t.mail.0.lock().unwrap().clone();
    let to = |who: &str| mails.iter().filter(|m| m.0 == who).cloned().collect::<Vec<_>>();
    let number = resp["number"].as_str().unwrap();
    for owner in ["owner@acme.test", "manager@acme.test"] {
        let got = to(owner);
        assert_eq!(got.len(), 1, "{owner}: {mails:?}");
        assert_eq!(got[0].1, format!("New response to Feedback ({number})"));
        assert!(got[0].2.contains("&lt;b&gt;Great&lt;/b&gt;") && got[0].2.contains("fan@example.test"), "answers are escaped: {}", got[0].2);
    }
    let fan = to("fan@example.test");
    assert_eq!(fan.len(), 1);
    assert_eq!(fan[0].1, "Thanks for your feedback");
    assert!(fan[0].2.contains("Thanks &amp; see you &lt;soon&gt;<br>The team"), "{}", fan[0].2);
    assert!(to("staff@acme.test").is_empty());
    // At-least-once delivery: a redelivered event changes nothing.
    let ev = Event {
        id: 0,
        tenant_id: t.tenant,
        topic: "FormResponse.created".into(),
        entity: Some("FormResponse".into()),
        record_id: Some(rid),
        payload: json!({}),
        attempts: 1,
        ..Default::default()
    };
    // The sinks of the apps this workspace has, as the dispatcher finds them.
    for (_, sink) in t.k.hooks.event_sinks(&["forms".to_string(), "comms".to_string(), "selling".to_string()]) {
        sink.on_event(&t.k, &ev).await.expect("redelivery");
    }
    t.drain().await;
    assert_eq!((t.notifications(&t.owner, rid).await, t.mail.0.lock().unwrap().len()), (1, mails.len()));
    // The same address again the same day: owners hear of it, the respondent is not mailed twice.
    let r2 = t.respond(None, "feedback", json!({"mail": "fan@example.test", "text": "Again"})).await;
    t.drain().await;
    let rid2 = uid(&t.response(&r2).await);
    assert_eq!(t.notifications(&t.owner, rid2).await, 1);
    assert_eq!(t.mail.0.lock().unwrap().iter().filter(|m| m.0 == "fan@example.test").count(), 1, "one autoresponse per address and day");
    let comms = t.count("select count(*) from e_communication where tenant_id = $1 and reference_id = $2::text", rid).await;
    assert_eq!(comms, 2, "the owners' email and the autoresponse sit on the response's timeline");
}

// ───────────────────────────── analytics ─────────────────────────────

async fn analytics_and_exports(t: &T) {
    let form = t
        .published(
            &t.owner,
            json!({"title": "NPS Survey", "kind": "Survey", "min_fill_seconds": 0, "questions": [
                {"key": "nps", "label": "Recommend?", "question_type": "nps"},
                {"key": "stars", "label": "Stars", "question_type": "rating"},
                {"key": "agree", "label": "Easy", "question_type": "likert"},
                {"key": "grid", "label": "Grid", "question_type": "matrix", "options": ["Bad", "Ok", "Good"], "matrix_rows": ["Speed", "Price"]},
                {"key": "pick", "label": "Pick", "question_type": "multi_select", "options": ["A", "B", "C"]},
                {"key": "rank", "label": "Rank", "question_type": "ranking", "options": ["X", "Y", "Z"]},
                {"key": "amount", "label": "Amount", "question_type": "decimal"},
                {"key": "ok", "label": "Ok", "question_type": "checkbox"},
                {"key": "comment", "label": "Comment", "question_type": "short_text"}
            ]}),
        )
        .await;
    let fid = uid(&form);
    let answers = [
        json!({"nps": 10, "stars": 5, "agree": "Agree", "grid": {"Speed": "Good", "Price": "Bad"}, "pick": ["A", "B"], "rank": ["X", "Y", "Z"], "amount": "10.5", "ok": true, "comment": "Fast"}),
        json!({"nps": 9, "stars": 4, "agree": "Strongly agree", "grid": {"Speed": "Good"}, "pick": ["A"], "rank": ["Y", "X", "Z"], "amount": "2", "ok": false, "comment": "=HYPERLINK(\"http://evil\")"}),
        json!({"nps": 9, "stars": 4, "agree": "Agree", "grid": {"Speed": "Ok", "Price": "Good"}, "pick": ["C"], "rank": ["X", "Z", "Y"], "comment": "Slow, but ok"}),
        json!({"nps": 8, "stars": 3, "agree": "Disagree"}),
        json!({"nps": 7}),
        json!({"nps": 3, "stars": 1}),
    ];
    let mut numbers = Vec::new();
    for a in &answers {
        numbers.push(t.respond(None, "nps-survey", a.clone()).await["number"].as_str().unwrap().to_string());
    }
    let s = t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/summary"), None).await.unwrap().1;
    assert_eq!((s["responses"].clone(), s["spam"].clone(), s["views"].clone(), s["completion_rate"].clone()), (json!(6), json!(0), json!(6), json!("100")));
    let q = &s["questions"];
    assert_eq!(q[0]["nps"], json!("33.33"), "3 promoters, 2 passives, 1 detractor: 50% − 16.67% computed exactly");
    assert_eq!((q[0]["promoters"]["count"].clone(), q[0]["passives"]["count"].clone(), q[0]["detractors"]["count"].clone()), (json!(3), json!(2), json!(1)));
    assert_eq!(q[0]["average"], json!("7.67"));
    assert_eq!((q[1]["answered"].clone(), q[1]["skipped"].clone(), q[1]["average"].clone()), (json!(5), json!(1), json!("3.4")));
    assert_eq!(q[1]["distribution"][3], json!({"value": 4, "count": 2, "percent": "40"}));
    assert_eq!(q[2]["options"][3], json!({"option": "Agree", "count": 2, "percent": "50"}));
    assert_eq!(q[2]["average"], json!("3.75"));
    assert_eq!(q[3]["rows"][0]["columns"][2], json!({"column": "Good", "count": 2, "percent": "66.67"}));
    assert_eq!(q[3]["rows"][1]["answered"], json!(2));
    assert_eq!(q[4]["options"][0], json!({"option": "A", "count": 2, "percent": "66.67"}));
    assert_eq!(q[5]["items"][0], json!({"item": "X", "average_rank": "1.33", "first_place": 2}));
    assert_eq!((q[6]["sum"].clone(), q[6]["average"].clone()), (json!("12.5"), json!("6.25")));
    assert_eq!((q[7]["yes"]["count"].clone(), q[7]["no"]["count"].clone()), (json!(1), json!(1)));
    assert_eq!(q[8]["answered"], json!(3));
    let today = s["trend"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(today["responses"], json!(6), "{today}");

    // Text answers, newest first, a page at a time.
    let p1 = t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/answers/comment?limit=2"), None).await.unwrap().1;
    assert_eq!(
        p1["answers"].as_array().unwrap().iter().map(|a| a["text"].clone()).collect::<Vec<_>>(),
        [json!("Slow, but ok"), json!("=HYPERLINK(\"http://evil\")")]
    );
    let cursor = p1["next_cursor"].as_str().unwrap();
    let p2 = t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/answers/comment?limit=2&cursor={cursor}"), None).await.unwrap().1;
    assert_eq!(p2["answers"].as_array().unwrap().iter().map(|a| a["text"].clone()).collect::<Vec<_>>(), [json!("Fast")]);
    assert!(p2["next_cursor"].is_null());

    // CSV flattened by question key; formulas are defused.
    let csv = t.raw(Some(&t.owner), "GET", &format!("/forms/{fid}/export.csv"), None).await.unwrap();
    assert_eq!(csv.content_type, "text/csv; charset=utf-8");
    let body = String::from_utf8(csv.body).unwrap();
    let lines: Vec<&str> = body.trim_end().split("\r\n").collect();
    assert_eq!(lines.len(), 7);
    assert_eq!(
        lines[0],
        "\u{feff}number,submitted_at,status,source,respondent_email,respondent_name,completion_seconds,nps,stars,agree,grid[Speed],grid[Price],pick,rank,amount,ok,comment"
    );
    assert!(lines[1].starts_with(&numbers[0]) && lines[1].ends_with(",10,5,Agree,Good,Bad,\"A, B\",X > Y > Z,10.5,Yes,Fast"), "{}", lines[1]);
    assert!(lines[2].ends_with(",\"'=HYPERLINK(\"\"http://evil\"\")\""), "{}", lines[2]);
    assert!(lines[3].ends_with(",\"Slow, but ok\""), "{}", lines[3]);

    // The same numbers as reports.
    let p = [("form", fid.to_string())];
    let rows = t.report(&t.owner, "form_question_summary", &p).await;
    let nps_row = rows["rows"].as_array().unwrap().iter().find(|r| r["answer"] == json!("NPS")).cloned().unwrap();
    assert_eq!(nps_row["value"], json!("33.33"));
    assert_eq!(t.report(&t.owner, "form_response_trend", &p).await["totals"]["responses"], json!(6));
    let overview = t.report(&t.owner, "forms_overview", &[]).await;
    let mine = overview["rows"].as_array().unwrap().iter().find(|r| r["title"] == json!("NPS Survey")).cloned().unwrap();
    assert_eq!((mine["responses"].clone(), mine["views"].clone(), mine["completion_rate"].clone()), (json!(6), json!(6), json!("100")));

    // Days are the workspace's: New York, across the spring clock change.
    let ids: Vec<Uuid> = t.list(&t.admin, "FormResponse", json!({"form": fid.to_string()})).await.iter().map(uid).collect();
    for (rid, at) in ids.iter().zip(["2026-03-08T04:30:00Z", "2026-03-08T05:30:00Z", "2026-03-09T03:30:00Z", "2026-03-09T04:30:00Z"]) {
        t.exec(&format!("update e_form_response set submitted_at = '{at}' where tenant_id = $1 and id = $2"), *rid).await;
    }
    let trend =
        t.report(&t.owner, "form_response_trend", &[("form", fid.to_string()), ("from_date", "2026-03-07".into()), ("to_date", "2026-03-09".into())]).await;
    let per_day: Vec<(Value, Value)> = trend["rows"].as_array().unwrap().iter().map(|r| (r["date"].clone(), r["responses"].clone())).collect();
    assert_eq!(
        per_day,
        [(json!("2026-03-07"), json!(1)), (json!("2026-03-08"), json!(2)), (json!("2026-03-09"), json!(1))],
        "23:30 EST, 00:30 EST, 23:30 EDT, 00:30 EDT"
    );
    let day = t.call(Some(&t.owner), "GET", &format!("/forms/{fid}/summary?from=2026-03-08&to=2026-03-08"), None).await.unwrap().1;
    assert_eq!(day["responses"], json!(2), "the 23-hour day holds exactly its two responses");
}

// ───────────────────────────── permissions ─────────────────────────────

async fn permissions(t: &T, every: &Doc) {
    let fid = uid(every);
    assert!(matches!(t.k.get(&t.other, "Form", fid, false).await, Err(Error::NotFound(_))), "another Forms User does not see the form");
    assert!(t.list(&t.other, "FormResponse", json!({})).await.is_empty(), "nor any response of it");
    assert!(matches!(t.call(Some(&t.other), "GET", &format!("/forms/{fid}/summary"), None).await, Err(Error::NotFound(_))));
    assert!(t.raw(Some(&t.other), "GET", &format!("/forms/{fid}/export.csv"), None).await.is_err());
    assert!(matches!(t.k.list(&t.staff, "FormResponse", &ListQuery::default()).await, Err(Error::Forbidden(_))), "employees read no responses");
    assert!(t.call(Some(&t.staff), "GET", &format!("/forms/{fid}/summary"), None).await.is_err());
    let all = t.count("select count(*) from e_form_response where tenant_id = $1 and $2::uuid is not null", fid).await;
    let owners = t.count("select count(*) from e_form_response where tenant_id = $1 and form_owner = 'owner@acme.test' and $2::uuid is not null", fid).await;
    assert_eq!(t.list(&t.manager, "FormResponse", json!({})).await.len() as i64, all, "managers see every response");
    assert_eq!(t.list(&t.owner, "FormResponse", json!({})).await.len() as i64, owners, "owners see their forms' responses");
    assert!(t.call(Some(&t.manager), "GET", &format!("/forms/{fid}/summary"), None).await.is_ok());

    // Responses are never typed in: not by owners, not by automations running as the system.
    let forged = json!({"form": fid.to_string(), "answers": {"name": "Forged"}});
    assert!(matches!(t.k.insert(&t.owner, "FormResponse", obj(forged.clone())).await, Err(Error::Forbidden(_))));
    let system = Ctx::system(t.tenant, t.k.registry.schema(t.tenant).await.unwrap());
    assert!(matches!(t.k.insert(&system, "FormResponse", obj(forged)).await, Err(Error::Forbidden(m)) if m.contains("created by the form")));

    // Ownership moves with the form; only managers move it.
    let handover = t
        .published(&t.owner, json!({"title": "Handover", "min_fill_seconds": 0, "questions": [{"key": "q", "label": "Q", "question_type": "short_text"}]}))
        .await;
    let hid = uid(&handover);
    let r = t.respond(None, "handover", json!({"q": "hello"})).await;
    let rid = uid(&t.response(&r).await);
    let e = t.k.update(&t.owner, "Form", hid, obj(json!({"owner": "other@acme.test"})), None).await.unwrap_err();
    assert!(matches!(&e, Error::Validation(v) if v[0].field == "owner"), "{e:?}");
    let e = t.k.update(&t.manager, "Form", hid, obj(json!({"owner": "nobody@acme.test"})), None).await.unwrap_err();
    assert_eq!(fields(&e), ["owner"], "forms go to active users only");
    t.k.update(&t.manager, "Form", hid, obj(json!({"owner": "other@acme.test"})), None).await.expect("a manager hands the form over");
    assert!(t.k.get(&t.other, "FormResponse", rid, false).await.is_ok(), "the new owner reads its responses");
    assert!(t.k.get(&t.owner, "FormResponse", rid, false).await.is_err(), "the creator no longer does");
    assert!(t.k.get(&t.owner, "Form", hid, false).await.is_ok(), "but still sees the form they made");
}

// ───────────────────────────── manual entry and edits ─────────────────────────────

async fn manual_entry_and_edits(t: &T, every: &Doc) {
    let fid = uid(every);
    let mut a = every_answers();
    a["mail"] = json!("caller@x.test");
    let out =
        t.action(&t.owner, "Form", fid, "record_response", json!({"answers": a, "respondent_email": "Caller@X.test", "respondent_name": "Phone Caller"})).await;
    assert_eq!(out["entity"], json!("FormResponse"));
    let resp = t.get("FormResponse", out["id"].as_str().unwrap().parse().unwrap()).await;
    assert_eq!(
        (resp["source"].clone(), resp["respondent_email"].clone(), resp["respondent_name"].clone(), resp["created_by"].clone()),
        (json!("Manual Entry"), json!("caller@x.test"), json!("Phone Caller"), json!(t.owner.user.to_string())),
        "the audit names who typed it in"
    );
    let mut bad = every_answers();
    bad["age"] = json!(7);
    let e = t.k.run_action(&t.owner, "Form", fid, "record_response", json!({"answers": bad})).await.unwrap_err();
    assert_eq!(fields(&e), ["age"]);

    // Answered questions keep their type; forms with responses are closed, not deleted.
    let mut doc = t.get("Form", fid).await;
    let questions = doc.get_mut("questions").unwrap().as_array_mut().unwrap();
    questions[13]["question_type"] = json!("nps");
    let patch = obj(json!({"questions": questions.clone()}));
    let e = t.k.update(&t.owner, "Form", fid, patch, None).await.unwrap_err();
    assert_eq!(fields(&e), ["questions[13].question_type"]);
    assert!(matches!(t.k.delete(&t.owner, "Form", fid, None).await, Err(Error::Conflict(m)) if m.contains("has responses")));
    let copy = t.action(&t.owner, "Form", fid, "duplicate", json!({})).await;
    let copy = t.get("Form", copy["id"].as_str().unwrap().parse().unwrap()).await;
    assert_eq!((copy["title"].clone(), copy["status"].clone(), copy["slug"].clone()), (json!("Every Type (copy)"), json!("Draft"), json!("every-type-copy")));
    assert_eq!(copy["questions"].as_array().unwrap().len(), 21);
    t.action(&t.owner, "Form", fid, "close", json!({})).await;
    assert!(matches!(t.call(None, "GET", "/f/every-type", None).await, Err(Error::Conflict(_))));
    t.action(&t.owner, "Form", fid, "publish", json!({})).await;
    t.open(None, "every-type").await;
}

// ───────────────────────────── maintenance ─────────────────────────────

async fn maintenance(t: &T) {
    let form = t
        .published(&t.owner, json!({"title": "Ends Soon", "min_fill_seconds": 0, "questions": [{"key": "q", "label": "Q", "question_type": "short_text"}]}))
        .await;
    t.exec("update e_form set closes_at = now() - interval '1 minute' where tenant_id = $1 and id = $2", uid(&form)).await;
    let spam_before = t.count("select count(*) from e_form_response where tenant_id = $1 and status = 'Spam' and $2::uuid is not null", uid(&form)).await;
    assert!(spam_before >= 2);
    t.exec("update e_form_response set created_at = now() - interval '40 days' where tenant_id = $1 and status = 'Spam' and $2::uuid is not null", uid(&form))
        .await;
    t.exec("update forms_autoresponse set sent_at = now() - interval '3 days' where tenant_id = $1 and $2::uuid is not null", uid(&form)).await;
    ferrum_app_forms::maintenance(&t.k, t.tenant).await.expect("maintenance");
    ferrum_app_forms::maintenance(&t.k, t.tenant).await.expect("maintenance is idempotent");
    assert_eq!(t.get("Form", uid(&form)).await["status"], json!("Closed"));
    assert_eq!(t.count("select count(*) from e_form_response where tenant_id = $1 and status = 'Spam' and $2::uuid is not null", uid(&form)).await, 0);
    assert_eq!(t.count("select count(*) from forms_autoresponse where tenant_id = $1 and $2::uuid is not null", uid(&form)).await, 0);
}

// ───────────────────────────── a signature question (forms_sign, Sign) ─────────────────────────────

/// A second workspace on the same server, with Sign and Forms' connector with it.
async fn notary(t: &T) -> T {
    let tenant =
        t.k.create_tenant(NewTenant {
            slug: "notary".into(),
            name: "Notary".into(),
            admin_email: "admin@notary.test".into(),
            admin_password: "Correct-Horse-9".into(),
            admin_name: None,
            packages: vec!["forms".into(), "forms_sign".into(), "sign".into()],
            settings: Some(json!({"timezone": "UTC"})),
        })
        .await
        .expect("a workspace with Sign");
    let session = t.k.login("notary", "admin@notary.test", "Correct-Horse-9").await.expect("login");
    let admin = t.k.load_ctx(tenant, session.user, Some(session.token_version), "it".into()).await.expect("ctx");
    let owner = user(&t.k, &admin, tenant, "owner@notary.test", "Nora Notary", &["Forms User"]).await;
    t.k.insert(&admin, "SignSettings", obj(json!({"sender_name": "Notary", "public_url": "https://sign.notary.test/"}))).await.expect("Sign's settings");
    T { tenant, admin, owner, ..t.clone() }
}

/// What Sign says on the outbox when a request about a record ends (its payload as Sign writes it), delivered.
async fn sign_says(n: &T, topic: &str, request: Uuid, entity: &str, reference: Uuid, sealed: Option<&str>) {
    let mut tx = n.k.db.tenant_tx(n.tenant).await.unwrap();
    let payload = json!({"request": request.to_string(), "reference_entity": entity, "reference_id": reference.to_string(), "sealed_document": sealed});
    ferrum_kernel::outbox::enqueue(&mut tx, n.tenant, topic, Some("SignRequest"), Some(request), payload).await.unwrap();
    tx.commit().await.unwrap();
    n.drain().await;
}

/// The respondent signs their own answers through Sign. The response waits for the signature (no notice, no record);
/// Sign's end of the request moves it once, forward only, and only for the request Forms made for it; a response set
/// aside voids its request.
async fn a_signature_question_goes_through_sign(t: &T) {
    let n = notary(t).await;
    let mail = json!({"key": "mail", "label": "Email", "question_type": "email", "required": true});
    let mood = json!({"key": "mood", "label": "How was it", "question_type": "short_text"});
    let sig = json!({"key": "sig", "label": "I confirm these answers are mine", "help_text": "Sign with your name", "question_type": "signature"});
    let form = |title: &str, questions: Value, extra: Value| {
        let mut v = json!({"title": title, "min_fill_seconds": 0, "email_question": "mail", "questions": questions});
        v.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap());
        v
    };
    // The definition: one signature, after every question, always asked, by a named person, on a form nobody changes.
    let refused = |v: Value| {
        let n = n.clone();
        async move {
            let e = n.k.insert(&n.owner, "Form", obj(v)).await.unwrap_err();
            fields(&e)
        }
    };
    let sig2 = json!({"key": "sig2", "label": "Again", "question_type": "signature"});
    assert_eq!(refused(form("Early", json!([mail, sig, mood]), json!({}))).await, ["questions[1].question_type"]);
    assert_eq!(refused(form("Twice", json!([mail, sig, sig2]), json!({}))).await, ["questions[2].question_type"]);
    let conditional = json!({"key": "sig", "label": "Sign", "question_type": "signature", "visible_if": "answers.mood == 'x'"});
    assert_eq!(refused(form("Sometimes", json!([mail, mood, conditional]), json!({}))).await, ["questions[2].visible_if"]);
    let nameless = json!({"title": "Nameless", "min_fill_seconds": 0, "questions": [mail, mood, sig]});
    assert_eq!(refused(nameless).await, ["email_question"]);
    assert_eq!(refused(form("Edits", json!([mail, mood, sig]), json!({"allow_edit": "Until Closed"}))).await, ["allow_edit"]);
    assert!(refused(form("Anon", json!([mood, sig]), json!({"anonymous": true, "email_question": null}))).await.contains(&"anonymous".to_string()));
    // Without Sign's connector in the workspace the form cannot be published.
    let draft = t.insert(&t.owner, "Form", form("Needs Sign", json!([mail, mood, sig]), json!({}))).await;
    let e = t.k.run_action(&t.owner, "Form", uid(&draft), "publish", json!({})).await.unwrap_err();
    assert_eq!(fields(&e), ["questions"], "{e:?}");
    assert!(format!("{e:?}").contains("forms_sign"), "{e:?}");

    let signed = n.published(&n.owner, form("Signed Notes", json!([mail, mood, sig]), json!({}))).await;
    let slug = signed["slug"].as_str().unwrap().to_string();
    let answers = |who: &str| json!({"mail": who, "mood": "fine"});
    let respond = |who: &'static str| {
        let (n, slug) = (n.clone(), slug.clone());
        async move {
            let receipt = n.respond(None, &slug, answers(who)).await;
            let resp = n.response(&receipt).await;
            (receipt, resp)
        }
    };
    let (receipt, resp) = respond("ana@example.test").await;
    assert!(receipt["sign_url"].as_str().is_some_and(|u| !u.is_empty()), "the respondent is sent to sign: {receipt}");
    let rid = uid(&resp);
    assert_eq!(resp["signature_status"], json!("Pending"));
    let request: Uuid = resp["signature_ref"].as_str().expect("the request Sign made").parse().unwrap();
    let asked = n.get("SignRequest", request).await;
    assert_eq!(
        (asked["status"].clone(), asked["reference_entity"].clone(), asked["reference_id"].clone()),
        (json!("Sent"), json!("FormResponse"), json!(rid.to_string()))
    );
    let signer = &asked["signers"][0];
    assert_eq!((signer["email"].clone(), signer["delivery"].clone()), (json!("ana@example.test"), json!("Link")), "{signer}");
    n.drain().await;
    assert_eq!(n.notifications(&n.owner, rid).await, 0, "nothing follows a response until it is signed");
    // The way back: Sign was told to send the respondent to the form's page (the installation's https address).
    assert_eq!(asked["signers"][0]["return_url"], json!(format!("https://forms.example.test/forms/f/notary/{slug}?signed=1")), "{signer}");
    // a_repeated_submit_gets_a_fresh_signing_link: the same session posted again is the same response, not a second
    // request, and the respondent is given a link to sign by again.
    let (_, token) = n.open(None, &slug).await;
    let (_, once) = n.send(None, &slug, &token, answers("gus@example.test")).await.unwrap();
    let (_, twice) = n.send(None, &slug, &token, answers("gus@example.test")).await.unwrap();
    assert_eq!(twice["replayed"], json!(true), "{twice}");
    assert!(twice["sign_url"].as_str().is_some_and(|u| !u.is_empty()), "a repeat gets a signing link again: {twice}");
    let gus = uid(&n.response(&once).await);
    assert_eq!(n.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", uid(&signed)).await, 2, "ana's and gus's, once each");
    assert_eq!(n.count("select count(*) from e_sign_request where tenant_id = $1 and reference_id = $2::text", gus).await, 1, "one request");
    // A request Forms did not make for this response, and a record that is not a response, change nothing.
    sign_says(&n, "sign.request_completed", Uuid::now_v7(), "FormResponse", rid, None).await;
    sign_says(&n, "sign.request_completed", request, "Customer", rid, None).await;
    assert_eq!(n.get("FormResponse", rid).await["signature_status"], json!("Pending"));
    // Signed: Sign's sealed file is the response's own copy, and the owner hears of it once.
    let system = Ctx::system(n.tenant, n.k.registry.schema(n.tenant).await.unwrap());
    let sealed = n.k.store_file(&system, Some(("SignRequest", request)), "sealed.pdf", "application/pdf", &pdf("Sealed")).await.unwrap();
    sign_says(&n, "sign.request_completed", request, "FormResponse", rid, sealed["url"].as_str()).await;
    let done = n.get("FormResponse", rid).await;
    assert_eq!(done["signature_status"], json!("Signed"));
    assert!(done["signed_document"].as_str().is_some_and(|u| u.starts_with("/files/") && Some(u) != sealed["url"].as_str()), "{}", done["signed_document"]);
    assert_eq!(n.notifications(&n.owner, rid).await, 1);
    // Forward only: a later end of the same request moves nothing, and tells nobody again.
    sign_says(&n, "sign.request_declined", request, "FormResponse", rid, None).await;
    // (Looked at here, before the next end: a later "completed" would put a wrongly moved response back and hide it.)
    assert_eq!(n.get("FormResponse", rid).await["signature_status"], json!("Signed"), "a signed response is not declined afterwards");
    sign_says(&n, "sign.request_expired", request, "FormResponse", rid, None).await;
    assert_eq!(n.get("FormResponse", rid).await["signature_status"], json!("Signed"), "nor expired");
    sign_says(&n, "sign.request_completed", request, "FormResponse", rid, sealed["url"].as_str()).await;
    assert_eq!((n.get("FormResponse", rid).await["signature_status"].clone(), n.notifications(&n.owner, rid).await), (json!("Signed"), 1));

    // Not signed: declined, withdrawn or out of time. The owner is told once, nothing else follows.
    for (who, topic, status, said) in [
        ("ben@example.test", "sign.request_declined", "Declined", "was not signed"),
        ("cy@example.test", "sign.request_expired", "Expired", "was not signed in time"),
    ] {
        let (_, resp) = respond(who).await;
        let (rid, request): (Uuid, Uuid) = (uid(&resp), resp["signature_ref"].as_str().unwrap().parse().unwrap());
        sign_says(&n, topic, request, "FormResponse", rid, None).await;
        assert_eq!(n.get("FormResponse", rid).await["signature_status"], json!(status));
        let titles = n.text("select coalesce(string_agg(title, '|'), '') from notification where tenant_id = $1 and record_id = $2", rid).await;
        assert!(titles.contains(said) && !titles.contains('|'), "{titles}");
    }

    // A response set aside while it waits voids the request, so nobody signs for it.
    let (_, resp) = respond("di@example.test").await;
    let (rid, request): (Uuid, Uuid) = (uid(&resp), resp["signature_ref"].as_str().unwrap().parse().unwrap());
    n.action(&n.owner, "FormResponse", rid, "mark_spam", json!({})).await;
    assert_eq!(n.get("SignRequest", request).await["status"], json!("Voided"));
    n.drain().await;
    assert_eq!((n.get("FormResponse", rid).await["signature_status"].clone(), n.notifications(&n.owner, rid).await), (json!("Declined"), 0));
}

// ───────────────────────────── a payment question (forms_payments, Payments) ─────────────────────────────

/// A decimal as a record carries it (text or number).
fn dec(v: &Value) -> rust_decimal::Decimal {
    v.as_str().map_or_else(|| v.to_string(), str::to_string).parse().unwrap_or_else(|_| panic!("not a decimal: {v}"))
}

/// A person at a screen, as people who decide on money are.
/// A person at a screen who has just confirmed it is them (Payments asks a step-up for its money decisions).
async fn at_screen(k: &Kernel, ctx: &Ctx) -> Ctx {
    use ferrum_kernel::zones::{Credential, Entry, Placed, Zones};
    let entry = Arc::new(Entry { zones: Arc::new(Zones::default()), placed: Placed::Nowhere, address: "10.1.2.3".into(), credential: Credential::Cookie });
    let c = k.request_ctx_as(ctx.tenant, ctx.user, None, ctx.request_id.clone(), &entry, true).await.expect("at a screen");
    Ctx { proof: ferrum_kernel::controls::Proof::Person { at: Some(chrono::Utc::now()), staff: true }, ..c }
}

/// Every job due, taking only rows no other runner holds.
async fn run_jobs(k: &Kernel) {
    for _ in 0..20 {
        let mut tx = k.db.system_tx().await.expect("tx");
        sqlx::query("update job set run_at = now() where id in (select id from job where status = 'queued' and run_at > now() for update skip locked)")
            .execute(&mut *tx)
            .await
            .expect("jobs due");
        tx.commit().await.expect("commit");
        if k.run_jobs_once(4).await.unwrap_or(0) == 0 {
            break;
        }
    }
}

/// A workspace with Payments and Forms' connector: a company, a manual payment account in INR, a person who marks money received.
struct Shop {
    n: T,
    account: Uuid,
    cashier: Ctx,
}

async fn shop(t: &T) -> Shop {
    let tenant =
        t.k.create_tenant(NewTenant {
            slug: "shop".into(),
            name: "Shop".into(),
            admin_email: "admin@shop.test".into(),
            admin_password: "Correct-Horse-9".into(),
            admin_name: None,
            packages: vec!["forms".into(), "forms_payments".into(), "payments".into()],
            settings: Some(json!({"timezone": "Asia/Kolkata"})),
        })
        .await
        .expect("a workspace with Payments");
    let session = t.k.login("shop", "admin@shop.test", "Correct-Horse-9").await.expect("login");
    let admin = t.k.load_ctx(tenant, session.user, Some(session.token_version), "it".into()).await.expect("ctx");
    let owner = user(&t.k, &admin, tenant, "owner@shop.test", "Sam Shopkeeper", &["Forms User"]).await;
    let n = T { tenant, admin: admin.clone(), owner, ..t.clone() };
    let a = at_screen(&n.k, &admin).await;
    let inr = n.find_one("Currency", json!({"code": "INR"})).await;
    let company = uid(&n.insert(&a, "Company", json!({"company_name": "Shop Co", "abbr": "SC", "default_currency": inr["id"]})).await);
    let bank = n.find_one("Account", json!({"account_name": "Primary Bank", "company": company.to_string()})).await;
    // A form names no customer: the account's customer for when none is named takes the money (Payments' Y1).
    let walk_in = uid(&n.insert(&a, "Customer", json!({"customer_name": "Walk-in"})).await);
    let account = uid(&n
        .insert(
            &a,
            "PaymentAccount",
            json!({"account_name": "Bank transfer", "company": company.to_string(), "currency": inr["id"], "capture": "Automatic",
                   "clearing_account": bank["id"], "instructions": "Pay to account 12345", "default_customer": walk_in.to_string()}),
        )
        .await);
    run_jobs(&n.k).await;
    let cashier = user(&n.k, &admin, tenant, "cashier@shop.test", "Cass Cashier", &["Payments Manager"]).await;
    let cashier = at_screen(&n.k, &cashier).await;
    Shop { n, account, cashier }
}

/// The respondent pays after sending, through Payments: the amount is the server's, the response waits for the money, and
/// Payments' events (hints, read back, each once) move it forward only.
async fn a_payment_question_goes_through_payments(t: &T) {
    let s = shop(t).await;
    let n = &s.n;
    // Without the connector no form with a payment question is published (the first words of `unavailable`).
    let plain = t
        .insert(&t.owner, "Form", json!({"title": "No Payments", "questions": [{"key": "pay", "label": "Fee", "question_type": "payment", "amount": "5"}]}))
        .await;
    let e = t.k.run_action(&t.owner, "Form", uid(&plain), "publish", json!({})).await.unwrap_err();
    assert!(format!("{e:?}").contains("forms_payments"), "without_the_connector_a_payment_form_is_not_published: {e:?}");
    let form = |title: &str, extra: Value| {
        let mut v = json!({"title": title, "min_fill_seconds": 0, "fpay_account": s.account.to_string(), "questions": [
            {"key": "qty", "label": "Quantity", "question_type": "number", "required": true},
            {"key": "total", "label": "Total", "question_type": "calculated", "formula": "[qty] * 250"},
            {"key": "pay", "label": "Your order", "question_type": "payment", "amount_question": "total"}]});
        v.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap());
        v
    };
    let order = n.published(&n.owner, form("Order", json!({}))).await;
    let slug = order["slug"].as_str().unwrap().to_string();
    let intents = "select count(*) from e_payment_intent where tenant_id = $1 and source_id = $2::text";

    // the_amount_is_computed_on_the_server
    let (_, token) = n.open(None, &slug).await;
    let forged = n.send(None, &slug, &token, json!({"qty": 3, "total": "1"})).await.unwrap_err();
    assert_eq!(fields(&forged), ["total"], "a calculated value sent by a client is refused");
    let receipt = n.respond(None, &slug, json!({"qty": 3})).await;
    assert!(receipt["pay_url"].as_str().is_some_and(|u| !u.is_empty()), "{receipt}");
    let resp = n.response(&receipt).await;
    let rid = uid(&resp);
    assert_eq!((resp["payment_status"].clone(), dec(&resp["payment_amount"]), resp["payment_currency"].clone()), (json!("Pending"), 750.into(), json!("INR")));
    let pi: Uuid = resp["payment_ref"].as_str().expect("its payment").parse().unwrap();
    let p = n.get("PaymentIntent", pi).await;
    assert_eq!(
        (dec(&p["amount"]), p["source_entity"].clone(), p["source_id"].clone(), p["purpose"].clone()),
        (750.into(), json!("FormResponse"), json!(rid.to_string()), json!("form"))
    );
    assert_eq!(n.count(intents, rid).await, 1, "one payment");
    // a_repeated_submit_gets_the_same_payment_page: the same session posted again is the same response and the same
    // payment, and the respondent is handed its page again (a lost answer strands no one).
    let (_, again) = n.open(None, &slug).await;
    let (_, once) = n.send(None, &slug, &again, json!({"qty": 2})).await.unwrap();
    let (_, twice) = n.send(None, &slug, &again, json!({"qty": 2})).await.unwrap();
    assert_eq!(twice["number"], once["number"], "{twice}");
    assert!(once["pay_url"].as_str().is_some_and(|u| !u.is_empty()) && twice["pay_url"] == once["pay_url"], "a repeat gets the payment page again: {twice}");
    assert_eq!(n.count(intents, uid(&n.response(&once).await)).await, 1, "one payment for the repeat");

    // follow_up_waits_for_payment
    n.drain().await;
    assert_eq!(n.notifications(&n.owner, rid).await, 0, "nothing follows a response until it is paid");
    assert!(n.get("FormResponse", rid).await["notified_at"].is_null());
    n.action(&s.cashier, "PaymentIntent", pi, "mark_received", json!({"amount": "750", "reference": "TRF-1"})).await;
    n.drain().await;
    assert_eq!(n.get("FormResponse", rid).await["payment_status"], json!("Paid"));
    assert_eq!(n.notifications(&n.owner, rid).await, 1);
    assert!(!n.get("FormResponse", rid).await["notified_at"].is_null());

    // paid_once_whatever_the_event_repeats: the same event again, with new ids, does nothing more
    for _ in 0..2 {
        let mut tx = n.k.db.tenant_tx(n.tenant).await.unwrap();
        let payload = json!({"intent": pi.to_string(), "source_entity": "FormResponse", "source_id": rid.to_string(), "purpose": "form", "status": "Captured"});
        ferrum_kernel::outbox::enqueue(&mut tx, n.tenant, "payments.intent_captured", Some("PaymentIntent"), Some(pi), payload).await.unwrap();
        tx.commit().await.unwrap();
        n.drain().await;
    }
    assert_eq!(
        (n.notifications(&n.owner, rid).await, n.get("FormResponse", rid).await["payment_status"].clone()),
        (1, json!("Paid")),
        "one notice, still paid"
    );

    // a_payment_of_another_response_changes_nothing: an event whose intent is not the response's payment
    let receipt2 = n.respond(None, &slug, json!({"qty": 1})).await;
    let second = n.response(&receipt2).await;
    let (rid2, pi2): (Uuid, Uuid) = (uid(&second), second["payment_ref"].as_str().unwrap().parse().unwrap());
    {
        let mut tx = n.k.db.tenant_tx(n.tenant).await.unwrap();
        let payload =
            json!({"intent": pi.to_string(), "source_entity": "FormResponse", "source_id": rid2.to_string(), "purpose": "form", "status": "Captured"});
        ferrum_kernel::outbox::enqueue(&mut tx, n.tenant, "payments.intent_captured", Some("PaymentIntent"), Some(pi), payload).await.unwrap();
        tx.commit().await.unwrap();
    }
    n.drain().await;
    assert_eq!(n.get("FormResponse", rid2).await["payment_status"], json!("Pending"), "another payment's event moves nothing");

    // money_after_expiry_is_returned_and_the_response_stays_expired: the payment is voided, the response ends Expired and
    // the owner hears once; a capture event after that moves nothing
    let system = Ctx::system(n.tenant, n.k.registry.schema(n.tenant).await.unwrap());
    n.k.run_action(&system, "PaymentIntent", pi2, "void", json!({"reason": "test"})).await.expect("void");
    n.drain().await;
    run_jobs(&n.k).await;
    n.drain().await;
    assert_eq!(n.get("FormResponse", rid2).await["payment_status"], json!("Expired"));
    assert_eq!(n.notifications(&n.owner, rid2).await, 1, "told once, no record");
    {
        let mut tx = n.k.db.tenant_tx(n.tenant).await.unwrap();
        let payload =
            json!({"intent": pi2.to_string(), "source_entity": "FormResponse", "source_id": rid2.to_string(), "purpose": "form", "status": "Captured"});
        ferrum_kernel::outbox::enqueue(&mut tx, n.tenant, "payments.intent_captured", Some("PaymentIntent"), Some(pi2), payload).await.unwrap();
        tx.commit().await.unwrap();
    }
    n.drain().await;
    assert_eq!((n.get("FormResponse", rid2).await["payment_status"].clone(), n.notifications(&n.owner, rid2).await), (json!("Expired"), 1));

    // the_limit_counts_pending_not_expired
    let limited = n.published(&n.owner, form("Limited", json!({"response_limit": 1}))).await;
    let lslug = limited["slug"].as_str().unwrap().to_string();
    let first = n.respond(None, &lslug, json!({"qty": 1})).await;
    // The form closes when its limit is reached (a Pending response counts), so nobody else gets the page.
    let e = n.call(None, "GET", &format!("/f/{lslug}"), None).await.unwrap_err();
    assert_eq!(e.code(), "conflict", "a Pending response holds the place: {e:?}");
    let held = n.response(&first).await;
    let held_pi: Uuid = held["payment_ref"].as_str().unwrap().parse().unwrap();
    n.k.run_action(&system, "PaymentIntent", held_pi, "void", json!({"reason": "test"})).await.expect("void");
    n.drain().await;
    run_jobs(&n.k).await;
    n.drain().await;
    // The owner opens the form again (status is the actions' to set): the Expired response no longer counts.
    n.action(&n.owner, "Form", uid(&limited), "publish", json!({})).await;
    let (_, token) = n.open(None, &lslug).await;
    assert!(n.send(None, &lslug, &token, json!({"qty": 1})).await.is_ok(), "an Expired response gives its place back");

    // a_paid_forms_account_is_checked_when_published
    // A paid form's account is checked when the form is published: one switched off, or one without a customer for payers
    // nobody names (a form names none), is refused there, naming the account, never found by a respondent.
    let at = at_screen(&n.k, &n.admin).await;
    let base = n.get("PaymentAccount", s.account).await;
    let acct = |name: &str, extra: Value| {
        let mut v = json!({"account_name": name, "company": base["company"], "currency": base["currency"], "clearing_account": base["clearing_account"]});
        v.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap());
        v
    };
    let off = uid(&n.insert(&at, "PaymentAccount", acct("Off", json!({"disabled": true, "default_customer": base["default_customer"]}))).await);
    let nameless = uid(&n.insert(&at, "PaymentAccount", acct("Nobody", json!({}))).await);
    for (account, words) in [(off, "the payment account Off is switched off"), (nameless, "the payment account Nobody has no customer")] {
        let draft = n.insert(&n.owner, "Form", form("Unpayable", json!({"fpay_account": account.to_string()}))).await;
        let e = n.k.run_action(&n.owner, "Form", uid(&draft), "publish", json!({})).await.unwrap_err();
        assert_eq!(fields(&e), ["fpay_account"], "a_paid_forms_account_is_checked_when_published: {e:?}");
        assert!(format!("{e:?}").contains(words), "{e:?}");
    }
    // An account that loses it after the form was published: the page says the form cannot take payment, the owner is told
    // once (in-app), and an answer sent from a page opened before is refused the same way, keeping nothing.
    let spare = uid(&n.insert(&at, "PaymentAccount", acct("Spare", json!({"default_customer": base["default_customer"]}))).await);
    let later = n.published(&n.owner, form("Later", json!({"fpay_account": spare.to_string()}))).await;
    let later_slug = later["slug"].as_str().unwrap().to_string();
    let (_, token) = n.open(None, &later_slug).await;
    n.k.update(&at, "PaymentAccount", spare, obj(json!({"default_customer": null})), None).await.expect("the account's customer taken off");
    for _ in 0..2 {
        let e = n.call(None, "GET", &format!("/f/{later_slug}"), None).await.unwrap_err();
        assert_eq!(e.code(), "unavailable", "{e:?}");
        assert!(e.to_string().contains("this form cannot take payment right now"), "{e}");
    }
    let e = n.send(None, &later_slug, &token, json!({"qty": 1})).await.unwrap_err();
    assert!(e.to_string().contains("this form cannot take payment right now"), "{e}");
    assert_eq!(n.notifications(&n.owner, uid(&later)).await, 1, "the owner is told once");
    assert_eq!(n.count("select count(*) from e_form_response where tenant_id = $1 and form = $2", uid(&later)).await, 0, "no response was kept");
}
