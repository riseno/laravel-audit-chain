#![doc = include_str!("../README.md")]

mod chain;
mod console;
mod error;
pub mod events;
mod integrations;
mod models;
mod service_provider;
pub mod sinks;

pub use async_trait::async_trait;
pub use chain::{Chain, PendingEvent, Problem, Verification};
pub use chain::{Export, PendingStore};
pub use error::Error;
pub use models::{Anchor, AuditEvent, Head};
pub use service_provider::{AuditChainServiceProvider, migrations};

/// An event to record in the current chain: the current organization's with the `organization`
/// feature, which fails closed outside one, else the application's. It's
/// `Chain::current().record(action)`.
///
/// ```no_run
/// use laravel_audit_chain::audit;
///
/// # async fn example(member: impl laravel::model::Model) -> laravel::Result<()> {
/// audit("member.invited").by(&member).await?;
/// # Ok(()) }
/// ```
pub fn audit(action: impl Into<String>) -> PendingEvent {
    Chain::current().record(action)
}

/// The package's tables, for an application's migration that names them, such as one turning on
/// laravel-organization's row-level security in a shared database:
///
/// ```no_run
/// # #[cfg(feature = "organization")]
/// pub async fn migrate(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
///     for table in laravel_audit_chain::TABLES {
///         laravel_organization::rls::enable(tx, table).await?;
///     }
///     Ok(())
/// }
/// ```
pub const TABLES: [&str; 4] = [
    "audit_chain_events",
    "audit_chain_heads",
    "audit_chain_cursors",
    "audit_chain_purges",
];

/// What most code needs: `use laravel_audit_chain::prelude::*;`.
pub mod prelude {
    pub use crate::{AuditChainServiceProvider, AuditEvent, Chain, Error, audit};
}
