use laravel::errors::Status;

/// Why an audit call was refused. Its `Display` is a short message a client may see;
/// [`code`](Self::code) is a stable name to match on, and [`hint`](Self::hint) says what to do
/// next, for the developer.
///
/// The package's async calls return a `laravel::Error` that carries it, so a handler that returns
/// it with `?` answers its status: `422` for an event that can't be recorded, `500` for a chain
/// that can't take one, and `502` for a sink that failed. A JSON request gets
/// `{"message": "..", "code": "audit.invalid_event"}`, and the hint as `"hint"` while `APP_DEBUG`
/// is on. [`Error::from_laravel`] gets it back to match on:
///
/// ```no_run
/// use laravel_audit_chain::prelude::*;
///
/// # async fn example() -> laravel::Result<()> {
/// match audit("").await {
///     Err(error) if matches!(Error::from_laravel(&error), Some(Error::InvalidEvent { .. })) => {}
///     other => { other?; }
/// }
/// # Ok(()) }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Status)]
#[non_exhaustive]
pub enum Error {
    /// The chain has events but no head row, so an append would start it over: it fails closed.
    #[error("The audit chain's head is missing")]
    #[status(500)]
    HeadMissing { organization_id: i64 },

    /// The event can't be recorded as it is, such as an empty action or a number JCS can't hash
    /// exactly.
    #[error("The audit event can't be recorded: {reason}")]
    #[status(422)]
    InvalidEvent { reason: String },

    /// Anchoring needs a disk, and none is set.
    #[error("No disk is set for audit anchors")]
    #[status(500)]
    NoAnchorDisk,

    /// No sink has the name.
    #[error("No audit sink is named `{name}`")]
    #[status(500)]
    UnknownSink { name: String },

    /// A sink failed or refused what it was sent.
    #[error("The audit sink `{sink}` failed")]
    #[status(502)]
    Sink { sink: String, reason: String },
}

impl Error {
    /// The package's error inside a `laravel::Error`, as the async calls return it.
    ///
    /// ```
    /// use laravel_audit_chain::Error;
    ///
    /// let error: laravel::Error = Error::NoAnchorDisk.into();
    ///
    /// assert_eq!(Error::from_laravel(&error), Some(&Error::NoAnchorDisk));
    /// ```
    #[must_use]
    pub fn from_laravel(error: &laravel::Error) -> Option<&Self> {
        error.downcast_ref::<Self>()
    }

    /// A stable name for clients to match on, such as `audit.invalid_event`.
    ///
    /// ```
    /// assert_eq!(laravel_audit_chain::Error::NoAnchorDisk.code(), "audit.no_anchor_disk");
    /// ```
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::HeadMissing { .. } => "audit.head_missing",
            Self::InvalidEvent { .. } => "audit.invalid_event",
            Self::NoAnchorDisk => "audit.no_anchor_disk",
            Self::UnknownSink { .. } => "audit.unknown_sink",
            Self::Sink { .. } => "audit.sink",
        }
    }

    /// What went wrong and what to do next, for the developer: never in a response while
    /// `APP_DEBUG` is off, as it names chains and sinks.
    ///
    /// ```
    /// let hint = laravel_audit_chain::Error::NoAnchorDisk.hint();
    ///
    /// assert!(hint.contains("anchor_disk"));
    /// ```
    #[must_use]
    pub fn hint(&self) -> String {
        match self {
            Self::HeadMissing { organization_id } => format!(
                "Chain {organization_id} has events but its row in audit_chain_heads is gone, so nothing more is recorded in it: run audit:verify, and restore the head from a backup or the latest anchor"
            ),
            Self::InvalidEvent { reason } => format!(
                "The event can't be recorded, as {reason}: actions are 1 to 100 characters, types and states up to 100, IDs up to 255, no text has a NUL, and integers in details are within ±(2^53 - 1), so store bigger ones as strings"
            ),
            Self::NoAnchorDisk => "Set a disk for anchors with AuditChainServiceProvider::new().anchor_disk(\"..\") or AUDIT_ANCHOR_DISK, ideally a bucket with Object Lock".to_owned(),
            Self::UnknownSink { name } => format!(
                "No sink is named `{name}`: add it with AuditChainServiceProvider::new().sink(..), or leave out --sink for every sink"
            ),
            Self::Sink { sink, reason } => {
                format!("The sink `{sink}` failed: {reason}. The next run sends it again")
            }
        }
    }
}
