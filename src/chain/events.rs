//! Reading a chain's events: a model's trail, what someone did, a page of the latest.

use laravel::db;
use laravel::model::Model;
use laravel::pagination::Paginator;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use laravel::time::civil::{Date, DateTime};
use laravel::time::tz::TimeZone;
use serde_json::Value;

use crate::models::event::EventRow;
use crate::{Actor, AuditEvent, Chain};

impl Chain {
    /// The chain's events, oldest first, filtered and ordered as the [`Events`] it returns says.
    ///
    /// ```no_run
    /// # async fn example(member: impl laravel::model::Model, request: impl laravel::model::Model) -> laravel::Result<()> {
    /// let chain = laravel_audit_chain::Chain::current();
    /// let trail = chain.events().on(&request).latest().paginate(20).await?;
    /// let approvals = chain.events().by(&member).action("request.approved").get().await?;
    /// # Ok(()) }
    /// ```
    pub fn events(self) -> Events {
        Events {
            chain: self,
            actor: None,
            subject: None,
            action: None,
            between: None,
            after_seq: None,
            latest: false,
            limit: None,
            page: None,
        }
    }
}

/// A chain's events, which [`Chain::events`] returns: the chained ones, in seq order, oldest
/// first. Imported events show once `audit:backfill` has chained them.
///
/// ```no_run
/// # async fn example(member: impl laravel::model::Model, from: laravel::time::Timestamp, until: laravel::time::Timestamp) -> laravel::Result<()> {
/// let events = laravel_audit_chain::Chain::current()
///     .events()
///     .by(&member)
///     .action("request.approved")
///     .between(from, until)
///     .get()
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
#[must_use = "events are read when `get`, `first`, `find` or `paginate` is awaited"]
pub struct Events {
    chain: Chain,
    actor: Option<ActorFilter>,
    subject: Option<(String, String)>,
    action: Option<String>,
    between: Option<(Timestamp, Timestamp)>,
    after_seq: Option<i64>,
    latest: bool,
    limit: Option<u64>,
    page: Option<u64>,
}

/// Which actor's events [`Events`] reads.
#[derive(Clone, Debug)]
enum ActorFilter {
    /// By type and ID.
    Id(String, String),
    /// One with no ID, by type and name.
    Name(String, String),
}

impl Events {
    /// Those `actor` did: any model.
    pub fn by<M: Model>(mut self, actor: &M) -> Self {
        let (kind, id) = named(actor);
        self.actor = Some(ActorFilter::Id(kind, id));
        self
    }

    /// Those the system `name` did, as recorded with
    /// [`by_system`](crate::PendingEvent::by_system).
    pub fn by_system(mut self, name: impl Into<String>) -> Self {
        self.actor = Some(ActorFilter::Id("system".to_owned(), name.into()));
        self
    }

    /// Those `actor` did, as recorded with [`by_actor`](crate::PendingEvent::by_actor): by type
    /// and ID, whatever the name was then, or for one with no ID, by type and name.
    pub fn by_actor(mut self, actor: Actor) -> Self {
        self.actor = Some(match actor.id {
            Some(id) => ActorFilter::Id(actor.kind, id),
            None => ActorFilter::Name(actor.kind, actor.name),
        });
        self
    }

    /// Those done to `subject`: any model.
    pub fn on<M: Model>(mut self, subject: &M) -> Self {
        self.subject = Some(named(subject));
        self
    }

    /// Those done to what isn't a model of the application's, such as `("connector", "aws")`.
    pub fn subject(
        mut self,
        subject_type: impl Into<String>,
        subject_id: impl Into<String>,
    ) -> Self {
        self.subject = Some((subject_type.into(), subject_id.into()));
        self
    }

    /// Those of the action, such as `request.approved`.
    pub fn action(mut self, action: impl Into<String>) -> Self {
        self.action = Some(action.into());
        self
    }

    /// Those recorded from `from` to `until`, both included, as Laravel's `whereBetween`.
    pub fn between(mut self, from: Timestamp, until: Timestamp) -> Self {
        self.between = Some((from, until));
        self
    }

    /// Those recorded from the start of day `first` to the end of day `last`, in UTC, as the
    /// application's clock is.
    ///
    /// ```no_run
    /// use laravel::time::civil::date;
    ///
    /// # async fn example() -> laravel::Result<()> {
    /// let january = laravel_audit_chain::Chain::current()
    ///     .events()
    ///     .between_days(date(2027, 1, 1), date(2027, 1, 31))
    ///     .get()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn between_days(mut self, first: Date, last: Date) -> Self {
        self.between = Some(days(first, last));
        self
    }

    /// Those after seq `seq`, as a reader that has the chain up to there reads the rest.
    pub fn after_seq(mut self, seq: i64) -> Self {
        self.after_seq = Some(seq);
        self
    }

    /// Newest first, by seq.
    pub fn latest(mut self) -> Self {
        self.latest = true;
        self
    }

    /// Oldest first, by seq, as they are unless [`latest`](Self::latest) was called.
    pub fn oldest(mut self) -> Self {
        self.latest = false;
        self
    }

    /// At most `count` of them.
    pub fn limit(mut self, count: u64) -> Self {
        self.limit = Some(count);
        self
    }

    /// Which page [`paginate`](Self::paginate) reads, from 1, in place of the request's `page`:
    /// for code that has the number itself, such as a server function or a job.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let third = laravel_audit_chain::Chain::current().events().latest().page(3).paginate(20).await?;
    /// # Ok(()) }
    /// ```
    pub fn page(mut self, page: u64) -> Self {
        self.page = Some(page);
        self
    }

    /// The events.
    ///
    /// # Errors
    ///
    /// laravel-organization's `NoCurrentOrganization` for the current chain outside an
    /// organization, and the database's.
    pub async fn get(self) -> laravel::Result<Vec<AuditEvent>> {
        self.chain
            .run(async |organization_id| {
                let rows = self
                    .query(organization_id)
                    .when_some(self.limit, |query, count| query.limit(count))
                    .get()
                    .await?;
                Ok(rows.into_iter().map(AuditEvent::from).collect())
            })
            .await
    }

    /// The first of them, the oldest, or with [`latest`](Self::latest) the newest: `None` for
    /// none.
    ///
    /// ```no_run
    /// # async fn example(request: impl laravel::model::Model) -> laravel::Result<()> {
    /// let last = laravel_audit_chain::Chain::current().events().on(&request).latest().first().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`get`](Self::get)'s.
    pub async fn first(self) -> laravel::Result<Option<AuditEvent>> {
        Ok(self.limit(1).get().await?.pop())
    }

    /// The event `id`, if it's one of them.
    ///
    /// # Errors
    ///
    /// As [`get`](Self::get)'s.
    pub async fn find(self, id: Uuid) -> laravel::Result<Option<AuditEvent>> {
        self.chain
            .run(async |organization_id| {
                let row = self
                    .query(organization_id)
                    .filter(EventRow::id.eq(id))
                    .first()
                    .await?;
                Ok(row.map(AuditEvent::from))
            })
            .await
    }

    /// A page of `per_page` of them: the one [`page`](Self::page) names, else the request's `page`
    /// parameter's.
    ///
    /// # Errors
    ///
    /// As [`get`](Self::get)'s.
    pub async fn paginate(self, per_page: u64) -> laravel::Result<Paginator<AuditEvent>> {
        self.chain
            .run(async |organization_id| {
                let mut page = self.query(organization_id).paginate(per_page);
                if let Some(number) = self.page {
                    page = page.page(number);
                }
                let page = page.await?;
                Ok(page.map(AuditEvent::from))
            })
            .await
    }

    fn query(&self, organization_id: i64) -> db::Builder<EventRow> {
        let mut query = EventRow::query()
            .filter(EventRow::organization_id.eq(organization_id) & EventRow::seq.is_not_null());
        match &self.actor {
            Some(ActorFilter::Id(kind, id)) => {
                query = query.filter(
                    EventRow::actor_type.eq(kind.as_str()) & EventRow::actor_id.eq(id.as_str()),
                );
            }
            Some(ActorFilter::Name(kind, name)) => {
                query = query
                    .filter(EventRow::actor_type.eq(kind.as_str()) & EventRow::actor_id.is_null())
                    .filter(EventRow::actor_name.eq(name.as_str()));
            }
            None => {}
        }
        if let Some((kind, id)) = &self.subject {
            query = query.filter(
                EventRow::subject_type.eq(kind.as_str()) & EventRow::subject_id.eq(id.as_str()),
            );
        }
        if let Some(action) = &self.action {
            query = query.filter(EventRow::action.eq(action.as_str()));
        }
        if let Some((from, until)) = self.between {
            query = query.filter(EventRow::created_at.between(from, until));
        }
        if let Some(seq) = self.after_seq {
            query = query.filter(EventRow::seq.gt(seq));
        }
        if self.latest {
            query.order_by(EventRow::seq.desc())
        } else {
            query.order_by(EventRow::seq)
        }
    }
}

impl AuditEvent {
    /// Whether `model` did it.
    ///
    /// ```no_run
    /// # fn example(event: laravel_audit_chain::AuditEvent, member: impl laravel::model::Model) {
    /// let theirs = event.actor_is(&member);
    /// # }
    /// ```
    pub fn actor_is<M: Model>(&self, model: &M) -> bool {
        is(self.actor_type.as_deref(), self.actor_id.as_deref(), model)
    }

    /// Whether it was done to `model`.
    pub fn subject_is<M: Model>(&self, model: &M) -> bool {
        is(
            self.subject_type.as_deref(),
            self.subject_id.as_deref(),
            model,
        )
    }

    /// The model that did it, read with `query`, the one the application reads that model with:
    /// `Member::scoped()` for a model that belongs to a laravel-organization organization, or
    /// `User::query()` for one that doesn't. `None` for the system, another kind of model, or one
    /// that's gone or out of the query's reach.
    ///
    /// ```no_run
    /// # use laravel::model::model;
    /// # #[model] pub struct User { pub id: u64 }
    /// # async fn example(event: laravel_audit_chain::AuditEvent) -> laravel::Result<()> {
    /// let user: Option<User> = event.find_actor_in(User::query()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// The query's.
    pub async fn find_actor_in<M: Model>(
        &self,
        query: db::Builder<M>,
    ) -> laravel::Result<Option<M>> {
        find_in(self.actor_type.as_deref(), self.actor_id.as_deref(), query).await
    }

    /// The model it was done to, read with `query`, as [`find_actor_in`](Self::find_actor_in).
    ///
    /// # Errors
    ///
    /// The query's.
    pub async fn find_subject_in<M: Model>(
        &self,
        query: db::Builder<M>,
    ) -> laravel::Result<Option<M>> {
        find_in(
            self.subject_type.as_deref(),
            self.subject_id.as_deref(),
            query,
        )
        .await
    }
}

/// The instants from the start of day `first` to the last second of day `last`, in UTC: events are
/// recorded to the second.
pub(crate) fn days(first: Date, last: Date) -> (Timestamp, Timestamp) {
    let utc = |at: DateTime| at.to_zoned_datetime(TimeZone::UTC).map(|at| at.timestamp());
    (
        utc(first.at(0, 0, 0, 0)).unwrap_or(Timestamp::MIN),
        utc(last.at(23, 59, 59, 0)).unwrap_or(Timestamp::MAX),
    )
}

/// A model as an event names it: its morph name and its key as text.
pub(crate) fn named<M: Model>(model: &M) -> (String, String) {
    (M::META.morph.to_owned(), M::META.key.get(model).to_string())
}

fn is<M: Model>(kind: Option<&str>, id: Option<&str>, model: &M) -> bool {
    let (morph, key) = named(model);
    kind == Some(morph.as_str()) && id == Some(key.as_str())
}

async fn find_in<M: Model>(
    kind: Option<&str>,
    id: Option<&str>,
    query: db::Builder<M>,
) -> laravel::Result<Option<M>> {
    let (Some(kind), Some(id)) = (kind, id) else {
        return Ok(None);
    };
    if kind != M::META.morph {
        return Ok(None);
    }
    // A UUID or a string reads as it is, and a number as JSON...
    let Ok(key) = serde_json::from_value::<M::Key>(Value::String(id.to_owned()))
        .or_else(|_| serde_json::from_str::<M::Key>(id))
    else {
        return Ok(None);
    };
    let found = query.find(key).await?;
    // ..and only the model whose key is the ID as written, whatever the database's collation
    // matched.
    Ok(found.filter(|model| is(Some(kind), Some(id), model)))
}
