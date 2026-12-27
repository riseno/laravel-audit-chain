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
pub use chain::{
    Actor, Chain, Events, Export, ImportedEvent, PendingEvent, PendingStore, Problem, Verification,
};
pub use error::Error;
#[cfg(feature = "organization")]
pub use integrations::organization::enable_row_level_security;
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

/// The package's tables, which `enable_row_level_security` puts under laravel-organization's
/// row-level security in a shared database (its `rls::enable` takes only scoped models' tables):
///
/// ```no_run
/// # #[cfg(feature = "organization")]
/// pub async fn migrate(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
///     laravel_audit_chain::enable_row_level_security(tx).await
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
    pub use crate::{Actor, AuditChainServiceProvider, AuditEvent, Chain, Error, audit};
}
