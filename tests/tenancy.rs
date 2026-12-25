//! The `organization` feature with each isolation: a database for each organization, where each
//! chain is in its organization's database and the application's in the central one, and a shared
//! database, where an organization's purge takes its chain with it.

#![cfg(feature = "organization")]

mod common;

use common::*;
use laravel::db;
use laravel::storage;
use laravel::testing::prelude::*;
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::{ImportedEvent, Problem};
use laravel_organization::{DatabasePerOrganization, Organization, OrganizationServiceProvider};

/// One server, with a database for each organization, which has the package's tables.
async fn per_organization() -> Cluster {
    cluster_with(1, |url| {
        base(url).with_providers(|providers| {
            providers.add(OrganizationServiceProvider::<User>::new().isolation(
                DatabasePerOrganization::new().migrations(laravel_audit_chain::migrations()),
            ));
            providers.add(AuditChainServiceProvider::new());
        })
    })
    .await
}

/// The rows of `audit_chain_events` on the current connection.
async fn rows() -> laravel::Result<i64> {
    let rows = db::query!("select count(*) as n from audit_chain_events")
        .select()
        .await?;
    rows[0].try_get("n")
}

#[tokio::test]
async fn each_organizations_chain_is_in_its_database_and_the_applications_in_the_central_one() {
    let cluster = per_organization().await;
    let acme = cluster.organization.clone();
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    cluster
        .on(0, async || {
            record(2).await?;
            Chain::current()
                .import([ImportedEvent::new("legacy.imported").by_system("legacy")])
                .await?;
            // From inside Acme, on the central database...
            Chain::platform().record("organization.suspended").await?;
            assert_eq!(rows().await?, 3);
            assert_eq!(Chain::platform().events().get().await?.len(), 1);
            Ok(())
        })
        .await
        .unwrap();
    cluster
        .outside(async || {
            globex.execute(|| record(1)).await?;
            assert_eq!(globex.execute(rows).await?, 1);
            assert_eq!(
                rows().await?,
                1,
                "the central database has the application's alone"
            );
            Ok(())
        })
        .await
        .unwrap();

    let app = cluster.app();
    app.command("audit:backfill")
        .await
        .assert_successful()
        .assert_error_output_contains("[application] 0 imported events chained.")
        .assert_error_output_contains("[Acme (`acme`)] 1 imported events chained.")
        .assert_error_output_contains("[Globex (`globex`)] 0 imported events chained.");
    app.command("audit:verify")
        .await
        .assert_successful()
        .assert_error_output_contains("[application] intact: 1 events verified.")
        .assert_error_output_contains("[Acme (`acme`)] intact: 4 events verified.")
        .assert_error_output_contains("[Globex (`globex`)] intact: 1 events verified.");
    let acme_head = cluster
        .outside(async || acme.execute(|| Chain::current().head()).await)
        .await
        .unwrap();
    assert_eq!(
        acme_head.map(|head| (head.organization_id, head.seq)),
        Some((acme.id, 4))
    );
    // Their databases go with them, rather than outlive the test...
    cluster
        .outside(async || {
            let _disk = storage::fake("local")?;
            acme.purge().await?;
            globex.purge().await
        })
        .await
        .unwrap();
}

/// With a database each, a purge drops the organization's chain with its database, and leaves
/// the application's as it was.
#[tokio::test]
async fn a_purge_drops_the_chain_with_the_organizations_database() {
    let cluster = per_organization().await;
    let acme = cluster.organization.clone();
    cluster.on(0, async || record(2).await).await.unwrap();
    cluster
        .outside(async || {
            let _disk = storage::fake("local")?;
            Chain::platform()
                .record("organization.trashed")
                .on(&acme)
                .await?;
            acme.clone().purge().await?;
            let events = Chain::platform().events().get().await?;
            assert_eq!(
                events.len(),
                1,
                "nothing to record: the chain went with the database"
            );
            assert!(Chain::platform().verify().await?.is_intact());
            Ok(())
        })
        .await
        .unwrap();
}

/// In a shared database, a purge records the chain's final head in the application's chain, and
/// deletes the chain's rows through the purge marker, which is gone after it.
#[tokio::test]
async fn a_purge_in_a_shared_database_records_the_final_head_and_takes_the_chain() {
    let cluster = cluster(1).await;
    let acme = cluster.organization.clone();
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    let events = cluster
        .on(0, async || {
            let events = record(3).await?;
            Chain::current()
                .import([ImportedEvent::new("legacy.imported")])
                .await?;
            Ok(events)
        })
        .await
        .unwrap();
    cluster
        .outside(async || {
            globex.execute(|| record(1)).await?;
            sql(format!(
                "insert into audit_chain_cursors (sink, organization_id, seq, updated_at) values ('elastic', {}, 2, '2027-01-04 09:00:00')",
                acme.id
            ))
            .await?;
            let _disk = storage::fake("local")?;
            acme.clone().purge().await?;

            let purged = Chain::platform()
                .events()
                .action("audit.chain_purged")
                .first()
                .await?
                .expect("the purge's record");
            assert!(purged.subject_is(&acme));
            assert_eq!(
                purged.details,
                Some(serde_json::json!({
                    "seq": 3,
                    "hash": events[2].hash,
                    "events": 4,
                }))
            );
            for table in ["audit_chain_events", "audit_chain_heads", "audit_chain_cursors"] {
                let left = db::table(table)
                    .filter(db::col("organization_id").eq(acme.id))
                    .count()
                    .await?;
                assert_eq!(left, 0, "{table}");
            }
            assert_eq!(db::table("audit_chain_purges").count().await?, 0);
            assert!(Organization::find(acme.id).await?.is_none());

            // Globex's chain is whole, and the triggers guard it still...
            let report = globex.execute(|| Chain::current().verify()).await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            assert_eq!(report.checked, 1);
            assert!(
                sql(format!(
                    "delete from audit_chain_events where organization_id = {}",
                    globex.id
                ))
                .await
                .is_err()
            );
            let platform = Chain::platform().verify().await?;
            assert_eq!(platform.problems, Vec::<Problem>::new());
            Ok(())
        })
        .await
        .unwrap();
    // ..and the commands no longer see Acme.
    cluster
        .app()
        .command("audit:verify")
        .await
        .assert_successful()
        .assert_error_output_missing("[Acme");
}

/// An organization that never recorded an event leaves nothing to record when it's purged.
#[tokio::test]
async fn a_purge_of_an_organization_with_no_chain_records_nothing() {
    let cluster = cluster(1).await;
    let acme = cluster.organization.clone();
    cluster
        .outside(async || {
            let _disk = storage::fake("local")?;
            acme.purge().await?;
            assert_eq!(Chain::platform().head().await?, None);
            Ok(())
        })
        .await
        .unwrap();
}
