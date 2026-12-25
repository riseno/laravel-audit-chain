//! Shipping chains to sinks from a cursor each, and reconciling what the sinks hold, with the
//! in-memory fake as the sink.

mod common;

use common::*;
use laravel::db;
use laravel::testing::prelude::*;
use laravel_audit_chain::events::SinkOutOfSync;
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::sinks::{self, FakeSink, Reconciliation, Shipped};

/// A cluster of one, shipping to `sinks`.
async fn shipping(sinks: &[&FakeSink]) -> Cluster {
    let mut provider = AuditChainServiceProvider::new();
    for sink in sinks {
        provider = provider.sink((*sink).clone());
    }
    cluster_with(1, |url| application_with(url, provider.clone())).await
}

/// Each sink's name, events stored, cursor and refusal.
fn shipped(shipped: &[Shipped]) -> Vec<(&str, u64, i64, Option<&str>)> {
    shipped
        .iter()
        .map(|it| (it.sink.as_str(), it.stored, it.seq, it.refused.as_deref()))
        .collect()
}

/// Each sink's name, cursor, events held and whether it has the last hash.
fn reconciled(reconciled: &[Reconciliation]) -> Vec<(&str, i64, u64, bool)> {
    reconciled
        .iter()
        .map(|it| (it.sink.as_str(), it.shipped, it.held, it.last_matches))
        .collect()
}

#[tokio::test]
async fn ships_the_chain_to_each_sink_from_its_cursor() {
    let (fake, archive) = (sinks::fake(), sinks::fake().named("archive"));
    let cluster = shipping(&[&fake, &archive]).await;
    let (first, second, events) = cluster
        .on(0, async || {
            let mut events = record(3).await?;
            let first = Chain::current().ship().await?;
            events.extend(record(2).await?);
            let second = Chain::current().ship().await?;
            Ok((first, second, events))
        })
        .await
        .unwrap();
    assert_eq!(
        shipped(&first),
        [("fake", 3, 3, None), ("archive", 3, 3, None)]
    );
    // The second run starts where the first stopped...
    assert_eq!(
        shipped(&second),
        [("fake", 2, 5, None), ("archive", 2, 5, None)]
    );
    // ..so each sink holds the chain once, in seq order, as it is in the database.
    assert_eq!(fake.events(), events);
    assert_eq!(archive.events(), events);
}

#[tokio::test]
async fn a_refused_event_stops_shipping_there_until_the_next_run() {
    let sink = sinks::fake();
    let cluster = shipping(&[&sink]).await;
    let events = cluster.on(0, async || record(5).await).await.unwrap();
    sink.refuse(events[2].id);
    let first = cluster
        .on(0, async || Chain::current().ship().await)
        .await
        .unwrap();
    assert_eq!(
        shipped(&first),
        [("fake", 2, 2, Some("the fake refused it"))]
    );
    // As Elastic does, the sink took the events after it, which the cursor stops short of...
    let seqs = || {
        let mut held: Vec<i64> = sink.events().iter().filter_map(|event| event.seq).collect();
        held.sort_unstable();
        held
    };
    assert_eq!(seqs(), [1, 2, 4, 5]);
    // ..so the next run sends them again, and they count as stored.
    let second = cluster
        .on(0, async || Chain::current().ship().await)
        .await
        .unwrap();
    assert_eq!(shipped(&second), [("fake", 3, 5, None)]);
    assert_eq!(seqs(), [1, 2, 3, 4, 5]);
}

#[tokio::test]
async fn events_shipped_again_count_as_stored_and_are_held_once() {
    let sink = sinks::fake();
    let cluster = shipping(&[&sink]).await;
    let (again, reconciliation) = cluster
        .on(0, async || {
            record(3).await?;
            Chain::current().ship().await?;
            // As a crash after the sink stored the events and before the cursor moved...
            sql("delete from audit_chain_cursors").await?;
            let again = Chain::current().ship().await?;
            Ok((again, Chain::current().reconcile().await?))
        })
        .await
        .unwrap();
    assert_eq!(shipped(&again), [("fake", 3, 3, None)]);
    assert_eq!(sink.events().len(), 3);
    assert_eq!(reconciled(&reconciliation), [("fake", 3, 3, true)]);
    assert!(reconciliation[0].is_in_sync());
}

#[tokio::test]
async fn ships_in_batches_until_the_chain_ends() {
    let sink = sinks::fake();
    let cluster = shipping(&[&sink]).await;
    let first = cluster
        .on(0, async || {
            record(501).await?;
            Chain::current().ship().await
        })
        .await
        .unwrap();
    assert_eq!(shipped(&first), [("fake", 501, 501, None)]);
    assert_eq!(sink.events().last().and_then(|event| event.seq), Some(501));
}

#[tokio::test]
async fn reconcile_finds_a_sink_in_sync_before_and_after_shipping() {
    let sink = sinks::fake();
    let cluster = shipping(&[&sink]).await;
    let (before, after) = cluster
        .on(0, async || {
            record(3).await?;
            let before = Chain::current().reconcile().await?;
            Chain::current().ship().await?;
            Ok((before, Chain::current().reconcile().await?))
        })
        .await
        .unwrap();
    assert_eq!(reconciled(&before), [("fake", 0, 0, true)]);
    assert_eq!(reconciled(&after), [("fake", 3, 3, true)]);
    assert!(before[0].is_in_sync() && after[0].is_in_sync());
    assert_eq!(
        after[0].organization_id,
        cluster.on(0, async || Ok(chain_id())).await.unwrap()
    );
}

#[tokio::test]
async fn reconcile_catches_a_chain_rewritten_after_it_was_shipped() {
    let sink = sinks::fake();
    let cluster = shipping(&[&sink]).await;
    let dispatched = cluster
        .outside(async || Ok(laravel::event::fake()))
        .await
        .unwrap();
    let (chain, found) = cluster
        .on(0, async || {
            record(3).await?;
            Chain::current().ship().await?;
            // A database owner rewrites the last event and its hash, and the head to match...
            drop_triggers().await?;
            let hash = "f".repeat(64);
            sql(format!(
                "update audit_chain_events set action = 'document.voided', hash = '{hash}' where organization_id = {} and seq = 3",
                chain_id()
            ))
            .await?;
            sql(format!(
                "update audit_chain_heads set hash = '{hash}' where organization_id = {}",
                chain_id()
            ))
            .await?;
            Ok((chain_id(), Chain::current().reconcile().await?))
        })
        .await
        .unwrap();
    // ..which the sink's copy of it doesn't match.
    assert_eq!(reconciled(&found), [("fake", 3, 3, false)]);
    assert!(!found[0].is_in_sync());
    cluster
        .app()
        .command("audit:reconcile")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains(
            "fake: OUT OF SYNC: shipped to seq 3, it holds 3 events, and not the chain's hash for seq 3.",
        )
        .assert_error_output_contains("Next: the chain changed after it was shipped");
    dispatched.assert_dispatched_times::<SinkOutOfSync>(1);
    dispatched.assert_dispatched_where::<SinkOutOfSync>(|event| {
        (
            event.organization_id,
            event.sink.as_str(),
            event.shipped,
            event.held,
        ) == (chain, "fake", 3, 3)
    });
}

#[tokio::test]
async fn reconcile_catches_a_sink_holding_more_or_fewer_events_than_shipped() {
    let sink = sinks::fake();
    let cluster = shipping(&[&sink]).await;
    let (ahead, gone) = cluster
        .on(0, async || {
            record(3).await?;
            Chain::current().ship().await?;
            record(2).await?;
            // A cursor moved past what the sink holds...
            let chain = chain_id();
            sql(format!(
                "update audit_chain_cursors set seq = 5 where organization_id = {chain}"
            ))
            .await?;
            let ahead = Chain::current().reconcile().await?;
            // ..and a chain deleted, its cursor and head too, that the sink still holds.
            drop_triggers().await?;
            for table in [
                "audit_chain_events",
                "audit_chain_heads",
                "audit_chain_cursors",
            ] {
                sql(format!(
                    "delete from {table} where organization_id = {chain}"
                ))
                .await?;
            }
            Ok((ahead, Chain::current().reconcile().await?))
        })
        .await
        .unwrap();
    assert_eq!(reconciled(&ahead), [("fake", 5, 3, false)]);
    assert_eq!(reconciled(&gone), [("fake", 0, 3, true)]);
    assert!(!ahead[0].is_in_sync() && !gone[0].is_in_sync());
}

#[tokio::test]
async fn the_commands_report_each_sink_and_exit_1_on_a_refusal() {
    let (fake, archive) = (sinks::fake(), sinks::fake().named("archive"));
    let cluster = shipping(&[&fake, &archive]).await;
    let events = cluster.on(0, async || record(3).await).await.unwrap();
    #[cfg(feature = "organization")]
    let chain = "[Acme (`acme`)]";
    #[cfg(not(feature = "organization"))]
    let chain = "[application]";
    let app = cluster.app();
    app.command("audit:ship --sink=archive")
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("{chain} archive: 3 shipped, up to seq 3."))
        .assert_error_output_missing("fake:");
    fake.refuse(events[1].id);
    app.command("audit:ship")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains(&format!(
            "{chain} fake: 1 shipped, up to seq 1; it refused seq 2: the fake refused it"
        ))
        .assert_error_output_contains(&format!("{chain} archive: 0 shipped, up to seq 3."));
    app.command("audit:ship")
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("{chain} fake: 2 shipped, up to seq 3."));
    app.command("audit:reconcile")
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("{chain} fake: in sync, 3 events to seq 3."))
        .assert_error_output_contains(&format!("{chain} archive: in sync, 3 events to seq 3."));
    app.command("audit:ship --sink=nope")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("No sink is named `nope`");
    app.command("audit:sink-setup --sink=archive")
        .await
        .assert_successful()
        .assert_error_output_contains("archive: set up.");
    assert!(archive.is_set_up() && !fake.is_set_up());
}

#[tokio::test]
async fn without_a_sink_nothing_is_shipped_or_scheduled() {
    let cluster = cluster(1).await;
    let shipped = cluster
        .on(0, async || {
            record(1).await?;
            Chain::current().ship().await
        })
        .await
        .unwrap();
    assert_eq!(shipped, []);
    let app = cluster.app();
    for (command, done) in [
        ("audit:ship", "shipped"),
        ("audit:reconcile", "reconciled"),
        ("audit:sink-setup", "set up"),
    ] {
        app.command(command)
            .await
            .assert_successful()
            .assert_error_output_contains(&format!(
                "No audit sinks are set, so nothing was {done}"
            ));
    }
    app.command("schedule:list")
        .await
        .assert_successful()
        .assert_output_missing("audit:ship")
        .assert_output_missing("audit:reconcile");
    let shipping = shipping(&[&sinks::fake()]).await;
    shipping
        .app()
        .command("schedule:list")
        .await
        .assert_successful()
        .assert_output_contains("audit:ship")
        .assert_output_contains("audit:reconcile");
}

#[cfg(feature = "organization")]
#[tokio::test]
async fn each_chain_has_a_cursor_of_its_own() {
    let sink = sinks::fake();
    let cluster = shipping(&[&sink]).await;
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    cluster.on(0, async || record(2).await).await.unwrap();
    cluster
        .outside(async || {
            globex.execute(|| record(3)).await?;
            Chain::platform().record("plugin.enabled").await
        })
        .await
        .unwrap();
    let app = cluster.app();
    app.command("audit:ship --organization globex")
        .await
        .assert_successful()
        .assert_error_output_contains("[Globex (`globex`)] fake: 3 shipped, up to seq 3.")
        .assert_error_output_missing("[application]")
        .assert_error_output_missing("[Acme");
    app.command("audit:ship")
        .await
        .assert_successful()
        .assert_error_output_contains("[application] fake: 1 shipped, up to seq 1.")
        .assert_error_output_contains("[Acme (`acme`)] fake: 2 shipped, up to seq 2.")
        .assert_error_output_contains("[Globex (`globex`)] fake: 0 shipped, up to seq 3.");
    let held = |chain: i64| {
        sink.events()
            .iter()
            .filter(|event| event.organization_id == chain)
            .count()
    };
    assert_eq!(
        (held(0), held(cluster.organization.id), held(globex.id)),
        (1, 2, 3)
    );
    app.command("audit:reconcile --platform")
        .await
        .assert_successful()
        .assert_error_output_contains("[application] fake: in sync, 1 event to seq 1.")
        .assert_error_output_missing("[Acme");
}

#[tokio::test]
async fn servers_shipping_at_once_share_one_cursor() {
    let sink = sinks::fake();
    let cluster = cluster_with(3, |url| {
        application_with(url, AuditChainServiceProvider::new().sink(sink.clone()))
    })
    .await;
    cluster.on(0, async || record(20).await).await.unwrap();
    let shipped = cluster.race(6, |_| Box::pin(Chain::current().ship())).await;
    for result in shipped {
        result.unwrap();
    }
    let (found, cursors) = cluster
        .on(0, async || {
            let cursors = db::query!("select count(*) as n from audit_chain_cursors")
                .select()
                .await?[0]
                .try_get::<i64>("n")?;
            Ok((Chain::current().reconcile().await?, cursors))
        })
        .await
        .unwrap();
    // Each event held once, and one cursor at the head, however the runs met...
    assert_eq!(reconciled(&found), [("fake", 20, 20, true)]);
    assert_eq!(sink.events().len(), 20);
    assert_eq!(cursors, 1);
}
