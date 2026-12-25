//! Verifying a chain against its latest anchor, which catches what the walk can't: a rewrite with
//! every hash and the head recomputed, and a tail cut with the head set back to match.

mod common;

use common::*;
use laravel::storage::{self, FakeDisk};
use laravel::testing::prelude::*;
use laravel_audit_chain::events::ChainBroken;
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::{Anchor, Problem};
use serde_json::json;

/// A cluster of one, anchoring to a faked `s3` disk.
async fn anchored() -> (Cluster, FakeDisk) {
    let cluster = cluster_with(1, |url| {
        application_with(url, AuditChainServiceProvider::new().anchor_disk("s3"))
    })
    .await;
    let disk = cluster.outside(async || storage::fake("s3")).await.unwrap();
    (cluster, disk)
}

/// Rewrites the current chain from `seq` on, as a database owner with the triggers dropped can:
/// `action` changed there, each hash after it recomputed and linked, and the head moved to match.
async fn rewrite(events: &[AuditEvent], seq: usize, action: &str) -> laravel::Result<()> {
    drop_triggers().await?;
    let mut events = events.to_vec();
    events[seq - 1].action = action.to_owned();
    for i in seq - 1..events.len() {
        if i > 0 {
            events[i].prev_hash = events[i - 1].hash.clone();
        }
        events[i].hash = Some(recompute(&serde_json::to_value(&events[i])?));
        let event = &events[i];
        sql(format!(
            "update audit_chain_events set action = '{}', prev_hash = '{}', hash = '{}' where id = '{}'",
            event.action,
            event.prev_hash.as_deref().unwrap_or_default(),
            event.hash.as_deref().unwrap_or_default(),
            event.id
        ))
        .await?;
    }
    sql(format!(
        "update audit_chain_heads set hash = '{}' where organization_id = {}",
        events
            .last()
            .and_then(|event| event.hash.as_deref())
            .unwrap_or_default(),
        chain_id()
    ))
    .await
}

#[tokio::test]
async fn an_intact_chain_matches_its_latest_anchor() {
    let (cluster, _disk) = anchored().await;
    let (report, anchor) = cluster
        .on(0, async || {
            record(2).await?;
            Chain::current().anchor().await?;
            record(1).await?;
            let anchor = Chain::current().anchor().await?;
            // Appends after the anchor are only consistent with themselves until the next one...
            record(2).await?;
            Ok((Chain::current().verify().await?, anchor))
        })
        .await
        .unwrap();
    assert_eq!(report.problems, []);
    assert_eq!(report.checked, 5);
    assert_eq!(report.anchor, anchor);
    assert_eq!(report.anchor.map(|anchor| anchor.seq), Some(3));
}

#[tokio::test]
async fn a_rewrite_with_its_hashes_and_head_recomputed_misses_the_anchor() {
    let (cluster, _disk) = anchored().await;
    let (problems, events) = cluster
        .on(0, async || {
            let events = record(5).await?;
            Chain::current().anchor().await?;
            rewrite(&events, 2, "document.voided").await?;
            Ok((Chain::current().verify().await?.problems, events))
        })
        .await
        .unwrap();
    // Every link and the head agree, as they were recomputed: the anchor alone disagrees.
    let [
        Problem::AnchorMismatch {
            seq,
            anchored,
            found,
        },
    ] = problems.as_slice()
    else {
        panic!("{problems:?}");
    };
    assert_eq!((*seq, Some(anchored)), (5, events[4].hash.as_ref()));
    assert!(found.is_some() && found != &events[4].hash, "{found:?}");
}

#[tokio::test]
async fn a_rewrite_before_the_latest_anchor_is_caught_by_it() {
    let (cluster, _disk) = anchored().await;
    let problems = cluster
        .on(0, async || {
            let events = record(4).await?;
            Chain::current().anchor().await?;
            // The anchor at seq 4 commits to every event before it, the first included...
            rewrite(&events, 1, "document.voided").await?;
            Ok(Chain::current().verify().await?.problems)
        })
        .await
        .unwrap();
    assert!(
        matches!(
            problems.as_slice(),
            [Problem::AnchorMismatch { seq: 4, .. }]
        ),
        "{problems:?}"
    );
}

#[tokio::test]
async fn a_cut_tail_with_its_head_set_back_is_behind_the_anchor() {
    let (cluster, _disk) = anchored().await;
    let problems = cluster
        .on(0, async || {
            let events = record(5).await?;
            Chain::current().anchor().await?;
            drop_triggers().await?;
            let chain = chain_id();
            sql(format!(
                "delete from audit_chain_events where organization_id = {chain} and seq > 3"
            ))
            .await?;
            sql(format!(
                "update audit_chain_heads set seq = 3, hash = '{}', last_event_id = '{}' where organization_id = {chain}",
                events[2].hash.as_deref().unwrap_or_default(),
                events[2].id
            ))
            .await?;
            Ok(Chain::current().verify().await?.problems)
        })
        .await
        .unwrap();
    // The walk to the head and the head agree: the anchor is past them.
    assert_eq!(
        problems,
        [Problem::BehindAnchor {
            head: 3,
            anchored: 5
        }]
    );
}

#[tokio::test]
async fn a_chain_deleted_with_its_head_is_behind_its_anchor() {
    let (cluster, _disk) = anchored().await;
    let report = cluster
        .on(0, async || {
            record(3).await?;
            Chain::current().anchor().await?;
            drop_triggers().await?;
            let chain = chain_id();
            sql(format!(
                "delete from audit_chain_events where organization_id = {chain}"
            ))
            .await?;
            sql(format!(
                "delete from audit_chain_heads where organization_id = {chain}"
            ))
            .await?;
            Chain::current().verify().await
        })
        .await
        .unwrap();
    assert_eq!(report.head, None);
    assert_eq!(report.checked, 0);
    assert_eq!(
        report.problems,
        [Problem::BehindAnchor {
            head: 0,
            anchored: 3
        }]
    );
}

#[tokio::test]
async fn the_latest_anchor_is_the_highest_seq() {
    let (cluster, disk) = anchored().await;
    let report = cluster
        .on(0, async || {
            record(12).await?;
            let chain = chain_id();
            // Written out of order, and beside a file that isn't an anchor...
            for seq in [10, 9, 2] {
                let anchor: Anchor = serde_json::from_value(json!({
                    "organization_id": chain,
                    "seq": seq,
                    "hash": "f".repeat(64),
                    "event_id": laravel::str::Uuid::nil(),
                    "anchored_at": NOW,
                    "path": format!("audit-anchors/{chain}/{seq:020}.json"),
                }))?;
                disk.put(&anchor.path, serde_json::to_vec(&anchor)?).await?;
            }
            disk.put(&format!("audit-anchors/{chain}/README.txt"), "notes")
                .await?;
            Chain::current().verify().await
        })
        .await
        .unwrap();
    assert_eq!(report.anchor.as_ref().map(|anchor| anchor.seq), Some(10));
    assert!(
        matches!(
            report.problems.as_slice(),
            [Problem::AnchorMismatch { seq: 10, .. }]
        ),
        "{:?}",
        report.problems
    );
}

#[tokio::test]
async fn audit_verify_names_the_anchor_and_dispatches_chain_broken() {
    let (cluster, _disk) = anchored().await;
    let dispatched = cluster
        .outside(async || Ok(laravel::event::fake()))
        .await
        .unwrap();
    let (chain, events) = cluster
        .on(0, async || {
            let events = record(5).await?;
            Chain::current().anchor().await?;
            Ok((chain_id(), events))
        })
        .await
        .unwrap();
    cluster
        .app()
        .command("audit:verify")
        .await
        .assert_successful()
        .assert_error_output_contains("intact: 5 events verified, anchored at seq 5.");
    dispatched.assert_not_dispatched::<ChainBroken>();

    cluster
        .on(0, async || {
            drop_triggers().await?;
            sql(format!(
                "delete from audit_chain_events where organization_id = {chain} and seq > 3"
            ))
            .await?;
            sql(format!(
                "update audit_chain_heads set seq = 3 where organization_id = {chain}"
            ))
            .await
        })
        .await
        .unwrap();
    cluster
        .app()
        .command("audit:verify")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("BROKEN: 2 problems")
        .assert_error_output_contains("the head is at seq 3, behind the anchor at seq 5");
    // The head still names the cut event's hash, so the first problem is where the chain ends...
    let first = json!({ "problem": "head_mismatch", "seq": 3, "hash": events[4].hash });
    dispatched.assert_dispatched_times::<ChainBroken>(1);
    dispatched.assert_dispatched_where::<ChainBroken>(|event| {
        (event.organization_id, event.problems, &event.first) == (chain, 2, &first)
    });
}
