//! Recording an event: validated, then appended under the chain head's lock.

use std::future::{Future, IntoFuture};
use std::pin::Pin;

use laravel::db;
use laravel::model::{Model, create, update};
use laravel::str::Uuid;
use serde_json::Value;

use crate::chain::events::named;
use crate::chain::hash::{GENESIS, has_nul, hash, to_the_second, unsafe_integer};
use crate::events::AuditRecorded;
use crate::models::event::EventRow;
use crate::models::head::HeadRow;
use crate::{Actor, AuditEvent, Chain, Error};

/// How many times an append is tried, should the database make it a deadlock's victim, as two
/// first appends to a chain on MySQL can be.
pub(crate) const ATTEMPTS: u32 = 5;

/// An event being recorded: await it to append it to its chain.
///
/// ```no_run
/// use laravel_audit_chain::prelude::*;
/// use serde_json::json;
///
/// # async fn example(member: impl laravel::model::Model, request: impl laravel::model::Model) -> laravel::Result<()> {
/// let event = audit("request.approved")
///     .by(&member)
///     .on(&request)
///     .from("pending")
///     .to("approved")
///     .with(json!({ "reason": "on call" }))
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
#[must_use = "an event is recorded when it's awaited"]
pub struct PendingEvent {
    chain: Chain,
    draft: Draft,
}

/// The fields an event is recorded with.
#[derive(Clone, Debug, Default)]
pub(crate) struct Draft {
    pub(crate) action: String,
    pub(crate) actor_type: Option<String>,
    pub(crate) actor_id: Option<String>,
    pub(crate) actor_name: Option<String>,
    pub(crate) subject_type: Option<String>,
    pub(crate) subject_id: Option<String>,
    pub(crate) from_state: Option<String>,
    pub(crate) to_state: Option<String>,
    pub(crate) details: Option<Value>,
}

impl PendingEvent {
    pub(crate) fn new(chain: Chain, action: String) -> Self {
        Self {
            chain,
            draft: Draft {
                action,
                ..Draft::default()
            },
        }
    }

    /// Who did it: any model, kept as its morph name and its key as text.
    pub fn by<M: Model>(mut self, actor: &M) -> Self {
        let (kind, id) = named(actor);
        self.draft.set_actor(kind, Some(id), None);
        self
    }

    /// Who did it, when it's no model: a process or a person outside the application, kept as
    /// the actor `system` and `name`, such as `scheduler` or `ops@cli`.
    pub fn by_system(mut self, name: impl Into<String>) -> Self {
        self.draft
            .set_actor("system".to_owned(), Some(name.into()), None);
        self
    }

    /// Who did it, when it's a person or another actor the application has no model of: their
    /// type, such as `operator`, their name, and their ID where there is one. See [`Actor`].
    ///
    /// ```no_run
    /// use laravel_audit_chain::{Actor, audit};
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// audit("request.approved").by_actor(Actor::new("operator", "Sam")).await?;
    /// # Ok(()) }
    /// ```
    pub fn by_actor(mut self, actor: Actor) -> Self {
        self.draft.set_actor(actor.kind, actor.id, Some(actor.name));
        self
    }

    /// What it was done to: any model, kept as its morph name and its key as text.
    pub fn on<M: Model>(mut self, subject: &M) -> Self {
        self.draft.subject_type = Some(M::META.morph.to_owned());
        self.draft.subject_id = Some(M::META.key.get(subject).to_string());
        self
    }

    /// What it was done to, when it's no model of the application's, such as
    /// `("connector", "aws")`.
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

    /// The application's details, any JSON. Integers past ±(2^53 - 1) are refused, as canonical
    /// JSON hashes numbers as doubles: store them as strings.
    pub fn with(mut self, details: Value) -> Self {
        self.draft.details = Some(details);
        self
    }
}

impl IntoFuture for PendingEvent {
    type Output = laravel::Result<AuditEvent>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.draft.validate()?;
            let draft = self.draft;
            self.chain
                .run(async |organization_id| append(organization_id, &draft).await)
                .await
        })
    }
}

impl Draft {
    /// Sets the whole actor, so one named before leaves nothing behind.
    pub(crate) fn set_actor(&mut self, kind: String, id: Option<String>, name: Option<String>) {
        self.actor_type = Some(kind);
        self.actor_id = id;
        self.actor_name = name;
    }

    pub(crate) fn validate(&self) -> laravel::Result<()> {
        let refuse = |reason: String, fix: String| Err(Error::InvalidEvent { reason, fix }.into());
        if self.action.is_empty() {
            return refuse(
                "its action is empty".to_owned(),
                "name what was done, such as `request.approved`".to_owned(),
            );
        }
        let texts = [
            ("action", Some(&self.action), 100),
            ("actor type", self.actor_type.as_ref(), 100),
            ("actor ID", self.actor_id.as_ref(), 255),
            ("actor name", self.actor_name.as_ref(), 255),
            ("subject type", self.subject_type.as_ref(), 100),
            ("subject ID", self.subject_id.as_ref(), 255),
            ("from state", self.from_state.as_ref(), 100),
            ("to state", self.to_state.as_ref(), 100),
        ];
        for (name, text, most) in texts {
            let Some(text) = text else { continue };
            if text.chars().count() > most {
                return refuse(
                    format!("its {name} is longer than {most} characters"),
                    format!("shorten it to {most}, and keep the whole text in its details"),
                );
            }
            if text.contains('\0') {
                return refuse(format!("its {name} has a NUL character"), NUL.to_owned());
            }
        }
        if let Some(details) = &self.details {
            if let Some(at) = unsafe_integer(details, "details") {
                return refuse(
                    format!("{at} is an integer past ±(2^53 - 1)"),
                    "store it as a string, as canonical JSON hashes numbers as doubles, which don't hold it exactly".to_owned(),
                );
            }
            if has_nul(details) {
                return refuse(
                    "its details have a NUL character".to_owned(),
                    NUL.to_owned(),
                );
            }
        }
        Ok(())
    }
}

/// What to do about a NUL in an event.
const NUL: &str = "leave it out, as PostgreSQL can't store one";

/// Appends `draft` to chain `organization_id` on the current connection: inside the caller's
/// transaction, if any, so it commits or rolls back with what it records.
pub(crate) async fn append(organization_id: i64, draft: &Draft) -> laravel::Result<AuditEvent> {
    db::transaction_with_attempts(ATTEMPTS, async |_| {
        let head = lock_head(organization_id).await?;
        let seq = head.seq + 1;
        let mut event = AuditEvent {
            id: laravel::str::uuid7(),
            organization_id,
            seq: Some(seq),
            action: draft.action.clone(),
            actor_type: draft.actor_type.clone(),
            actor_id: draft.actor_id.clone(),
            actor_name: draft.actor_name.clone(),
            subject_type: draft.subject_type.clone(),
            subject_id: draft.subject_id.clone(),
            from_state: draft.from_state.clone(),
            to_state: draft.to_state.clone(),
            details: draft.details.clone(),
            prev_hash: Some(head.hash),
            hash: None,
            created_at: to_the_second(laravel::now().timestamp()),
        };
        let digest = hash(&event)?;
        event.hash = Some(digest.clone());
        insert(&event, None).await?;
        move_head(organization_id, seq, digest, event.id).await?;
        AuditRecorded {
            organization_id,
            event_id: event.id,
            seq,
        }
        .dispatch()
        .await?;
        Ok(event)
    })
    .await
}

/// The chain's head, locked for the rest of the transaction, so appends take turns, whichever
/// server makes them. A chain's first append makes a head at genesis, unless the chain has events
/// already, whose head is gone: that fails closed, rather than start the chain over.
pub(crate) async fn lock_head(organization_id: i64) -> laravel::Result<HeadRow> {
    let locked = || {
        HeadRow::query()
            .filter(HeadRow::organization_id.eq(organization_id))
            .lock_for_update()
            .first()
    };
    if let Some(head) = locked().await? {
        return Ok(head);
    }
    // Two first appends both insert: one waits for the other's to commit, then does nothing...
    db::table("audit_chain_heads")
        .insert_or_ignore(db::values! {
            organization_id: organization_id,
            seq: 0_i64,
            hash: GENESIS,
            last_event_id: None::<Uuid>,
            updated_at: laravel::now().timestamp(),
        })
        .await?;
    let head = locked()
        .await?
        .ok_or(Error::HeadMissing { organization_id })?;
    // ..so only under the lock, which every chained event was appended under, do the chain's
    // events say whether a head at genesis is a new chain's or a deleted head's.
    let chained = head.seq == 0
        && EventRow::query()
            .filter(EventRow::organization_id.eq(organization_id) & EventRow::seq.is_not_null())
            .exists()
            .await?;
    if chained {
        return Err(Error::HeadMissing { organization_id }.into());
    }
    Ok(head)
}

/// Inserts `event`, with its place in the order of an import, if it's imported.
pub(crate) async fn insert(event: &AuditEvent, import_order: Option<i64>) -> laravel::Result<()> {
    create!(EventRow {
        id: event.id,
        organization_id: event.organization_id,
        seq: event.seq,
        import_order: import_order,
        action: event.action.clone(),
        actor_type: event.actor_type.clone(),
        actor_id: event.actor_id.clone(),
        actor_name: event.actor_name.clone(),
        subject_type: event.subject_type.clone(),
        subject_id: event.subject_id.clone(),
        from_state: event.from_state.clone(),
        to_state: event.to_state.clone(),
        details: event.details.clone(),
        prev_hash: event.prev_hash.clone(),
        hash: event.hash.clone(),
        created_at: event.created_at,
    })
    .await?;
    Ok(())
}

/// Moves the locked head to the chain's new last event, at `seq` with `hash`.
pub(crate) async fn move_head(
    organization_id: i64,
    seq: i64,
    hash: String,
    event_id: Uuid,
) -> laravel::Result<()> {
    update!(HeadRow::query().filter(HeadRow::organization_id.eq(organization_id)) {
        seq: seq,
        hash: hash,
        last_event_id: Some(event_id),
        updated_at: laravel::now().timestamp(),
    })
    .await?;
    Ok(())
}
