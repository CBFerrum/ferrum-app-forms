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
mod draft;
mod files;
mod filter;
mod form;
pub mod guard;
mod invitation;
mod keys;
mod lang;
mod logic;
mod mapping;
mod model;
mod pipe;
mod reports;
mod response;
mod revise;
mod site;
mod template;
mod token;
mod upkeep;
mod withhold;
mod xlsx;

use ferrum_domain::reports::ReportSource;
use ferrum_kernel::{Ctx, HookRegistry, Kernel, Result};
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

/// This app's metadata packages, embedded at build time.
pub fn packages() -> std::result::Result<Vec<ferrum_meta::Package>, ferrum_meta::MetaError> {
    ferrum_meta::catalog::load_embedded(EMBEDDED)
}

/// Registers this app's document hooks, its outbox sink and its web endpoints. Call it inside the platform's
/// registration of the app, `hooks.app("forms", …)`: Forms takes its own vault handle there (its keys, `keys.rs`).
pub fn register(hooks: &mut HookRegistry) {
    keys::remember(hooks.vault());
    hooks
        .register("Form", Arc::new(form::FormHook))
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
        all.extend(super::packages().expect("app packages"));
        let catalog = ferrum_meta::Catalog::from_packages(all).unwrap_or_else(|e| panic!("{e}"));
        let schema = ferrum_meta::effective::build(&catalog, &["forms".to_string()], &[], 1).unwrap_or_else(|e| panic!("{e}"));
        assert!(schema.warnings.is_empty(), "{:?}", schema.warnings);
        let form = schema.entity("Form").expect("Form");
        assert_eq!(
            form.def.actions.len(),
            9,
            "the form's actions: publish, close, duplicate, record_response, allow_embedding, prefill_link, send_survey, results, export"
        );
        assert!(schema.entity("FormResponse").is_some_and(|e| e.def.owner_fields == ["form_owner"]));
        assert!(super::MANIFEST.contains("packages: [forms]"));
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
