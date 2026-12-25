//! Anchoring a chain's head to a disk out of the database's reach, and to each sink.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use laravel::storage::{self, FakeDisk};
use laravel::str::Uuid;
use laravel::stream::TryStreamExt;
use laravel::testing::prelude::*;
use laravel_audit_chain::events::ChainAnchored;
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::sinks::{Delivery, Sink};
use laravel_audit_chain::{Anchor, async_trait};

/// A sink that keeps the anchors it's sent.
#[derive(Clone, Default)]
struct Anchors(Arc<Mutex<Vec<Anchor>>>);

#[async_trait]
impl Sink for Anchors {
    fn name(&self) -> &str {
        "anchors"
    }

    async fn ship(&self, events: &[AuditEvent]) -> laravel::Result<Vec<Delivery>> {
        Ok(events.iter().map(|_| Delivery::Stored).collect())
    }

    async fn count(&self, _organization_id: i64) -> laravel::Result<u64> {
        Ok(0)
    }

    async fn hash_of(
        &self,
        _organization_id: i64,
        _event: Uuid,
    ) -> laravel::Result<Option<String>> {
        Ok(None)
    }

    async fn anchor(&self, anchor: &Anchor) -> laravel::Result<()> {
        self.0.lock().unwrap().push(anchor.clone());
        Ok(())
    }
}

/// A cluster of one, anchoring to a faked `s3` disk and to `sink`.
async fn anchored(sink: Anchors) -> (Cluster, FakeDisk) {
    let provider = AuditChainServiceProvider::new().anchor_disk("s3").sink(sink);
    let cluster = cluster_with(1, |url| application_with(url, provider.clone())).await;
    let disk = cluster.outside(async || storage::fake("s3")).await.unwrap();
    (cluster, disk)
}

#[tokio::test]
async fn anchors_the_head_in_a_file_named_by_its_seq_and_tells_each_sink() {
    let sink = Anchors::default();
    let (cluster, disk) = anchored(sink.clone()).await;
    let (anchor, events, dispatched) = cluster
        .on(0, async || {
            let dispatched = laravel::event::fake();
            let events = record(3).await?;
            let anchor = Chain::current().anchor().await?.expect("an anchor");
            Ok((anchor, events, dispatched))
        })
        .await
        .unwrap();
    let last = &events[2];
    assert_eq!(
        (
            anchor.organization_id,
            anchor.seq,
            Some(&anchor.hash),
            Some(anchor.event_id)
        ),
        (last.organization_id, 3, last.hash.as_ref(), Some(last.id))
    );
    assert_eq!(anchor.anchored_at.to_string(), NOW);
    assert_eq!(
        anchor.path,
        format!(
            "audit-anchors/{}/00000000000000000003.json",
            last.organization_id
        )
    );
    let file: Anchor = cluster
        .outside(async || disk.json(&anchor.path).await)
        .await
        .unwrap();
    assert_eq!(file, anchor);
    assert_eq!(*sink.0.lock().unwrap(), std::slice::from_ref(&anchor));
    dispatched.assert_dispatched_where::<ChainAnchored>(|event| {
        (event.organization_id, event.seq, event.path.as_str())
            == (anchor.organization_id, 3, anchor.path.as_str())
    });
}

#[tokio::test]
async fn anchoring_again_at_the_same_head_writes_nothing() {
    let sink = Anchors::default();
    let (cluster, disk) = anchored(sink.clone()).await;
    let first = cluster
        .on(0, async || {
            record(2).await?;
            Chain::current().anchor().await
        })
        .await
        .unwrap()
        .expect("an anchor");
    cluster.travel_to("2027-01-05T04:45:00Z");
    let (again, next) = cluster
        .on(0, async || {
            let again = Chain::current().anchor().await?.expect("an anchor");
            record(1).await?;
            let next = Chain::current().anchor().await?.expect("an anchor");
            Ok((again, next))
        })
        .await
        .unwrap();
    // The first anchor, as it was written, which sinks were told of once...
    assert_eq!(again, first);
    assert_eq!(again.anchored_at.to_string(), NOW);
    // ..and a file for each head.
    assert_eq!(next.seq, 3);
    assert_eq!(next.anchored_at.to_string(), "2027-01-05T04:45:00Z");
    cluster
        .outside(async || {
            disk.assert_exists(&first.path).await;
            disk.assert_exists(&next.path).await;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(*sink.0.lock().unwrap(), [first, next]);
}

#[tokio::test]
async fn a_chain_without_events_has_nothing_to_anchor() {
    let sink = Anchors::default();
    let (cluster, disk) = anchored(sink.clone()).await;
    let anchor = cluster
        .on(0, async || Chain::current().anchor().await)
        .await
        .unwrap();
    assert_eq!(anchor, None);
    let files: Vec<String> = cluster
        .outside(async || disk.all_files("").try_collect().await)
        .await
        .unwrap();
    assert!(files.is_empty(), "{files:?}");
    assert!(sink.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn anchoring_needs_a_disk() {
    let cluster = cluster(1).await;
    let error = cluster
        .on(0, async || {
            record(1).await?;
            Chain::current().anchor().await
        })
        .await
        .unwrap_err();
    assert_eq!(Error::from_laravel(&error), Some(&Error::NoAnchorDisk));
    // The command warns and succeeds, so a schedule without a disk isn't a failure...
    cluster
        .app()
        .command("audit:anchor")
        .await
        .assert_successful()
        .assert_error_output_contains("No disk is set for audit anchors, so nothing was anchored");
}

#[tokio::test]
async fn audit_anchor_anchors_each_chain() {
    let (cluster, disk) = anchored(Anchors::default()).await;
    let chain = cluster
        .on(0, async || {
            record(2).await?;
            Ok(chain_id())
        })
        .await
        .unwrap();
    let output = cluster.app().command("audit:anchor").await;
    output
        .assert_successful()
        .assert_error_output_contains(&format!(
            "anchored at seq 2: audit-anchors/{chain}/00000000000000000002.json."
        ));
    #[cfg(feature = "organization")]
    output
        .assert_error_output_contains("[application] has no events to anchor yet.")
        .assert_error_output_contains("[Acme (`acme`)] anchored at seq 2");
    cluster
        .outside(async || {
            disk.assert_exists(&format!("audit-anchors/{chain}/00000000000000000002.json"))
                .await;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn the_anchor_schedule_needs_a_disk() {
    let without = cluster(1).await;
    without
        .app()
        .command("schedule:list")
        .await
        .assert_successful()
        .assert_output_contains("audit:verify")
        .assert_output_missing("audit:anchor");
    // A disk from the environment counts as the provider's...
    let url = format!("sqlite://{}/unused.sqlite", std::env::temp_dir().display());
    let app = application(&url)
        .with_env("AUDIT_ANCHOR_DISK", "s3")
        .create();
    app.command("schedule:list")
        .await
        .assert_successful()
        .assert_output_contains("audit:anchor");
}
