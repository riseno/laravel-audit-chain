//! Importing another log's events, unchained, and the backfill that chains them after the head:
//! in time order, once, under the head's lock while live appends go on.

mod common;

use common::*;
use laravel::str::Uuid;
use laravel::testing::prelude::*;
use laravel_audit_chain::ImportedEvent;
use laravel_audit_chain::prelude::*;
use serde_json::json;

fn legacy(action: &str, at: &str) -> ImportedEvent {
    ImportedEvent::new(action)
        .at(at.parse().expect("an instant"))
        .by_system("legacy")
}

#[tokio::test]
async fn imported_events_keep_their_times_and_ids_and_are_chained_after_the_head_in_time_order() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let live = record(2).await?;
            let chain = Chain::current();
            let id = laravel::str::uuid7();
            let imported = chain
                .import([
                    legacy("role.changed", "2026-06-02T08:00:00.75Z")
                        .subject("member", "42")
                        .from("member")
                        .to("admin")
                        .with(json!({ "legacy_id": 2 })),
                    legacy("member.invited", "2026-06-01T12:00:00Z").id(id),
                ])
                .await?;
            assert_eq!(imported, 2);
            // Unchained, so neither read nor a problem...
            let report = chain.verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            assert_eq!((report.checked, report.unchained), (2, 2));
            assert_eq!(chain.events().get().await?, live);

            assert_eq!(chain.backfill().await?, 2);
            let events = chain.events().get().await?;
            let places: Vec<(Option<i64>, &str)> = events
                .iter()
                .map(|event| (event.seq, event.action.as_str()))
                .collect();
            assert_eq!(
                places,
                [
                    (Some(1), "document.signed"),
                    (Some(2), "document.signed"),
                    (Some(3), "member.invited"),
                    (Some(4), "role.changed"),
                    (Some(5), "audit.backfilled"),
                ]
            );
            // ..the batch followed by its record, which says which events were imported...
            assert_eq!(events[4].actor_id.as_deref(), Some("backfill"));
            assert_eq!(events[4].details, Some(json!({ "from": 3, "to": 4 })));
            assert_eq!(events[2].id, id);
            assert_eq!(events[2].created_at.to_string(), "2026-06-01T12:00:00Z");
            assert_eq!(events[2].prev_hash, live[1].hash);
            assert_eq!(events[3].created_at.to_string(), "2026-06-02T08:00:00Z");
            assert_eq!(
                (
                    events[3].subject_id.as_deref(),
                    events[3].to_state.as_deref()
                ),
                (Some("42"), Some("admin"))
            );
            assert_eq!(events[3].details, Some(json!({ "legacy_id": 2 })));
            let head = chain.head().await?.unwrap();
            assert_eq!(
                (head.seq, head.hash, head.last_event_id),
                (5, events[4].hash.clone().unwrap(), Some(events[4].id))
            );
            let report = chain.verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            assert_eq!((report.checked, report.unchained), (5, 0));

            // ..and a second run has nothing to chain, and a live event goes after them.
            assert_eq!(chain.backfill().await?, 0);
            assert_eq!(audit("document.signed").await?.seq, Some(6));
            Ok(())
        })
        .await
        .unwrap();
}

/// New UUIDv7s don't sort within a millisecond, nor do another log's IDs, so neither orders events
/// of one second: the order they were imported in does, across imports too.
#[tokio::test]
async fn events_of_the_same_second_are_chained_in_the_order_given() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let at = "2026-06-01T12:00:00Z";
            let chain = Chain::current();
            chain
                .import((0..50).map(|n| legacy("step", at).with(json!({ "n": n }))))
                .await?;
            let later: Uuid = "01890a5d-ac96-774b-bcce-b302099a8058".parse()?;
            let earlier: Uuid = "01890a5d-ac96-774b-bcce-b302099a8057".parse()?;
            chain
                .import([
                    legacy("step", at).id(later).with(json!({ "n": 50 })),
                    legacy("step", at).id(earlier).with(json!({ "n": 51 })),
                ])
                .await?;
            chain
                .import([legacy("step", at).with(json!({ "n": 52 }))])
                .await?;
            chain.backfill().await?;
            let order: Vec<serde_json::Value> = chain
                .events()
                .action("step")
                .get()
                .await?
                .into_iter()
                .filter_map(|event| event.details.map(|details| details["n"].clone()))
                .collect();
            assert_eq!(order, (0..53).map(|n| json!(n)).collect::<Vec<_>>());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_import_with_an_event_that_cant_be_recorded_imports_none() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let chain = Chain::current();
            let id = laravel::str::uuid7();
            chain.import([legacy("member.invited", NOW).id(id)]).await?;
            let refused = [
                vec![
                    legacy("role.changed", NOW),
                    legacy("role.changed", NOW).with(json!({ "id": u64::MAX })),
                ],
                vec![legacy("role.changed", NOW), legacy("", NOW)],
            ];
            for events in refused {
                assert!(chain.import(events).await.is_err());
            }
            assert_eq!(chain.verify().await?.unchained, 1);
            Ok(())
        })
        .await
        .unwrap();
}

/// A retried import, or one that names an ID twice, is refused as the package's error, which
/// names the ID, rather than as the database's.
#[tokio::test]
async fn an_import_with_a_taken_id_is_refused_naming_it() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let chain = Chain::current();
            let id = laravel::str::uuid7();
            chain.import([legacy("member.invited", NOW).id(id)]).await?;
            chain.backfill().await?;
            let other = laravel::str::uuid7();
            let refused = [
                vec![
                    legacy("role.changed", NOW),
                    legacy("member.invited", NOW).id(id),
                ],
                vec![
                    legacy("role.changed", NOW).id(other),
                    legacy("role.changed", NOW).id(other),
                ],
            ];
            for (events, taken) in refused.into_iter().zip([id, other]) {
                let error = chain.import(events).await.unwrap_err();
                assert_eq!(
                    Error::from_laravel(&error),
                    Some(&Error::IdTaken { id: taken })
                );
                assert_eq!(error.status(), 409);
            }
            let report = chain.verify().await?;
            assert_eq!((report.checked, report.unchained), (2, 0));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_backfill_chains_batch_after_batch() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let chain = Chain::current();
            chain
                .import((0..501).map(|i| legacy("legacy.event", NOW).with(json!({ "i": i }))))
                .await?;
            assert_eq!(chain.backfill().await?, 501);
            let report = chain.verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            // Each batch with its record...
            assert_eq!((report.checked, report.unchained), (503, 0));
            let records = chain.events().action("audit.backfilled").get().await?;
            let ranges: Vec<_> = records
                .into_iter()
                .filter_map(|record| record.details)
                .collect();
            assert_eq!(
                ranges,
                [
                    json!({ "from": 1, "to": 500 }),
                    json!({ "from": 502, "to": 502 })
                ]
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_chain_with_nothing_imported_is_left_as_it_is() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            assert_eq!(Chain::current().backfill().await?, 0);
            assert_eq!(Chain::current().head().await?, None);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_chain_whose_head_is_gone_takes_no_backfill() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            record(2).await?;
            Chain::current()
                .import([legacy("role.changed", NOW)])
                .await?;
            drop_triggers().await?;
            sql(format!(
                "delete from audit_chain_heads where organization_id = {}",
                chain_id()
            ))
            .await?;
            let error = Chain::current().backfill().await.unwrap_err();
            assert_eq!(
                Error::from_laravel(&error),
                Some(&Error::HeadMissing {
                    organization_id: chain_id()
                })
            );
            assert_eq!(Chain::current().verify().await?.unchained, 1);
            Ok(())
        })
        .await
        .unwrap();
}

/// Three servers append and backfill one chain at once: every live and imported event takes one
/// place, with no gap or fork, and the one batch its record.
#[tokio::test]
async fn backfills_and_live_appends_on_three_servers_take_turns() {
    let cluster = cluster(3).await;
    cluster
        .on(0, async || {
            Chain::current()
                .import((0..90).map(|i| legacy("legacy.event", NOW).with(json!({ "i": i }))))
                .await
        })
        .await
        .unwrap();
    let results = cluster
        .race(36, |i| {
            Box::pin(async move {
                if i % 4 == 0 {
                    Chain::current().backfill().await
                } else {
                    audit("document.signed").await.map(|_| 0)
                }
            })
        })
        .await;
    let backfilled: u64 = results.into_iter().map(Result::unwrap).sum();
    assert_eq!(backfilled, 90);
    cluster
        .on(1, async || {
            let report = Chain::current().verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            assert_eq!((report.checked, report.unchained), (118, 0));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn audit_backfill_chains_each_chains_imports() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            Chain::current()
                .import([legacy("a", NOW), legacy("b", NOW)])
                .await
        })
        .await
        .unwrap();
    let chain = if cfg!(feature = "organization") {
        "[Acme (`acme`)]"
    } else {
        "[application]"
    };
    cluster
        .app()
        .command("audit:backfill")
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("{chain} 2 imported events chained."));
    cluster
        .app()
        .command("audit:verify")
        .await
        .assert_successful()
        .assert_error_output_contains(&format!("{chain} intact: 3 events verified."));
    cluster
        .on(0, async || {
            record(1).await?;
            Chain::current().import([legacy("c", NOW)]).await?;
            drop_triggers().await?;
            sql(format!(
                "delete from audit_chain_heads where organization_id = {}",
                chain_id()
            ))
            .await
        })
        .await
        .unwrap();
    cluster
        .app()
        .command("audit:backfill")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains(&format!("{chain} couldn't be backfilled"));
}
