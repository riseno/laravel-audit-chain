//! Importing another log's events, unchained, and chaining them after the head: the backfill.

use laravel::db;
use laravel::model::{Model, update};
use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde_json::{Value, json};

use crate::chain::events::named;
use crate::chain::hash::{hash, to_the_second};
use crate::chain::record::{ATTEMPTS, Draft, append, insert, lock_head, move_head};
use crate::models::event::EventRow;
use crate::{Actor, AuditEvent, Chain, Error};

/// How many imported events a transaction of the backfill chains.
const BATCH: u64 = 500;

/// An event of another log, such as the one an application kept before this package, imported
/// with its own time and ID by [`Chain::import`].
///
/// ```
/// use laravel_audit_chain::ImportedEvent;
/// use serde_json::json;
///
/// let event = ImportedEvent::new("role.changed")
///     .at("2026-06-01T12:00:00Z".parse().unwrap())
///     .by_system("legacy")
///     .subject("member", "42")
///     .from("member")
///     .to("admin")
///     .with(json!({ "legacy_id": 1017 }));
/// ```
#[derive(Clone, Debug)]
#[must_use = "an event is imported by `Chain::import`"]
pub struct ImportedEvent {
    id: Option<Uuid>,
    at: Option<Timestamp>,
    draft: Draft,
}

impl ImportedEvent {
    /// An event named by what was done, such as `request.approved`.
    pub fn new(action: impl Into<String>) -> Self {
        Self {
            id: None,
            at: None,
            draft: Draft {
                action: action.into(),
                ..Draft::default()
            },
        }
    }

    /// Its ID, kept from the other log, else a new UUIDv7.
    pub fn id(mut self, id: Uuid) -> Self {
        self.id = Some(id);
        self
    }

    /// When it happened, kept to the second, else now.
    pub fn at(mut self, at: Timestamp) -> Self {
        self.at = Some(at);
        self
    }

    /// Who did it: any model, as [`PendingEvent::by`](crate::PendingEvent::by).
    pub fn by<M: Model>(mut self, actor: &M) -> Self {
        let (kind, id) = named(actor);
        self.draft.set_actor(kind, Some(id), None);
        self
    }

    /// Who did it, when it's no model, as [`PendingEvent::by_system`](crate::PendingEvent::by_system).
    pub fn by_system(mut self, name: impl Into<String>) -> Self {
        self.draft
            .set_actor("system".to_owned(), Some(name.into()), None);
        self
    }

    /// Who did it, by type and name, as [`PendingEvent::by_actor`](crate::PendingEvent::by_actor).
    pub fn by_actor(mut self, actor: Actor) -> Self {
        self.draft.set_actor(actor.kind, actor.id, Some(actor.name));
        self
    }

    /// What it was done to: any model.
    pub fn on<M: Model>(mut self, subject: &M) -> Self {
        let (kind, id) = named(subject);
        self.draft.subject_type = Some(kind);
        self.draft.subject_id = Some(id);
        self
    }

    /// What it was done to, when it's no model of the application's.
    pub fn subject(
        mut self,
        subject_type: impl Into<String>,
        subject_id: impl Into<String>,
    ) -> Self {
        self.draft.subject_type = Some(subject_type.into());
        self.draft.subject_id = Some(subject_id.into());
        self
    }

    /// The subject's state before, for a state change.
    pub fn from(mut self, state: impl Into<String>) -> Self {
        self.draft.from_state = Some(state.into());
        self
    }

    /// The subject's state after, for a state change.
    pub fn to(mut self, state: impl Into<String>) -> Self {
        self.draft.to_state = Some(state.into());
        self
    }

    /// Its details, any JSON, within what [`PendingEvent::with`](crate::PendingEvent::with)
    /// takes.
    pub fn with(mut self, details: Value) -> Self {
        self.draft.details = Some(details);
        self
    }

    /// It as a row of chain `organization_id`, with no place in it yet.
    fn unchained(&self, organization_id: i64) -> AuditEvent {
        let draft = self.draft.clone();
        AuditEvent {
            id: self.id.unwrap_or_else(laravel::str::uuid7),
            organization_id,
            seq: None,
            action: draft.action,
            actor_type: draft.actor_type,
            actor_id: draft.actor_id,
            actor_name: draft.actor_name,
            subject_type: draft.subject_type,
            subject_id: draft.subject_id,
            from_state: draft.from_state,
            to_state: draft.to_state,
            details: draft.details,
            prev_hash: None,
            hash: None,
            created_at: to_the_second(self.at.unwrap_or_else(|| laravel::now().timestamp())),
        }
    }
}

impl Chain {
    /// Imports another log's events into this chain as they were, with their times and IDs, and
    /// returns how many it imported. They take no lock and have no place in the chain until
    /// [`backfill`](Self::backfill) chains them, in the order given here for events of the same
    /// second, and until then reading leaves them out and verify counts them as `unchained`. All
    /// of them are imported, in one transaction, or none: an invalid event or an ID already there
    /// refuses them all.
    ///
    /// ```no_run
    /// use laravel_audit_chain::{Chain, ImportedEvent};
    ///
    /// # async fn example(legacy: Vec<(laravel::time::Timestamp, String)>) -> laravel::Result<()> {
    /// let chain = Chain::current();
    /// chain
    ///     .import(legacy.into_iter().map(|(at, action)| ImportedEvent::new(action).at(at).by_system("legacy")))
    ///     .await?;
    /// chain.backfill().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::InvalidEvent`](crate::Error::InvalidEvent) for an event that can't be recorded,
    /// [`Error::IdTaken`](crate::Error::IdTaken) for an ID another event has, laravel-organization's
    /// `NoCurrentOrganization` for the current chain outside an organization, and the database's.
    pub async fn import(
        self,
        events: impl IntoIterator<Item = ImportedEvent> + Send,
    ) -> laravel::Result<u64> {
        let events: Vec<ImportedEvent> = events.into_iter().collect();
        for event in &events {
            event.draft.validate()?;
        }
        self.run(async |organization_id| {
            db::transaction(async |_| {
                // After the imports the backfill hasn't chained yet, in the order given...
                let after = unchained(organization_id)
                    .max(EventRow::import_order)
                    .await?
                    .flatten()
                    .unwrap_or(0);
                for (order, event) in (after + 1..).zip(&events) {
                    let row = event.unchained(organization_id);
                    // ..and an ID that's taken is named, as the primary key is all that refuses it.
                    insert(&row, Some(order)).await.map_err(|error| {
                        if db::is_unique_violation(&error) {
                            Error::IdTaken { id: row.id }.into()
                        } else {
                            error
                        }
                    })?;
                }
                Ok(events.len() as u64)
            })
            .await
        })
        .await
    }

    /// Chains the imported events, oldest first, by their time and then the order they were
    /// imported in, after the chain's head, and returns how many it chained: none when they all
    /// are. They take their places after every event the chain has, so seq order isn't time order
    /// across the two. Each batch of 500 is chained under the head's lock, in a transaction, so
    /// live appends on other servers wait for it and go on after it, and two backfills at once
    /// take turns. Each batch is followed by an `audit.backfilled` event, by the system
    /// `backfill`, with the first and last seq it chained as `from` and `to` in its details:
    /// imported events read as live ones, and the chain says which they are.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let chained = laravel_audit_chain::Chain::current().backfill().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::HeadMissing`](crate::Error::HeadMissing) for a chain whose head is gone, as for
    /// an append, laravel-organization's `NoCurrentOrganization` for the current chain outside an
    /// organization, and the database's.
    pub async fn backfill(self) -> laravel::Result<u64> {
        self.run(backfill).await
    }
}

/// Chain `organization_id`'s imported events that aren't chained yet.
fn unchained(organization_id: i64) -> db::Builder<EventRow> {
    EventRow::query()
        .filter(EventRow::organization_id.eq(organization_id) & EventRow::seq.is_null())
}

/// Chains chain `organization_id`'s imported events on the current connection.
async fn backfill(organization_id: i64) -> laravel::Result<u64> {
    let mut chained = 0;
    // Imports take no lock, so this only spares a chain with none a head...
    while unchained(organization_id).exists().await? {
        chained += db::transaction_with_attempts(ATTEMPTS, async |_| {
            // ..and a batch is read under the lock, which every event was chained under.
            let mut head = lock_head(organization_id).await?;
            let rows = unchained(organization_id)
                .order_by(EventRow::created_at)
                .order_by(EventRow::import_order)
                .order_by(EventRow::id)
                .limit(BATCH)
                .get()
                .await?;
            let Some(last) = rows.last().map(|row| row.id) else {
                return Ok(0);
            };
            let count = rows.len() as u64;
            let from = head.seq + 1;
            for row in rows {
                let mut event = AuditEvent::from(row);
                event.seq = Some(head.seq + 1);
                event.prev_hash = Some(head.hash);
                let digest = hash(&event)?;
                update!(EventRow::query().filter(EventRow::id.eq(event.id)) {
                    seq: event.seq,
                    import_order: None::<i64>,
                    prev_hash: event.prev_hash,
                    hash: Some(digest.clone()),
                })
                .await?;
                head.seq += 1;
                head.hash = digest;
            }
            let to = head.seq;
            move_head(organization_id, to, head.hash, last).await?;
            // The chain says which of its events came from another log, as their times can't...
            let record = Draft {
                action: "audit.backfilled".to_owned(),
                actor_type: Some("system".to_owned()),
                actor_id: Some("backfill".to_owned()),
                details: Some(json!({ "from": from, "to": to })),
                ..Draft::default()
            };
            append(organization_id, &record).await?;
            Ok(count)
        })
        .await?;
    }
    Ok(chained)
}
