use std::sync::Arc;

use laravel::config::{Config, Env};
use laravel::container::{Inject, Registrar};
use laravel::foundation::ServiceProvider;
use laravel::http::Json;
use serde_json::json;

use crate::Error;
use crate::sinks::Sink;
use crate::sinks::elastic::ElasticEnv;

laravel::db::migrations!(fn package_migrations = "database/migrations");

/// The package's migrations, the `audit_chain_*` tables and their triggers, which the provider
/// registers. With laravel-organization's database for each organization, add them to each
/// organization's too, where its chain is:
///
/// ```no_run
/// # #[cfg(feature = "organization")]
/// # fn example(tenant_migrations: laravel::db::Migrations) {
/// let isolation = laravel_organization::DatabasePerOrganization::new()
///     .migrations(tenant_migrations)
///     .migrations(laravel_audit_chain::migrations());
/// # }
/// ```
#[must_use]
pub fn migrations() -> laravel::db::Migrations {
    package_migrations()
}

/// Registers audit chains: the `audit_chain_*` migrations, a JSON body for the package's
/// [`Error`]s, and the commands with their schedule.
///
/// ```no_run
/// use laravel::Application;
/// use laravel_audit_chain::AuditChainServiceProvider;
///
/// let app = Application::configure().with_providers(|providers| {
///     providers.add(AuditChainServiceProvider::new());
/// });
/// # let _ = app;
/// ```
#[derive(Clone, Default)]
pub struct AuditChainServiceProvider {
    anchor_disk: Option<String>,
    sinks: Vec<Arc<dyn Sink>>,
}

impl std::fmt::Debug for AuditChainServiceProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AuditChainServiceProvider")
            .field("anchor_disk", &self.anchor_disk)
            .field(
                "sinks",
                &self
                    .sinks
                    .iter()
                    .map(|sink| sink.name())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl AuditChainServiceProvider {
    /// The provider, with no anchor disk and no sinks.
    ///
    /// ```
    /// let provider = laravel_audit_chain::AuditChainServiceProvider::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The disk anchors are written to, under `audit-anchors/` whatever the disk's name: ideally a
    /// bucket with Object Lock, which the application may write to and not delete from.
    /// `AUDIT_ANCHOR_DISK` names one when this isn't called.
    ///
    /// ```
    /// let provider = laravel_audit_chain::AuditChainServiceProvider::new().anchor_disk("anchors");
    /// ```
    #[must_use]
    pub fn anchor_disk(mut self, disk: impl Into<String>) -> Self {
        self.anchor_disk = Some(disk.into());
        self
    }

    /// A store the chains are shipped to, as well as kept in the database. With one, `audit:ship`
    /// runs hourly and `audit:reconcile` daily at 03:30.
    ///
    /// ```
    /// use laravel_audit_chain::AuditChainServiceProvider;
    /// use laravel_audit_chain::sinks::ElasticSink;
    ///
    /// let provider = AuditChainServiceProvider::new().sink(ElasticSink::from_env());
    /// ```
    #[must_use]
    pub fn sink(mut self, sink: impl Sink) -> Self {
        self.sinks.push(Arc::new(sink));
        self
    }
}

impl ServiceProvider for AuditChainServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(AnchorDisk(
            self.anchor_disk
                .clone()
                .or_else(|| env.get("AUDIT_ANCHOR_DISK")),
        ));
        config.set(ElasticEnv::read(env));
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(package_migrations());
        crate::console::register(app);
        #[cfg(feature = "organization")]
        crate::integrations::organization::register(app);
        if !self.sinks.is_empty() {
            crate::console::schedule_sinks(app);
        }
        app.instance(Settings {
            anchor_disk: anchor_disk(app.config()),
            sinks: self.sinks.clone(),
        });
        // The short message and the code for a client, the hint for the developer alone...
        app.errors().render(|error: &Error, request, status| {
            if !request.expects_json() {
                return None;
            }
            let mut body = json!({ "message": error.to_string(), "code": error.code() });
            if laravel::config().app.debug {
                body["hint"] = json!(error.hint());
            }
            Some((status, Json(body)))
        });
    }
}

/// What the provider was given, for the commands.
pub(crate) struct Settings {
    pub(crate) anchor_disk: Option<String>,
    pub(crate) sinks: Vec<Arc<dyn Sink>>,
}

pub(crate) async fn settings() -> laravel::Result<Inject<Settings>> {
    laravel::resolve::<Settings>().await
}

/// The anchor disk, the provider's or `AUDIT_ANCHOR_DISK`, in the config while the application
/// registers, for its schedule.
struct AnchorDisk(Option<String>);

pub(crate) fn anchor_disk(config: &Config) -> Option<String> {
    config.get::<AnchorDisk>().and_then(|disk| disk.0.clone())
}
