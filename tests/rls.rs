//! laravel-organization's row-level security on the package's tables in a shared database, as an
//! application's role that isn't a superuser and has no BYPASSRLS on PostgreSQL: the chains work
//! through the policies, which keep each organization to its own chain's rows, and refuse a query
//! with no organization set. Elsewhere `enable_row_level_security` does nothing, and the chains
//! work all the same.

#![cfg(feature = "organization")]

mod common;

use common::*;
use laravel::db;
use laravel::storage;
use laravel::testing::prelude::*;
use laravel_audit_chain::ImportedEvent;
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::sinks::{self, FakeSink, Reconciliation};
use laravel_organization::{OrganizationServiceProvider, rls};

laravel::db::migrations!(fn rls_migrations = "tests/rls-migrations");

/// One server, with row-level security on the package's tables, shipping to `sink`.
async fn secured(sink: &FakeSink) -> Cluster {
    cluster_with(1, |url| {
        base(url)
            .with_migrations(rls_migrations())
            .with_providers(|providers| {
                providers.add(OrganizationServiceProvider::<User>::new().row_level_security());
                providers.add(AuditChainServiceProvider::new().sink(sink.clone()));
            })
    })
    .await
}

/// Whether each of the chain's sinks holds what it was shipped.
async fn in_sync(chain: Chain) -> laravel::Result<bool> {
    Ok(chain
        .reconcile()
        .await?
        .iter()
        .all(Reconciliation::is_in_sync))
}

/// The rows of `audit_chain_events` the current statement reaches.
async fn rows() -> laravel::Result<u64> {
    db::table("audit_chain_events").count().await
}

#[tokio::test]
async fn row_level_security_keeps_each_organization_to_its_own_chain() {
    let postgres = driver() == "postgres";
    let sink = sinks::fake();
    let cluster = secured(&sink).await;
    let acme = cluster.organization.clone();
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    if postgres {
        let bypasses: Option<bool> = cluster
            .outside(async || {
                db::query!(
                    "select rolsuper or rolbypassrls from pg_roles where rolname = current_user"
                )
                .scalar()
                .await
            })
            .await
            .unwrap();
        assert_eq!(
            bypasses,
            Some(false),
            "connect as a role row-level security holds"
        );
    }
    // A later migration may run it again, over the policies and the function there...
    cluster
        .outside(async || {
            db::transaction(async |tx| laravel_audit_chain::enable_row_level_security(tx).await)
                .await
        })
        .await
        .unwrap();

    cluster
        .on(0, async || {
            record(2).await?;
            Chain::current()
                .import([ImportedEvent::new("legacy.imported")])
                .await?;
            assert_eq!(Chain::current().backfill().await?, 1);
            Chain::platform().record("organization.suspended").await?;
            assert_eq!(Chain::current().events().get().await?.len(), 4);
            assert!(Chain::current().verify().await?.is_intact());
            // The cursors are written through the policies, Acme's here and the application's
            // past them...
            assert_eq!(Chain::current().ship().await?[0].seq, 4);
            assert_eq!(Chain::platform().ship().await?[0].seq, 1);
            assert!(in_sync(Chain::current()).await? && in_sync(Chain::platform()).await?);
            Ok(())
        })
        .await
        .unwrap();
    cluster
        .outside(async || {
            globex.execute(|| record(1)).await?;
            assert_eq!(acme.execute(rows).await?, if postgres { 4 } else { 6 });
            assert_eq!(globex.execute(rows).await?, if postgres { 1 } else { 6 });
            assert_eq!(rls::bypass(rows).await?, 6);
            if postgres {
                let refused = rows().await.expect_err("no organization set");
                assert!(
                    refused
                        .to_string()
                        .contains("No organization is set for row-level security"),
                    "{refused}"
                );
                // A row of another organization's chain is refused from inside Acme...
                let theirs = acme
                    .execute(|| {
                        sql(format!(
                            "insert into audit_chain_events (id, organization_id, action, created_at) values ('{}', {}, 'x', '2027-01-04 09:00:00')",
                            laravel::str::uuid7(),
                            globex.id
                        ))
                    })
                    .await
                    .expect_err("another organization's row");
                assert!(format!("{theirs:#}").contains("row-level security"), "{theirs:#}");
            }
            Ok(())
        })
        .await
        .unwrap();

    cluster
        .app()
        .command("audit:verify")
        .await
        .assert_successful()
        .assert_error_output_contains("[application] intact: 1 event verified.")
        .assert_error_output_contains("[Acme (`acme`)] intact: 4 events verified.")
        .assert_error_output_contains("[Globex (`globex`)] intact: 1 event verified.");
    // ..and by the commands, each chain's in its organization.
    cluster
        .app()
        .command("audit:ship")
        .await
        .assert_successful()
        .assert_error_output_contains("[Globex (`globex`)] fake: 1 shipped, up to seq 1.");
    cluster
        .app()
        .command("audit:reconcile")
        .await
        .assert_successful();
    assert_eq!(sink.events().len(), 6);
    let cursors = || rls::bypass(|| db::table("audit_chain_cursors").count());
    assert_eq!(cluster.outside(async || cursors().await).await.unwrap(), 3);

    // The purge reaches the chain past the policies, and the application's chain records it.
    cluster
        .outside(async || {
            let _disk = storage::fake("local")?;
            acme.clone().purge().await?;
            assert_eq!(rls::bypass(rows).await?, 3);
            assert_eq!(cursors().await?, 2);
            let purged = Chain::platform().events().latest().first().await?.unwrap();
            assert_eq!(purged.action, "audit.chain_purged");
            assert!(purged.subject_is(&acme));
            assert!(Chain::platform().verify().await?.is_intact());
            Ok(())
        })
        .await
        .unwrap();
}

/// A download is read once the handler has returned, past the request's transaction, which the
/// policies hold its queries to: it's refused before anything is sent or recorded, rather than
/// break part way with a record of rows that weren't sent.
#[tokio::test]
async fn a_download_under_row_level_security_is_refused_before_it_starts() {
    let postgres = driver() == "postgres";
    let cluster = secured(&sinks::fake()).await;
    cluster
        .on(0, async || {
            record(2).await?;
            for chain in [Chain::current(), Chain::platform()] {
                let download = chain.export().download("audit.csv").await;
                if postgres {
                    let refused = download.expect_err("refused under row-level security");
                    assert_eq!(
                        Error::from_laravel(&refused),
                        Some(&Error::DownloadUnderRowLevelSecurity)
                    );
                } else {
                    let _download = download?;
                }
            }
            let exported = Chain::current()
                .events()
                .action("audit.exported")
                .get()
                .await?;
            assert_eq!(exported.len(), usize::from(!postgres));
            Ok(())
        })
        .await
        .unwrap();
}
