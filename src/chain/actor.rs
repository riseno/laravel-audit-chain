//! An actor who is no model: a type and a name.

/// Who did something, when the application has no model of them to pass to `by(&model)`: a type
/// such as `user` or `operator`, a name, and their ID where there is one. Pass it to
/// [`by_actor`](crate::PendingEvent::by_actor).
///
/// An actor with the type of a model's morph name and its key as the ID is the same actor as the
/// model, so [`actor_is`](crate::AuditEvent::actor_is) finds it.
///
/// ```
/// use laravel_audit_chain::Actor;
///
/// let dana = Actor::new("user", "Dana").id(7);
/// let sam = Actor::new("operator", "Sam");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    pub(crate) kind: String,
    pub(crate) id: Option<String>,
    pub(crate) name: String,
}

impl Actor {
    /// An actor of type `actor_type` named `name`, with no ID.
    pub fn new(actor_type: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            kind: actor_type.into(),
            id: None,
            name: name.into(),
        }
    }

    /// Their ID, kept as text.
    #[must_use]
    pub fn id(mut self, id: impl ToString) -> Self {
        self.id = Some(id.to_string());
        self
    }
}
