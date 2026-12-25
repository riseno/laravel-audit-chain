use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

/// A chain's head written out of the database's reach, as the JSON of an anchor file and what
/// sinks are sent: a later rewrite of the chain, hashes and head included, doesn't match it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Anchor {
    /// The chain: `0` for the application's, else its organization's ID.
    pub organization_id: i64,
    /// The head's place when it was anchored.
    pub seq: i64,
    /// The hash of the event at `seq`.
    pub hash: String,
    pub event_id: Uuid,
    pub anchored_at: Timestamp,
    /// The anchor file's path on the anchor disk, as `audit-anchors/7/00000000000000000042.json`.
    pub path: String,
}
