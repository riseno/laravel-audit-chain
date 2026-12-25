//! Shipping a chain to its sinks from each sink's cursor, and reconciling what they hold.

use std::sync::Arc;

use laravel::db;
use laravel::model::{model, update};
use laravel::time::Timestamp;
use serde::Serialize;

use crate::models::event::EventRow;
use crate::service_provider::settings;
use crate::sinks::{Delivery, Sink};
use crate::{AuditEvent, Chain, Error};

/// How many events a sink is sent at once.
const BATCH: u64 = 500;

/// A row of `audit_chain_cursors`: the last seq of a chain that a sink holds, with every seq
/// before it.
#[model(table = "audit_chain_cursors")]
pub(crate) struct CursorRow {
    pub id: u64,
    pub sink: String,
    pub organization_id: i64,
    pub seq: i64,
    pub updated_at: Timestamp,
}

/// What [`Chain::ship`] did for a sink.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Shipped {
    /// The sink's name.
    pub sink: String,
    /// The events it stored this time, those it held already included.
    pub stored: u64,
    /// Its cursor now: the last seq it holds, with every seq before it.
    pub seq: i64,
    /// Why it refused the event after `seq`, where shipping stopped until the next time.
    pub refused: Option<String>,
}

/// What [`Chain::reconcile`] found in a sink.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Reconciliation {
    /// The chain: `0` for the application's, else its organization's ID.
    pub organization_id: i64,
    pub sink: String,
    /// The last seq the sink's cursor says it holds.
    pub shipped: i64,
    /// The events it holds for the chain.
    pub held: u64,
    /// Whether it holds the chain's hash for the event at `shipped`, as of now: a chain rewritten
    /// in the database since doesn't match. `true` before anything was shipped.
    pub last_matches: bool,
}

impl Reconciliation {
    /// Whether the sink holds the events it was shipped, and the last one's hash.
    #[must_use]
    pub fn is_in_sync(&self) -> bool {
        self.last_matches && u64::try_from(self.shipped).is_ok_and(|shipped| shipped == self.held)
    }
}

impl Chain {
    /// Ships the chain's events to each sink, from where its cursor is, 500 at a time in seq
    /// order. A sink's cursor moves to the last event of the run it stored, so an event it refuses
    /// stops its shipping there, to try again next time, and an event shipped again, as after a
    /// crash, counts as stored.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// for shipped in laravel_audit_chain::Chain::current().ship().await? {
    ///     println!("{} holds the chain to seq {}", shipped.sink, shipped.seq);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The first sink's error, such as [`Error::Sink`], once every sink was shipped to, the
    /// database's, and laravel-organization's `NoCurrentOrganization` for the current chain
    /// outside an organization.
    pub async fn ship(self) -> laravel::Result<Vec<Shipped>> {
        ship_each(self, None)
            .await?
            .into_iter()
            .map(|(_, shipped)| shipped)
            .collect()
    }

    /// Checks each sink holds what it was shipped: as many events as its cursor says, and the
    /// chain's hash for the last of them.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// for sink in laravel_audit_chain::Chain::current().reconcile().await? {
    ///     assert!(sink.is_in_sync(), "{sink:?}");
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`ship`](Self::ship).
    pub async fn reconcile(self) -> laravel::Result<Vec<Reconciliation>> {
        reconcile_each(self, None)
            .await?
            .into_iter()
            .map(|(_, reconciled)| reconciled)
            .collect()
    }
}

/// Ships `chain` to each sink, or the one `named`, each sink's result apart, so one sink's
/// failure doesn't stop the others.
pub(crate) async fn ship_each(
    chain: Chain,
    named: Option<String>,
) -> laravel::Result<Vec<(String, laravel::Result<Shipped>)>> {
    let sinks = sinks(named.as_deref()).await?;
    chain
        .run(async |organization_id| {
            let mut shipped = Vec::with_capacity(sinks.len());
            for sink in &sinks {
                let result = ship(organization_id, sink.as_ref()).await;
                shipped.push((sink.name().to_owned(), result));
            }
            Ok(shipped)
        })
        .await
}

/// Reconciles `chain` with each sink, or the one `named`, each sink's result apart.
pub(crate) async fn reconcile_each(
    chain: Chain,
    named: Option<String>,
) -> laravel::Result<Vec<(String, laravel::Result<Reconciliation>)>> {
    let sinks = sinks(named.as_deref()).await?;
    chain
        .run(async |organization_id| {
            let mut reconciled = Vec::with_capacity(sinks.len());
            for sink in &sinks {
                let result = reconcile(organization_id, sink.as_ref()).await;
                reconciled.push((sink.name().to_owned(), result));
            }
            Ok(reconciled)
        })
        .await
}

/// The provider's sinks, or the one named `named`.
pub(crate) async fn sinks(named: Option<&str>) -> laravel::Result<Vec<Arc<dyn Sink>>> {
    let sinks = settings().await?.sinks.clone();
    let Some(named) = named else {
        return Ok(sinks);
    };
    let sinks: Vec<_> = sinks
        .into_iter()
        .filter(|sink| sink.name() == named)
        .collect();
    if sinks.is_empty() {
        return Err(Error::UnknownSink {
            name: named.to_owned(),
        }
        .into());
    }
    Ok(sinks)
}

/// Ships chain `organization_id` to `sink`, on the current connection.
async fn ship(organization_id: i64, sink: &dyn Sink) -> laravel::Result<Shipped> {
    let mut seq = cursor(sink.name(), organization_id).await?;
    let mut stored = 0;
    let refused = loop {
        let events: Vec<AuditEvent> = EventRow::query()
            .filter(EventRow::organization_id.eq(organization_id) & EventRow::seq.gt(seq))
            .order_by(EventRow::seq)
            .limit(BATCH)
            .get()
            .await?
            .into_iter()
            .map(AuditEvent::from)
            .collect();
        if events.is_empty() {
            break None;
        }
        let deliveries = sink.ship(&events).await?;
        if deliveries.len() != events.len() {
            return Err(Error::Sink {
                sink: sink.name().to_owned(),
                reason: format!(
                    "it answered {} deliveries for {} events",
                    deliveries.len(),
                    events.len()
                ),
            }
            .into());
        }
        let run = deliveries
            .iter()
            .take_while(|delivery| **delivery == Delivery::Stored)
            .count();
        if let Some(last) = run.checked_sub(1).and_then(|last| events[last].seq) {
            move_cursor(sink.name(), organization_id, last).await?;
            seq = last;
            stored += run as u64;
        }
        if let Some(Delivery::Refused(reason)) = deliveries.get(run) {
            break Some(reason.clone());
        }
        if (events.len() as u64) < BATCH {
            break None;
        }
    };
    Ok(Shipped {
        sink: sink.name().to_owned(),
        stored,
        seq,
        refused,
    })
}

/// Reconciles chain `organization_id` with `sink`, on the current connection.
async fn reconcile(organization_id: i64, sink: &dyn Sink) -> laravel::Result<Reconciliation> {
    let shipped = cursor(sink.name(), organization_id).await?;
    let held = sink.count(organization_id).await?;
    let last_matches = if shipped == 0 {
        true
    } else {
        let last = EventRow::query()
            .filter(EventRow::organization_id.eq(organization_id) & EventRow::seq.eq(shipped))
            .first()
            .await?;
        match last {
            Some(last) => {
                last.hash.is_some() && sink.hash_of(organization_id, last.id).await? == last.hash
            }
            None => false,
        }
    };
    Ok(Reconciliation {
        organization_id,
        sink: sink.name().to_owned(),
        shipped,
        held,
        last_matches,
    })
}

/// The last seq of chain `organization_id` that `sink` holds, `0` before its first.
async fn cursor(sink: &str, organization_id: i64) -> laravel::Result<i64> {
    Ok(CursorRow::query()
        .filter(CursorRow::sink.eq(sink) & CursorRow::organization_id.eq(organization_id))
        .value(CursorRow::seq)
        .await?
        .unwrap_or(0))
}

/// Moves `sink`'s cursor for chain `organization_id` to `seq`, never back, as another server
/// shipping the chain at once may have moved it further.
async fn move_cursor(sink: &str, organization_id: i64, seq: i64) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    db::table("audit_chain_cursors")
        .insert_or_ignore(db::values! {
            sink: sink,
            organization_id: organization_id,
            seq: 0_i64,
            updated_at: now,
        })
        .await?;
    update!(CursorRow::query().filter(
        CursorRow::sink.eq(sink)
            & CursorRow::organization_id.eq(organization_id)
            & CursorRow::seq.lt(seq)
    ) {
        seq: seq,
        updated_at: now,
    })
    .await?;
    Ok(())
}
