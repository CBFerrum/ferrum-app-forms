//! Forms and Surveys: one engine for forms, surveys and quizzes.
//!
//! * `Form` holds the definition — questions of 21 types with validations, CEL conditional logic
//!   over `answers`, page skips — and the response rules: when it is open, who may respond and
//!   how often, spam traps, notifications, an autoresponse, quiz grading and a record created
//!   from each response (a Lead, a Ticket, any entity) through a checked field mapping.
//! * `FormResponse` is one response, checked and normalized on the server. Respondents reach the
//!   forms through a `Site` (`/api/site/{tenant}/forms/...` and `/api/app/forms/...`); owners
//!   and AI agents use the generic API, the documents' actions, the reports and the analytics
//!   endpoints — see `packages/forms/README.md`.
//! * After a response commits, an outbox sink creates its record and sends the notifications
//!   once; `maintenance` closes forms past their closing time and purges old spam.

mod analytics;
mod answers;
mod api;
mod draft;
mod files;
mod filter;
mod form;
mod invitation;
mod keys;
mod lang;
mod logic;
mod mapping;
mod model;
mod payments;
mod pipe;
mod reports;
mod response;
mod revise;
mod signature;
mod site;
mod template;
mod token;
mod upkeep;
mod withhold;
mod xlsx;

use ferrum_domain::reports::ReportSource;
use ferrum_kernel::{Ctx, DocHook, HookRegistry, Kernel, Result};
use ferrum_meta::Schema;
use std::sync::Arc;
use uuid::Uuid;

pub(crate) const PACKAGE: &str = "forms";

/// Request ids of the engine's own work. Responses can only be written under one.
pub(crate) const ENGINE_PREFIX: &str = "forms-";

/// The engine context of a workspace: full rights, its request id marking forms' own writes.
pub(crate) fn engine(tenant: Uuid, schema: Arc<Schema>) -> Ctx {
    let mut c = Ctx::system(tenant, schema);
    c.request_id = format!("{ENGINE_PREFIX}{}", Uuid::now_v7());
    c
}

pub(crate) fn engine_of(ctx: &Ctx) -> Ctx {
    let mut c = engine(ctx.tenant, ctx.schema.clone());
    c.fy_start_month = ctx.fy_start_month;
    c
}

/// Whether the workspace has the Mail app (emails are `Communication` records it sends).
pub(crate) fn mail_installed(ctx: &Ctx) -> bool {
    ctx.schema.packages.iter().any(|p| p == "comms") && ctx.schema.entity("Communication").is_some()
}

/// Whether this workspace can send email: through the Mail app, or the server's own mailer.
pub(crate) fn can_email(k: &ferrum_kernel::Kernel, ctx: &Ctx) -> bool {
    mail_installed(ctx) || k.mailer.is_some()
}

include!(concat!(env!("OUT_DIR"), "/packages.rs"));
include!(concat!(env!("OUT_DIR"), "/ui.rs"));

/// This app's manifest (`app.yaml`).
pub const MANIFEST: &str = include_str!("../app.yaml");

/// The manifest of the connector app with Sign (`connectors/sign/app.yaml`): its package is `forms_sign`, its code this
/// crate's (`signature.rs`). It ships with Forms.
pub const CONNECTOR_MANIFEST: &str = include_str!("../connectors/sign/app.yaml");

/// The manifest of the connector app with Payments (`connectors/payments/app.yaml`): its package is `forms_payments`, its
/// code this crate's (`payments.rs`). It ships with Forms.
pub const PAYMENTS_CONNECTOR_MANIFEST: &str = include_str!("../connectors/payments/app.yaml");

/// This app's metadata packages, embedded at build time.
pub fn packages() -> std::result::Result<Vec<ferrum_meta::Package>, ferrum_meta::MetaError> {
    ferrum_meta::catalog::load_embedded(EMBEDDED)
}

/// Registers this app's document hooks, its outbox sink and its web endpoints. Call it inside the platform's
/// registration of the app, `hooks.app("forms", …)`: Forms takes its own vault handle there (its keys, `keys.rs`).
pub fn register(hooks: &mut HookRegistry) {
    let vault = hooks.vault();
    keys::remember(vault.clone());
    let form: Arc<dyn DocHook> = Arc::new(form::FormHook);
    keys::remember_for(&form, vault);
    hooks
        .register("Form", form)
        .register("FormResponse", Arc::new(response::ResponseHook))
        .register("FormTemplate", Arc::new(template::TemplateHook))
        .register("FormInvitation", Arc::new(invitation::InvitationHook))
        .add_event_sink(Arc::new(response::FormsSink))
        .add_site(PACKAGE, Arc::new(site::FormsSite));
}

/// This app's reports.
pub fn reports() -> Vec<Arc<dyn ReportSource>> {
    vec![Arc::new(reports::FormsReports)]
}

/// One workspace's upkeep, which the platform runs about once a minute where Forms is installed, on whichever replica is
/// free, and may run again.
pub async fn maintenance(k: &Kernel, tenant: Uuid) -> Result<()> {
    upkeep::run(k, tenant).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn packages_are_valid() {
        let mut all = ferrum_domain::packages().expect("platform packages");
        all.extend(ferrum_app_erp::packages().expect("ERP's packages"));
        all.extend(ferrum_app_sign::packages().expect("Sign's packages"));
        all.extend(ferrum_app_payments::packages().expect("Payments' packages"));
        all.extend(super::packages().expect("app packages"));
        let catalog = ferrum_meta::Catalog::from_packages(all).unwrap_or_else(|e| panic!("{e}"));
        let schema = ferrum_meta::effective::build(&catalog, &["forms".to_string()], &[], 1).unwrap_or_else(|e| panic!("{e}"));
        assert!(schema.warnings.is_empty(), "{:?}", schema.warnings);
        // The connector with Sign: its uses are of Sign's operations, at the versions it was built for.
        let installed = ["forms", "forms_sign", "sign"].map(String::from);
        let with_sign = ferrum_meta::effective::build(&catalog, &installed, &[], 1).unwrap_or_else(|e| panic!("{e}"));
        assert!(with_sign.warnings.is_empty(), "{:?}", with_sign.warnings);
        let uses: Vec<&str> = catalog.package(super::signature::PACKAGE).unwrap().manifest.uses.iter().map(|u| u.capability.as_str()).collect();
        assert_eq!(uses, ["sign.sign_request.create", "sign.sign_request.signing_link", "sign.sign_request.void"]);
        assert!(super::CONNECTOR_MANIFEST.contains("packages: [forms_sign]"));
        // The connector with Payments: its uses are of Payments' operations, at the versions it was built for.
        let installed = ["forms", "forms_payments", "payments"].map(String::from);
        let with_payments = ferrum_meta::effective::build(&catalog, &installed, &[], 1).unwrap_or_else(|e| panic!("{e}"));
        assert!(with_payments.warnings.is_empty(), "{:?}", with_payments.warnings);
        let uses: Vec<(&str, &str)> =
            catalog.package(super::payments::PACKAGE).unwrap().manifest.uses.iter().map(|u| (u.capability.as_str(), u.version.as_str())).collect();
        assert_eq!(
            uses,
            [
                ("payments.payment_intent.create", "^0.1"),
                ("payments.payment_intent.read", "^0.1"),
                ("payments.payment_intent.void", "^0.1"),
                ("payments.payment_account.read", "^0.1")
            ]
        );
        assert!(super::PAYMENTS_CONNECTOR_MANIFEST.contains("packages: [forms_payments]"));
        assert!(ferrum_apps::AppManifest::parse(super::PAYMENTS_CONNECTOR_MANIFEST).is_ok(), "connectors/payments/app.yaml");
        let form = schema.entity("Form").expect("Form");
        assert_eq!(
            form.def.actions.len(),
            10,
            "the form's actions: publish, close, duplicate, record_response, allow_embedding, prefill_link, send_survey, results, export, open"
        );
        assert!(schema.entity("FormResponse").is_some_and(|e| e.def.owner_fields == ["form_owner"]));
        // The operations of a custom front end: open and send answers, for anyone, through the visitor role (the platform's
        // rules for callers outside the workspace run when the package loads).
        let contract = |entity: &str, name: &str| {
            let a = schema.entity(entity).and_then(|e| e.def.actions.iter().find(|a| a.name == name)).unwrap_or_else(|| panic!("{entity}.{name}"));
            (a.collection, a.contract.as_ref().map(|c| c.audience))
        };
        assert_eq!(contract("Form", "open"), (true, Some(ferrum_meta::api::Audience::Anyone)));
        assert_eq!(contract("FormResponse", "submit_answers"), (true, Some(ferrum_meta::api::Audience::Anyone)));
        assert!(catalog.package("forms").unwrap().manifest.roles.iter().any(|r| r.name == "Forms Visitor" && r.visitor));
        assert!(super::MANIFEST.contains("packages: [forms]"));
    }

    #[test]
    fn every_seed_template_parses() {
        for pkg in super::packages().expect("app packages") {
            for seed in pkg.manifest.seed.iter().filter(|s| s.entity == "FormTemplate") {
                for record in &seed.records {
                    let name = record.get("template_name").and_then(serde_json::Value::as_str).unwrap_or("?");
                    let rows: Vec<_> = record["questions"].as_array().expect("questions").iter().map(|q| q.as_object().expect("a question").clone()).collect();
                    let quiz = record.get("kind").and_then(serde_json::Value::as_str) == Some("Quiz");
                    let (def, errors) = crate::model::Definition::parse(&rows, chrono_tz::UTC, quiz);
                    assert!(errors.is_empty(), "{name}: {errors:?}");
                    let metric = record.get("survey_metric").and_then(serde_json::Value::as_str).unwrap_or("None");
                    if metric != "None" {
                        let key = record.get("metric_question").and_then(serde_json::Value::as_str).unwrap_or_default();
                        let kind = def.question(key).map(|q| q.kind);
                        assert!(
                            matches!(kind, Some(crate::model::Kind::Rating | crate::model::Kind::Nps)),
                            "{name}: the metric question {key} is a rating or nps question"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn every_visible_action_has_a_contract() {
        for pkg in super::packages().expect("app packages") {
            for e in &pkg.entities {
                for a in e.actions.iter().filter(|a| !a.hidden) {
                    let c = a.contract.as_ref().unwrap_or_else(|| panic!("{}.{} has no contract", e.name, a.name));
                    assert!(c.effect.is_some() && c.returns.is_some() && c.completion.is_some(), "{}.{}: effect, returns and completion", e.name, a.name);
                }
            }
        }
    }

    #[test]
    fn the_interface_is_a_release_the_platform_takes() {
        let m = ferrum_apps::AppManifest::parse(super::MANIFEST).expect("app.yaml");
        assert_eq!(m.routes(), vec![("forms".to_string(), vec![])]);
        assert_eq!(m.public_paths(), vec!["forms/f"], "the page a respondent opens needs no sign-in");
        let files = super::UI.iter().map(|(p, b)| (p.to_string(), b.to_vec())).collect();
        let ui = ferrum_apps::ui::prepare("forms", files).expect("ui/dist is an interface release");
        assert!(super::UI.iter().any(|(p, _)| *p == "index.html") && !super::UI.iter().any(|(p, _)| p.starts_with('.')), "{}", ui.digest);
    }
}
