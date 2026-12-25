//! What happens to audit chains, as events that carry IDs and counts, never an event's details,
//! so they're safe to queue. Each runs its listeners as it's dispatched (`#[event(at_dispatch)]`):
//! [`AuditRecorded`]'s inside the append's transaction, under the head's lock, where a listener's
//! error undoes the append. A queued listener's job is pushed once the transaction commits, and
//! with the `organization` feature, laravel-organization's `InOrganization` runs it in the chain's
//! organization. A listener that alerts operations (mail, Slack) listens to [`ChainBroken`] and
//! [`SinkOutOfSync`].

use laravel::event::Event;
use laravel::queue::Queueable;
use laravel::str::Uuid;

/// An event was appended to a chain.
#[derive(Clone, Debug, Event, Queueable)]
#[event(at_dispatch)]
pub struct AuditRecorded {
    /// The chain: `0` for the application's.
    pub organization_id: i64,
    pub event_id: Uuid,
    pub seq: i64,
}

/// `audit:verify` found a chain with problems, or couldn't verify it, as when a row or an anchor
/// can't be read: an attacker who can't hide a rewrite mustn't silence the alert instead.
#[derive(Clone, Debug, Event, Queueable)]
#[event(at_dispatch)]
pub struct ChainBroken {
    pub organization_id: i64,
    /// How many problems it listed, at most 100, or `0` when it couldn't verify the chain.
    pub problems: usize,
    /// The first problem, as JSON, such as `{"problem":"altered","seq":7,"id":".."}`, or
    /// `{"problem":"unverified"}` when it couldn't verify the chain.
    pub first: serde_json::Value,
}

/// A chain's head was written to the anchor disk.
#[derive(Clone, Debug, Event, Queueable)]
#[event(at_dispatch)]
pub struct ChainAnchored {
    pub organization_id: i64,
    pub seq: i64,
    /// The anchor file's path on the disk.
    pub path: String,
}

/// A sink doesn't hold what the chain says it was sent: fewer or more events, or another hash for
/// the last one.
#[derive(Clone, Debug, Event, Queueable)]
#[event(at_dispatch)]
pub struct SinkOutOfSync {
    pub organization_id: i64,
    pub sink: String,
    /// The last seq the chain's cursor says the sink has.
    pub shipped: i64,
    /// The events the sink holds for the chain.
    pub held: u64,
}
