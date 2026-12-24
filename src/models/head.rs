use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

/// A chain's head: its last event's place and hash. Every append locks it and moves it forward,
/// so appends on many servers take turns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Head {
    /// The chain: `0` for the application's, else its organization's ID.
    pub organization_id: i64,
    /// The last event's place, `0` for a chain with none yet.
    pub seq: i64,
    /// The last event's hash, or 64 zeros.
    pub hash: String,
    pub last_event_id: Option<Uuid>,
    pub updated_at: Timestamp,
}

/// A row of `audit_chain_heads`, which [`Head`] reads.
#[model(table = "audit_chain_heads")]
pub(crate) struct HeadRow {
    #[key]
    pub organization_id: i64,
    pub seq: i64,
    pub hash: String,
    pub last_event_id: Option<Uuid>,
    pub updated_at: Timestamp,
}

impl From<HeadRow> for Head {
    fn from(row: HeadRow) -> Self {
        Self {
            organization_id: row.organization_id,
            seq: row.seq,
            hash: row.hash,
            last_event_id: row.last_event_id,
            updated_at: row.updated_at,
        }
    }
}
