//! Sinks: other stores an audit chain is shipped to, such as an Elastic data stream, so a copy is
//! out of the database's reach. Each sink has a cursor per chain, and reconcile checks it holds
//! what it was sent.

pub(crate) mod elastic;
mod fake;
pub(crate) mod ship;

use laravel::str::Uuid;

pub use elastic::ElasticSink;
pub use fake::{FakeSink, fake};
pub use ship::{Reconciliation, Shipped};

use crate::{Anchor, AuditEvent};

/// A store events are shipped to. Add one with
/// [`AuditChainServiceProvider::sink`](crate::AuditChainServiceProvider::sink).
///
/// ```
/// use laravel::str::Uuid;
/// use laravel_audit_chain::sinks::{Delivery, Sink};
/// use laravel_audit_chain::{Anchor, AuditEvent, async_trait};
///
/// struct Archive;
///
/// #[async_trait]
/// impl Sink for Archive {
///     fn name(&self) -> &str {
///         "archive"
///     }
///
///     async fn ship(&self, events: &[AuditEvent]) -> laravel::Result<Vec<Delivery>> {
///         Ok(events.iter().map(|_| Delivery::Stored).collect())
///     }
///
///     async fn count(&self, _organization_id: i64) -> laravel::Result<u64> {
///         Ok(0)
///     }
///
///     async fn hash_of(&self, _organization_id: i64, _event: Uuid) -> laravel::Result<Option<String>> {
///         Ok(None)
///     }
///
///     async fn anchor(&self, _anchor: &Anchor) -> laravel::Result<()> {
///         Ok(())
///     }
/// }
/// ```
#[async_trait::async_trait]
pub trait Sink: Send + Sync + 'static {
    /// Its name, which its cursors are kept under, such as `elastic`.
    fn name(&self) -> &str;

    /// Stores `events`, which may have been shipped before, as after a crash: one delivery for
    /// each, in order. An event the sink holds already counts as stored when it holds the same
    /// hash for it, and is refused when it holds another, as after the chain was rewritten and its
    /// cursor set back: what it holds stays as it was shipped.
    async fn ship(&self, events: &[AuditEvent]) -> laravel::Result<Vec<Delivery>>;

    /// How many events it holds for chain `organization_id`.
    async fn count(&self, organization_id: i64) -> laravel::Result<u64>;

    /// The hash it holds for an event of chain `organization_id`, `None` for one it doesn't hold.
    async fn hash_of(&self, organization_id: i64, event: Uuid) -> laravel::Result<Option<String>>;

    /// Stores a chain's anchor.
    async fn anchor(&self, anchor: &Anchor) -> laravel::Result<()>;

    /// Prepares the store, such as Elastic's index template, safe to run again.
    async fn setup(&self) -> laravel::Result<()> {
        Ok(())
    }
}

/// What a sink did with an event it was shipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// It holds the event now, shipped this time or before.
    Stored,
    /// It refused the event, for the reason given: shipping stops there, to try again next time.
    Refused(String),
}
