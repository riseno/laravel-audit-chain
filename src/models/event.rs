use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// An event in an audit chain: what was done, by whom, to what, and its place in the chain.
///
/// Every field but `hash` is hashed, as RFC 8785 canonical JSON with these keys, so a changed
/// field breaks the chain. Read-only: the package has no call that changes or deletes one, and the
/// database refuses to once it's chained.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AuditEvent {
    pub id: Uuid,
    /// The chain: `0` for the application's, else its organization's ID.
    pub organization_id: i64,
    /// Its place in the chain, from 1, or `None` for an imported event not yet chained.
    pub seq: Option<i64>,
    /// What was done, such as `request.approved`.
    pub action: String,
    /// Who did it: a model's morph name, such as `user`, `system`, or a named actor's type.
    pub actor_type: Option<String>,
    /// The actor's key as text, or the system's name.
    pub actor_id: Option<String>,
    /// The name of an actor recorded by [`by_actor`](crate::PendingEvent::by_actor). Left out of
    /// the JSON when there's none, as it's left out of the hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_name: Option<String>,
    /// What it was done to: a model's morph name, or a type the application names.
    pub subject_type: Option<String>,
    pub subject_id: Option<String>,
    /// The subject's state before and after, for a state change.
    pub from_state: Option<String>,
    pub to_state: Option<String>,
    /// The application's details, any JSON.
    pub details: Option<Value>,
    /// The hash of the event before it in the chain, or 64 zeros for the first.
    pub prev_hash: Option<String>,
    /// SHA-256 of the event's other fields, as hex.
    pub hash: Option<String>,
    /// When it was recorded, to the second.
    pub created_at: Timestamp,
}

/// A row of `audit_chain_events`, which [`AuditEvent`] reads. Crate-private, so no `save` or
/// `delete` is public.
#[model(table = "audit_chain_events")]
pub(crate) struct EventRow {
    pub id: Uuid,
    pub organization_id: i64,
    pub seq: Option<i64>,
    pub import_order: Option<i64>,
    pub action: String,
    pub actor_type: Option<String>,
    pub actor_id: Option<String>,
    pub actor_name: Option<String>,
    pub subject_type: Option<String>,
    pub subject_id: Option<String>,
    pub from_state: Option<String>,
    pub to_state: Option<String>,
    pub details: Option<Value>,
    pub prev_hash: Option<String>,
    pub hash: Option<String>,
    pub created_at: Timestamp,
}

impl From<EventRow> for AuditEvent {
    fn from(row: EventRow) -> Self {
        Self {
            id: row.id,
            organization_id: row.organization_id,
            seq: row.seq,
            action: row.action,
            actor_type: row.actor_type,
            actor_id: row.actor_id,
            actor_name: row.actor_name,
            subject_type: row.subject_type,
            subject_id: row.subject_id,
            from_state: row.from_state,
            to_state: row.to_state,
            details: row.details,
            prev_hash: row.prev_hash,
            hash: row.hash,
            created_at: row.created_at,
        }
    }
}
