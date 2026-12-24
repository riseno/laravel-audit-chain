//! What the database refuses, whatever code runs the statement: a chained event changed or
//! deleted, a head set back or deleted. Only a chain being purged loses its rows.

mod common;

use common::*;
use laravel_audit_chain::prelude::*;

/// Runs `statement` and returns the database's refusal, which names the package.
async fn refused(statement: String) -> String {
    let error = sql(statement).await.expect_err("the database refuses it");
    let message = format!("{error:#}");
    assert!(message.contains("audit_chain"), "{message}");
    message
}

#[tokio::test]
async fn a_chained_event_is_never_changed_or_deleted() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            record(3).await?;
            let chain = chain_id();
            refused(format!("update audit_chain_events set action = 'x' where organization_id = {chain} and seq = 2")).await;
            refused(format!("update audit_chain_events set details = null where organization_id = {chain}")).await;
            refused(format!("delete from audit_chain_events where organization_id = {chain} and seq = 3")).await;
            refused(format!("delete from audit_chain_events where organization_id = {chain}")).await;
            assert!(Chain::current().verify().await?.is_intact());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_head_only_moves_forward() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let events = record(3).await?;
            let chain = chain_id();
            let second = events[1].hash.clone().unwrap();
            refused(format!("update audit_chain_heads set seq = 2, hash = '{second}' where organization_id = {chain}")).await;
            refused(format!("update audit_chain_heads set hash = '{second}' where organization_id = {chain}")).await;
            refused(format!("delete from audit_chain_heads where organization_id = {chain}")).await;
            assert_eq!(Chain::current().head().await?.unwrap().seq, 3);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_imported_event_is_chained_once() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let chain = chain_id();
            let id = laravel::str::uuid7();
            sql(format!(
                "insert into audit_chain_events (id, organization_id, action, created_at) values ('{id}', {chain}, 'legacy.imported', '2026-06-01 12:00:00')"
            ))
            .await?;
            // Stamping it, as a backfill does, is the one change an event takes...
            let hash = "b".repeat(64);
            sql(format!(
                "update audit_chain_events set seq = 1, prev_hash = '{}', hash = '{hash}' where id = '{id}'",
                "0".repeat(64)
            ))
            .await?;
            refused(format!("update audit_chain_events set hash = '{}' where id = '{id}'", "c".repeat(64))).await;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_chain_being_purged_loses_its_rows_and_no_other_does() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            record(2).await?;
            Chain::platform().record("plugin.enabled").await?;
            let chain = chain_id();
            let other = if chain == 0 { 1 } else { 0 };
            // In one transaction, as the purge will be...
            sql(format!(
                "insert into audit_chain_purges (organization_id, created_at) values ({other}, '2027-01-04 09:00:00')"
            ))
            .await?;
            refused(format!("delete from audit_chain_events where organization_id = {chain}")).await;
            sql(format!("delete from audit_chain_purges where organization_id = {other}")).await?;
            sql(format!(
                "insert into audit_chain_purges (organization_id, created_at) values ({chain}, '2027-01-04 09:00:00')"
            ))
            .await?;
            sql(format!("delete from audit_chain_events where organization_id = {chain}")).await?;
            sql(format!("delete from audit_chain_heads where organization_id = {chain}")).await?;
            sql(format!("delete from audit_chain_purges where organization_id = {chain}")).await?;
            assert_eq!(Chain::current().head().await?, None);
            Ok(())
        })
        .await
        .unwrap();
}
