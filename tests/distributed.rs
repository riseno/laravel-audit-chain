//! Appends on many servers at once: one chain, every place taken once, no fork.

mod common;

use common::*;
use laravel_audit_chain::prelude::*;
use serde_json::json;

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
