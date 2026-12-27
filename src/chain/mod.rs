mod actor;
mod anchor;
mod events;
mod export;
pub(crate) mod hash;
mod import;
mod record;
pub(crate) mod verify;

use std::future::Future;

pub use actor::Actor;
pub use events::Events;
pub use export::{Export, PendingStore};
pub use import::ImportedEvent;
pub use record::PendingEvent;
pub use verify::{Problem, Verification};

use crate::Head;
use crate::integrations::organization::{organization, platform};
use crate::models::head::HeadRow;

/// An audit chain: the current one, or the application's.
///
/// ```no_run
/// use laravel_audit_chain::prelude::*;
///
/// # async fn example() -> laravel::Result<()> {
/// let event = Chain::current().record("request.approved").await?;
/// let report = Chain::current().verify().await?;
/// Chain::platform().record("organization.suspended").await?;
/// # Ok(()) }
/// ```
///
/// With the `organization` feature, [`current`](Self::current) is the current organization's
/// chain, in its database with a database for each, and fails closed outside one. Without it, the
/// application has one chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chain {
    platform: bool,
}

impl Chain {
    /// The chain of the organization current when it's used, or the application's without the
    /// `organization` feature.
    ///
    /// ```
    /// let chain = laravel_audit_chain::Chain::current();
    /// ```
    #[must_use]
    pub const fn current() -> Self {
        Self { platform: false }
    }

    /// The application's chain, for what operators and the platform do: on the central database,
    /// from inside an organization too.
    ///
    /// ```
    /// let chain = laravel_audit_chain::Chain::platform();
    /// ```
    #[must_use]
    pub const fn platform() -> Self {
        Self { platform: true }
    }

    /// An event to record in this chain, named by what was done, such as `request.approved`.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// laravel_audit_chain::Chain::platform()
    ///     .record("plugin.enabled")
    ///     .by_system("ops")
    ///     .subject("plugin", "aws-identity-center")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn record(self, action: impl Into<String>) -> PendingEvent {
        PendingEvent::new(self, action.into())
    }

    /// The chain's head, `None` before its first event.
    ///
    /// # Errors
    ///
    /// laravel-organization's `NoCurrentOrganization` for the current chain outside an
    /// organization, and the database's.
    pub async fn head(self) -> laravel::Result<Option<Head>> {
        self.run(async |organization_id| {
            Ok(HeadRow::query()
                .filter(HeadRow::organization_id.eq(organization_id))
                .first()
                .await?
                .map(Head::from))
        })
        .await
    }

    /// Walks the chain from its first event to its head, recomputing each hash.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let report = laravel_audit_chain::Chain::current().verify().await?;
    /// assert!(report.is_intact(), "{:?}", report.problems);
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`head`](Self::head).
    pub async fn verify(self) -> laravel::Result<Verification> {
        self.run(verify::verify).await
    }

    /// The chain's organization ID: `0` for the application's.
    pub(crate) fn organization_id(self) -> laravel::Result<i64> {
        if self.platform { Ok(0) } else { organization() }
    }

    /// Runs `work` with the chain's organization ID, on the chain's database.
    pub(crate) async fn run<T, F>(self, work: impl FnOnce(i64) -> F) -> laravel::Result<T>
    where
        F: Future<Output = laravel::Result<T>>,
    {
        if self.platform {
            platform(|| work(0)).await
        } else {
            work(organization()?).await
        }
    }
}
