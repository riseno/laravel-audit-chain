//! A sink in memory, for tests.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use laravel::str::Uuid;

use crate::sinks::{Delivery, Sink};
use crate::{Anchor, AuditEvent};

/// A sink that keeps what it's shipped in memory, for tests: add a clone of it to the provider,
/// and read the other clone, such as one the test application's `with_services` puts in its
/// container for a test's `app.resolve::<FakeSink>()`. Clones share what it holds.
///
/// ```
/// use laravel_audit_chain::AuditChainServiceProvider;
/// use laravel_audit_chain::sinks;
///
/// let sink = sinks::fake();
/// let provider = AuditChainServiceProvider::new().sink(sink.clone());
/// // ..record events and `Chain::current().ship().await?`, then:
/// assert_eq!(sink.events(), []);
/// ```
#[derive(Clone, Debug)]
pub struct FakeSink {
    name: String,
    held: Arc<Mutex<Held>>,
}

#[derive(Debug, Default)]
struct Held {
    events: Vec<AuditEvent>,
    anchors: Vec<Anchor>,
    refusing: HashSet<Uuid>,
    set_up: bool,
}

/// A [`FakeSink`] named `fake`.
#[must_use = "add a clone to the provider: `AuditChainServiceProvider::new().sink(sink.clone())`"]
pub fn fake() -> FakeSink {
    FakeSink {
        name: "fake".to_owned(),
        held: Arc::default(),
    }
}

impl FakeSink {
    /// The fake under another name, for a test with two sinks, each with its cursors.
    ///
    /// ```
    /// let archive = laravel_audit_chain::sinks::fake().named("archive");
    /// ```
    #[must_use]
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// The events it holds, from every chain, in the order it stored them.
    #[must_use]
    pub fn events(&self) -> Vec<AuditEvent> {
        self.held().events.clone()
    }

    /// The anchors it was sent.
    #[must_use]
    pub fn anchors(&self) -> Vec<Anchor> {
        self.held().anchors.clone()
    }

    /// Refuses `event` the next time it's shipped, as a store that can't take it then.
    pub fn refuse(&self, event: Uuid) {
        self.held().refusing.insert(event);
    }

    /// Whether `audit:sink-setup` ran its [`setup`](Sink::setup).
    #[must_use]
    pub fn is_set_up(&self) -> bool {
        self.held().set_up
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait::async_trait]
impl Sink for FakeSink {
    fn name(&self) -> &str {
        &self.name
    }

    async fn ship(&self, events: &[AuditEvent]) -> laravel::Result<Vec<Delivery>> {
        let mut held = self.held();
        Ok(events
            .iter()
            .map(|event| {
                if held.refusing.remove(&event.id) {
                    return Delivery::Refused("the fake refused it".to_owned());
                }
                match held.events.iter().find(|kept| kept.id == event.id) {
                    Some(kept)
                        if (kept.organization_id, &kept.hash)
                            != (event.organization_id, &event.hash) =>
                    {
                        return Delivery::Refused(
                            "it holds another version of the event".to_owned(),
                        );
                    }
                    Some(_) => {}
                    None => held.events.push(event.clone()),
                }
                Delivery::Stored
            })
            .collect())
    }

    async fn count(&self, organization_id: i64) -> laravel::Result<u64> {
        let held = self.held();
        Ok(held
            .events
            .iter()
            .filter(|event| event.organization_id == organization_id)
            .count() as u64)
    }

    async fn hash_of(&self, organization_id: i64, event: Uuid) -> laravel::Result<Option<String>> {
        Ok(self
            .held()
            .events
            .iter()
            .find(|kept| kept.organization_id == organization_id && kept.id == event)
            .and_then(|kept| kept.hash.clone()))
    }

    async fn anchor(&self, anchor: &Anchor) -> laravel::Result<()> {
        self.held().anchors.push(anchor.clone());
        Ok(())
    }

    async fn setup(&self) -> laravel::Result<()> {
        self.held().set_up = true;
        Ok(())
    }
}
