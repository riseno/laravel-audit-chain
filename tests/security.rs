//! Attacks from the 0.1.0 security review, each tried for real: a database owner who rewrites a
//! chain and lets the next anchor or ship carry the rewrite, a row forged before the first place,
//! a sink that stopped taking events, an anchor file that can't be read, and what a refusal or an
//! export gives away.

mod common;

use common::*;
use laravel::db;
use laravel::http::client;
use laravel::storage::{self, FakeDisk};
use laravel::testing::prelude::*;
use laravel_audit_chain::events::ChainBroken;
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::sinks::{self, Delivery, ElasticSink, FakeSink, Sink};
use laravel_audit_chain::{Anchor, ImportedEvent, Problem};
use serde_json::json;

/// A cluster of one, anchoring to a faked `s3` disk and shipping to `sink`.
async fn guarded(sink: &FakeSink) -> (Cluster, FakeDisk) {
    let provider = AuditChainServiceProvider::new()
        .anchor_disk("s3")
        .sink(sink.clone());
    let cluster = cluster_with(1, |url| application_with(url, provider.clone())).await;
    let disk = cluster.outside(async || storage::fake("s3")).await.unwrap();
    (cluster, disk)
}

/// The daily `audit:anchor` writes the head as the database has it. A rewrite made between a
/// verify and the next anchor is anchored, and an older anchor is what still disagrees.
#[tokio::test]
async fn an_anchor_written_after_a_rewrite_does_not_hide_it() {
    let (cluster, _disk) = guarded(&sinks::fake()).await;
    let (problems, events) = cluster
        .on(0, async || {
            let events = record(5).await?;
            Chain::current().anchor().await?;
            rewrite(&events, 2, "document.voided").await?;
            record(1).await?;
            Chain::current().anchor().await?;
            Ok((Chain::current().verify().await?.problems, events))
        })
        .await
        .unwrap();
    let [
        Problem::AnchorMismatch {
            seq: 5, anchored, ..
        },
    ] = problems.as_slice()
    else {
        panic!("{problems:?}");
    };
    assert_eq!(Some(anchored), events[4].hash.as_ref());
}

/// Whoever can write to the anchor disk adds an anchor for the rewritten chain, and one whose
/// content names another place than its file: neither hides the anchors before them.
#[tokio::test]
async fn a_forged_anchor_on_the_disk_does_not_hide_a_rewrite() {
    let (cluster, disk) = guarded(&sinks::fake()).await;
    let problems = cluster
        .on(0, async || {
            let events = record(5).await?;
            Chain::current().anchor().await?;
            rewrite(&events, 2, "document.voided").await?;
            let rewritten = record(1).await?.remove(0);
            let chain = chain_id();
            for (name, seq, hash, event_id) in [
                (6, 6, rewritten.hash.clone(), rewritten.id),
                (7, 1, events[0].hash.clone(), events[0].id),
            ] {
                let path = format!("audit-anchors/{chain}/{name:020}.json");
                let anchor: Anchor = serde_json::from_value(json!({
                    "organization_id": chain,
                    "seq": seq,
                    "hash": hash,
                    "event_id": event_id,
                    "anchored_at": NOW,
                    "path": path,
                }))?;
                disk.put(&path, serde_json::to_vec(&anchor)?).await?;
            }
            Ok(Chain::current().verify().await?.problems)
        })
        .await
        .unwrap();
    assert!(
        problems.contains(&Problem::BehindAnchor {
            head: 6,
            anchored: 7
        }),
        "{problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|problem| matches!(problem, Problem::AnchorMismatch { seq: 5, .. })),
        "{problems:?}"
    );
}

/// A file in the chain's anchors that can't be read stops the verify, which alerts as a broken
/// chain does rather than fall silent.
#[tokio::test]
async fn an_anchor_that_cant_be_read_still_alerts() {
    let (cluster, disk) = guarded(&sinks::fake()).await;
    let dispatched = cluster
        .outside(async || Ok(laravel::event::fake()))
        .await
        .unwrap();
    let chain = cluster
        .on(0, async || {
            record(2).await?;
            Chain::current().anchor().await?;
            let chain = chain_id();
            disk.put(
                &format!("audit-anchors/{chain}/00000000000000000009.json"),
                "not an anchor",
            )
            .await?;
            Ok(chain)
        })
        .await
        .unwrap();
    cluster
        .app()
        .command("audit:verify")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains(&format!(
            "couldn't be verified: The anchor audit-anchors/{chain}/00000000000000000009.json on the anchor disk can't be read"
        ))
        .assert_error_output_contains("restore its earlier version");
    dispatched.assert_dispatched_where::<ChainBroken>(|event| {
        (event.organization_id, event.problems, &event.first)
            == (chain, 0, &json!({ "problem": "unverified" }))
    });
}

/// The triggers guard UPDATE and DELETE, not INSERT: a row forged at seq 0, with its hash right,
/// reads as the chain's first event.
#[tokio::test]
async fn an_event_forged_before_the_first_place_is_caught() {
    let cluster = cluster(1).await;
    let (problems, forged) = cluster
        .on(0, async || {
            record(2).await?;
            let id = laravel::str::uuid7();
            let mut forged = json!({
                "id": id,
                "organization_id": chain_id(),
                "seq": 0,
                "action": "request.approved",
                "actor_type": "user",
                "actor_id": "1",
                "subject_type": "request",
                "subject_id": "r-1",
                "from_state": null,
                "to_state": null,
                "details": null,
                "prev_hash": "0".repeat(64),
                "created_at": "2027-01-01T09:00:00Z",
            });
            forged["hash"] = json!(recompute(&forged));
            db::table("audit_chain_events")
                .insert(db::values! {
                    id: id,
                    organization_id: chain_id(),
                    seq: 0_i64,
                    action: "request.approved",
                    actor_type: "user",
                    actor_id: "1",
                    subject_type: "request",
                    subject_id: "r-1",
                    prev_hash: "0".repeat(64),
                    hash: forged["hash"].as_str().unwrap_or_default(),
                    created_at: "2027-01-01T09:00:00Z".parse::<laravel::time::Timestamp>()?,
                })
                .await?;
            Ok((Chain::current().verify().await?.problems, id))
        })
        .await
        .unwrap();
    assert_eq!(problems, [Problem::BeforeFirst { seq: 0, id: forged }]);
}

/// The head's trigger lets it move forward, which needs no dropped trigger: forged forward, past
/// any event, it names places and a hash the chain doesn't have.
#[tokio::test]
async fn a_head_forged_forward_is_caught() {
    let cluster = cluster(1).await;
    let problems = cluster
        .on(0, async || {
            record(3).await?;
            sql(format!(
                "update audit_chain_heads set seq = 5, hash = '{}' where organization_id = {}",
                "f".repeat(64),
                chain_id()
            ))
            .await?;
            Ok(Chain::current().verify().await?.problems)
        })
        .await
        .unwrap();
    assert_eq!(
        problems,
        [
            Problem::Missing { from: 4, to: 5 },
            Problem::HeadMismatch {
                seq: 5,
                hash: "f".repeat(64)
            },
        ]
    );
}

/// A rewrite of events a sink holds already, with the hashes and head recomputed: the next ship
/// would carry on from the rewritten chain and leave reconcile in sync, so it refuses to.
#[tokio::test]
async fn a_rewrite_of_shipped_events_stops_shipping() {
    let sink = sinks::fake();
    let (cluster, _disk) = guarded(&sink).await;
    let (shipped, reconciled) = cluster
        .on(0, async || {
            let events = record(3).await?;
            Chain::current().ship().await?;
            rewrite(&events, 2, "document.voided").await?;
            record(1).await?;
            Ok((
                Chain::current().ship().await?,
                Chain::current().reconcile().await?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((shipped[0].stored, shipped[0].seq), (0, 3));
    assert!(
        shipped[0]
            .refused
            .as_deref()
            .is_some_and(|reason| reason.contains("another hash for seq 3")),
        "{shipped:?}"
    );
    assert!(!reconciled[0].is_in_sync(), "{reconciled:?}");
    assert_eq!(sink.events().len(), 3);
}

/// The same rewrite, with the cursor set back to before it: the events sent again are another
/// version of those the sink holds, which it refuses rather than count as stored.
#[tokio::test]
async fn a_rewrite_sent_again_from_a_cursor_set_back_is_refused() {
    let sink = sinks::fake();
    let (cluster, _disk) = guarded(&sink).await;
    let (shipped, reconciled) = cluster
        .on(0, async || {
            let events = record(3).await?;
            Chain::current().ship().await?;
            rewrite(&events, 2, "document.voided").await?;
            sql("update audit_chain_cursors set seq = 1").await?;
            record(1).await?;
            Ok((
                Chain::current().ship().await?,
                Chain::current().reconcile().await?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((shipped[0].stored, shipped[0].seq), (0, 1));
    assert!(
        shipped[0]
            .refused
            .as_deref()
            .is_some_and(|reason| reason.contains("another version")),
        "{shipped:?}"
    );
    assert!(!reconciled[0].is_in_sync(), "{reconciled:?}");
}

/// A sink that stopped taking events, such as Elastic with its indices read-only past the disk's
/// flood stage, holds what its cursor says and nothing more: reconcile finds it a day behind.
#[tokio::test]
async fn a_sink_a_day_behind_is_out_of_sync() {
    let sink = sinks::fake();
    let (cluster, _disk) = guarded(&sink).await;
    let reconcile = async || {
        cluster
            .on(0, async || Chain::current().reconcile().await)
            .await
            .unwrap()
            .remove(0)
    };
    // Never shipped, and recorded two days ago...
    cluster.on(0, async || record(2).await).await.unwrap();
    cluster.travel_to("2027-01-06T09:00:00Z");
    let never = reconcile().await;
    assert_eq!(
        never.stalled_since.map(|at| at.to_string()).as_deref(),
        Some(NOW)
    );
    assert!(!never.is_in_sync(), "{never:?}");
    // ..shipped, then an event recorded and left a day...
    cluster
        .on(0, async || Chain::current().ship().await)
        .await
        .unwrap();
    assert!(reconcile().await.is_in_sync());
    cluster.on(0, async || record(1).await).await.unwrap();
    cluster.travel_to("2027-01-07T09:00:01Z");
    assert!(!reconcile().await.is_in_sync());
    // ..and a backfill of old events just after a ship isn't a stall.
    cluster
        .on(0, async || {
            Chain::current().ship().await?;
            Chain::current()
                .import([ImportedEvent::new("legacy.event").at("2026-06-01T12:00:00Z".parse()?)])
                .await?;
            Chain::current().backfill().await
        })
        .await
        .unwrap();
    let after = reconcile().await;
    assert_eq!(after.stalled_since, None);
    assert!(after.last_matches && after.shipped == 3, "{after:?}");
}

/// An export is recorded before it's written, so one whose record can't be made isn't written.
#[tokio::test]
async fn an_export_without_its_record_isnt_written() {
    let cluster = cluster(1).await;
    let local = cluster
        .outside(async || storage::fake("local"))
        .await
        .unwrap();
    let (refused, written) = cluster
        .on(0, async || {
            record(2).await?;
            let refused = Chain::current()
                .export()
                .by_system("x".repeat(300))
                .store("exports/audit.csv")
                .await
                .unwrap_err();
            Ok((refused, local.exists("exports/audit.csv").await?))
        })
        .await
        .unwrap();
    assert!(
        matches!(
            Error::from_laravel(&refused),
            Some(Error::InvalidEvent { .. })
        ),
        "{refused}"
    );
    assert!(!written, "the export was written without its record");
}

/// Elastic's reason for refusing a document can quote the field's value, which would put an
/// event's details in `audit:ship`'s output and the logs: the quote is left out.
#[tokio::test]
async fn a_refusal_doesnt_quote_the_event() {
    let cluster = cluster(1).await;
    let _http = cluster
        .outside(async || {
            Ok(client::fake().with(
                "es.test/*",
                json!({ "errors": true, "items": [{ "create": { "_id": "..", "status": 400, "error": {
                    "type": "document_parsing_exception",
                    "reason": "[1:120] failed to parse field [actor_id] of type [keyword] in document with id '..'. Preview of field's value: 'a secret'",
                } } }] }),
            ))
        })
        .await
        .unwrap();
    let deliveries = cluster
        .on(0, async || {
            let events = record(1).await?;
            ElasticSink::new("https://es.test").ship(&events).await
        })
        .await
        .unwrap();
    assert_eq!(
        deliveries,
        [Delivery::Refused(
            "400 document_parsing_exception: [1:120] failed to parse field [actor_id] of type [keyword] in document with id '..'".to_owned()
        )]
    );
}
