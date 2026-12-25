//! Many servers at once: appends to one chain take every place once, with no fork, while other
//! servers ship, anchor, verify, backfill and export it.

mod common;

use common::*;
use laravel::storage::{self, FakeDisk};
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::sinks::{self, FakeSink};
use laravel_audit_chain::{ImportedEvent, Problem};
use serde_json::{Value, json};

/// Three servers shipping to `sink`, the first anchoring to a faked `s3` disk and exporting to a
/// faked `local` one, which it returns: `audit:anchor` and `audit:verify` run on one server, and
/// a fake disk is the server's own.
async fn busy(sink: &FakeSink) -> (Cluster, FakeDisk) {
    let provider = AuditChainServiceProvider::new()
        .anchor_disk("s3")
        .sink(sink.clone());
    let cluster = cluster_with(3, |url| application_with(url, provider.clone())).await;
    let local = cluster
        .outside(async || {
            storage::fake("s3")?;
            storage::fake("local")
        })
        .await
        .unwrap();
    (cluster, local)
}

/// Done, with no problems to report.
fn done<T>(result: laravel::Result<T>) -> laravel::Result<Vec<Problem>> {
    result.map(|_| Vec::new())
}

/// The seqs `sink` holds of the current chain, in the order it stored them.
fn held(sink: &FakeSink, chain: i64) -> Vec<i64> {
    sink.events()
        .iter()
        .filter(|event| event.organization_id == chain)
        .filter_map(|event| event.seq)
        .collect()
}

/// `n` events of another log, from before the chain.
fn legacy(n: usize) -> impl Iterator<Item = ImportedEvent> + Send {
    let at = "2026-06-01T12:00:00Z".parse().expect("an instant");
    (0..n).map(move |i| {
        ImportedEvent::new("legacy.event")
            .at(at)
            .with(json!({ "i": i }))
    })
}

#[tokio::test]
async fn sixty_appends_on_three_servers_make_one_unbroken_chain() {
    let cluster = cluster(3).await;
    let results = cluster
        .race(60, |i| {
            Box::pin(async move { audit("document.signed").with(json!({ "i": i })).await })
        })
        .await;
    let mut seqs: Vec<i64> = results
        .into_iter()
        .map(|result| result.unwrap().seq.unwrap())
        .collect();
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=60).collect::<Vec<_>>());
    cluster
        .on(1, async || {
            let report = Chain::current().verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            assert_eq!(
                (report.checked, report.head.map(|head| head.seq)),
                (60, Some(60))
            );
            Ok(())
        })
        .await
        .unwrap();
}

/// Acme's, Globex's and the application's chains, appended to at once, each stay whole and apart.
#[cfg(feature = "organization")]
#[tokio::test]
async fn chains_appended_to_at_once_stay_apart() {
    let cluster = cluster(3).await;
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    let results = cluster
        .race(60, |i| {
            let globex = globex.clone();
            Box::pin(async move {
                match i % 3 {
                    0 => audit("document.signed").await,
                    1 => globex.execute(|| audit("document.signed")).await,
                    _ => Chain::platform().record("plugin.enabled").await,
                }
            })
        })
        .await;
    for result in results {
        result.unwrap();
    }
    let acme = cluster.organization.clone();
    for organization in [Some(acme), Some(globex), None] {
        let report = cluster
            .outside(async || match &organization {
                Some(organization) => organization.execute(|| Chain::current().verify()).await,
                None => Chain::platform().verify().await,
            })
            .await
            .unwrap();
        assert!(report.is_intact(), "{:?}", report.problems);
        assert_eq!(report.checked, 20);
    }
}

/// Servers ship while others append, and the cursor they share never counts an event twice.
/// Reconcile runs once the ships are done: during one, the sink may hold more than the cursor.
#[tokio::test]
async fn servers_ship_while_others_append_and_the_sink_holds_each_event_once() {
    let sink = sinks::fake();
    let (cluster, _) = busy(&sink).await;
    let results = cluster
        .race(60, |i| {
            Box::pin(async move {
                if i % 4 == 0 {
                    Chain::current().ship().await.map(drop)
                } else {
                    audit("document.signed").await.map(drop)
                }
            })
        })
        .await;
    for result in results {
        result.unwrap();
    }
    let (found, chain) = cluster
        .on(1, async || {
            Chain::current().ship().await?;
            Ok((Chain::current().reconcile().await?, chain_id()))
        })
        .await
        .unwrap();
    assert!(found[0].is_in_sync(), "{found:?}");
    assert_eq!(found[0].shipped, 45);
    assert_eq!(held(&sink, chain), (1..=45).collect::<Vec<_>>());
}

/// The first server anchors and verifies as the three append: no anchor written meanwhile reads
/// as one the chain is behind, or doesn't match.
#[tokio::test]
async fn one_server_anchors_and_verifies_while_three_append() {
    let (cluster, _) = busy(&sinks::fake()).await;
    let results = cluster
        .race(60, |i| {
            Box::pin(async move {
                // The first server's, as i % 3 picks the server...
                if i % 6 == 0 {
                    Chain::current().anchor().await?;
                    Ok(Chain::current().verify().await?.problems)
                } else {
                    done(audit("document.signed").await)
                }
            })
        })
        .await;
    for result in results {
        assert_eq!(result.unwrap(), []);
    }
    let report = cluster
        .on(0, async || {
            Chain::current().anchor().await?;
            Chain::current().verify().await
        })
        .await
        .unwrap();
    assert!(report.is_intact(), "{:?}", report.problems);
    assert_eq!(
        (report.checked, report.anchor.map(|anchor| anchor.seq)),
        (50, Some(50))
    );
}

/// Backfills of two organizations' imports run as servers append to theirs and the application's
/// chain: each chain takes its own events, every one once.
#[cfg(feature = "organization")]
#[tokio::test]
async fn backfills_and_appends_across_organizations_keep_each_chain_whole() {
    let cluster = cluster(3).await;
    let acme = cluster.organization.clone();
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    for organization in [&acme, &globex] {
        cluster
            .outside(async || {
                organization
                    .execute(|| Chain::current().import(legacy(30)))
                    .await
            })
            .await
            .unwrap();
    }
    let results = cluster
        .race(60, |i| {
            let globex = globex.clone();
            // Inside Acme, as the race runs...
            Box::pin(async move {
                match i % 6 {
                    0 => Chain::current().backfill().await,
                    1 => globex.execute(|| Chain::current().backfill()).await,
                    2 | 3 => audit("document.signed").await.map(|_| 0),
                    4 => globex.execute(|| audit("document.signed")).await.map(|_| 0),
                    _ => Chain::platform().record("plugin.enabled").await.map(|_| 0),
                }
            })
        })
        .await;
    let backfilled: u64 = results.into_iter().map(Result::unwrap).sum();
    assert_eq!(backfilled, 60);
    // Each import backfilled in one batch, with its record...
    for (organization, checked) in [(Some(&acme), 51), (Some(&globex), 41), (None, 10)] {
        let report = cluster
            .outside(async || match organization {
                Some(organization) => organization.execute(|| Chain::current().verify()).await,
                None => Chain::platform().verify().await,
            })
            .await
            .unwrap();
        assert!(report.is_intact(), "{:?}", report.problems);
        assert_eq!((report.checked, report.unchained), (checked, 0));
    }
}

/// Every part at once on three servers: appends to the current chain and the application's, the
/// backfill of an import, shipping, anchoring, verifying and exports. Then the chain is whole, the
/// sink holds each event once, and the anchor and an export match it.
#[tokio::test]
async fn every_part_at_once_on_three_servers() {
    let sink = sinks::fake();
    let (cluster, local) = busy(&sink).await;
    cluster
        .on(0, async || Chain::current().import(legacy(40)).await)
        .await
        .unwrap();
    let results = cluster
        .race(90, |i| {
            Box::pin(async move {
                // i % 3 is the server, the first holding the disks, and i / 3 the round...
                match (i % 3, i / 3 % 3) {
                    (0, 0) => {
                        Chain::current().anchor().await?;
                        Ok(Chain::current().verify().await?.problems)
                    }
                    (0, 1) => {
                        let path = format!("exports/{i}.jsonl");
                        done(Chain::current().export().json().store(path).await)
                    }
                    (1, 0 | 2) => done(Chain::current().ship().await),
                    (2, 0) => done(Chain::current().backfill().await),
                    (2, 1) => done(Chain::platform().record("plugin.enabled").await),
                    _ => done(audit("document.signed").await),
                }
            })
        })
        .await;
    for result in results {
        assert_eq!(result.unwrap(), []);
    }
    // 30 appends, 10 exports' records, 40 backfilled and their record, and without the feature
    // the application's 10, as it's the one chain...
    let chained = if cfg!(feature = "organization") {
        81
    } else {
        91
    };
    let (report, found, rows, chain) = cluster
        .on(0, async || {
            Chain::current().backfill().await?;
            Chain::current().ship().await?;
            Chain::current().anchor().await?;
            let report = Chain::current().verify().await?;
            let found = Chain::current().reconcile().await?;
            let rows = Chain::current()
                .export()
                .json()
                .store("exports/all.jsonl")
                .await?;
            Ok((report, found, rows, chain_id()))
        })
        .await
        .unwrap();
    assert!(report.is_intact(), "{:?}", report.problems);
    assert_eq!(
        (
            report.checked,
            report.unchained,
            report.anchor.map(|anchor| anchor.seq)
        ),
        (chained, 0, Some(i64::try_from(chained).unwrap()))
    );
    assert!(found[0].is_in_sync(), "{found:?}");
    let every: Vec<i64> = (1..=i64::try_from(chained).unwrap()).collect();
    assert_eq!(held(&sink, chain), every);
    // The export has every event, each line hashing to its stored hash...
    assert_eq!(rows, chained);
    let file = cluster
        .outside(async || Ok(local.get("exports/all.jsonl").await?.to_vec()))
        .await
        .unwrap();
    let lines: Vec<Value> = String::from_utf8(file)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let seqs: Vec<i64> = lines
        .iter()
        .map(|line| line["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, every);
    for line in &lines {
        assert_eq!(line["hash"], recompute(line), "{line}");
    }
    // ..and the application's chain, apart with the feature, is whole too.
    #[cfg(feature = "organization")]
    {
        let platform = cluster
            .outside(async || Chain::platform().verify().await)
            .await
            .unwrap();
        assert!(platform.is_intact(), "{:?}", platform.problems);
        assert_eq!(platform.checked, 10);
    }
}
