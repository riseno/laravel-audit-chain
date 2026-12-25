//! Recording events, reading them back through the database, and verifying the chain, with every
//! kind of tampering a database owner could try once the triggers are dropped.

mod common;

use common::*;
use laravel::db;
use laravel::testing::prelude::*;
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::{Head, Problem};
use serde_json::json;

/// How many rows the current chain has in the database.
async fn rows() -> laravel::Result<i64> {
    let chain = chain_id();
    let rows =
        db::query!("select count(*) as n from audit_chain_events where organization_id = {chain}")
            .select()
            .await?;
    rows[0].try_get("n")
}

#[tokio::test]
async fn records_an_event_with_its_place_and_hash() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let dana = user("Dana").await;
            let contract = document("Contract").await;
            let event = audit("document.approved")
                .by(&dana)
                .on(&contract)
                .from("pending")
                .to("approved")
                .with(json!({ "reason": "on call" }))
                .await?;
            assert_eq!(event.organization_id, chain_id());
            assert_eq!(event.seq, Some(1));
            assert_eq!(event.action, "document.approved");
            assert_eq!(event.actor_type.as_deref(), Some("user"));
            assert_eq!(event.actor_id, Some(dana.id.to_string()));
            assert_eq!(event.subject_type.as_deref(), Some("document"));
            assert_eq!(event.subject_id, Some(contract.id.to_string()));
            assert_eq!(
                (event.from_state.as_deref(), event.to_state.as_deref()),
                (Some("pending"), Some("approved"))
            );
            assert_eq!(event.details, Some(json!({ "reason": "on call" })));
            assert_eq!(event.prev_hash.as_deref(), Some("0".repeat(64).as_str()));
            assert_eq!(event.created_at.to_string(), NOW);

            let second = audit("document.signed").by(&dana).on(&contract).await?;
            assert_eq!(second.seq, Some(2));
            assert_eq!(second.prev_hash, event.hash);

            let head: Head = Chain::current().head().await?.expect("a head");
            assert_eq!(
                (head.seq, Some(head.hash), head.last_event_id),
                (2, second.hash, Some(second.id))
            );
            assert!(Chain::current().verify().await?.is_intact());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn keeps_the_time_to_the_second() {
    let cluster = cluster(1).await;
    cluster.travel_to("2027-01-04T09:00:00.999999Z");
    let event = cluster
        .on(0, async || audit("document.signed").await)
        .await
        .unwrap();
    assert_eq!(event.created_at.to_string(), NOW);
}

#[tokio::test]
async fn details_hash_the_same_after_the_round_trip_through_each_database() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let details = [
                json!({ "name": "José 🎉", "quote": "\"a\" \\ b\n\t", "empty": "", "emoji": "\u{1F600}" }),
                json!({ "nested": { "z": [1, 2, { "y": null, "x": true }], "a": { "b": { "c": false } } } }),
                json!({ "floats": [0.1, 1.5, -2.25, 1e300, 5e-324, 123456789.123], "whole": 3.0, "zero": -0.0 }),
                json!({ "ints": [0, -1, 9_007_199_254_740_991_i64, -9_007_199_254_740_991_i64] }),
                json!({}),
                json!([]),
                json!("just a string"),
                json!(null),
            ];
            for detail in details {
                audit("document.signed").with(detail).await?;
            }
            let report = Chain::current().verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            assert_eq!(report.checked, 8);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn any_model_or_a_name_is_an_actor_or_a_subject() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let dana = user("Dana").await;
            let contract = document("Contract").await;
            let aws = connector("aws").await;
            let by_user = audit("connector.added").by(&dana).on(&aws).await?;
            assert_eq!(
                (
                    by_user.subject_type.as_deref(),
                    by_user.subject_id.as_deref()
                ),
                (Some("connector"), Some("aws"))
            );
            let by_system = audit("document.archived")
                .by_system("scheduler")
                .on(&contract)
                .await?;
            assert_eq!(
                (
                    by_system.actor_type.as_deref(),
                    by_system.actor_id.as_deref()
                ),
                (Some("system"), Some("scheduler"))
            );
            let named = audit("plugin.enabled")
                .subject("plugin", "aws-identity-center")
                .await?;
            assert_eq!(
                (named.actor_type, named.subject_id.as_deref()),
                (None, Some("aws-identity-center"))
            );
            assert!(Chain::current().verify().await?.is_intact());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_event_that_cant_be_hashed_exactly_is_refused_with_nothing_recorded() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let refused = [
                audit(""),
                audit("a".repeat(101)),
                audit("document.signed").subject("document", "x".repeat(256)),
                audit("document.signed").to("signed\0"),
                audit("document.signed").with(json!({ "id": 9_007_199_254_740_992_u64 })),
                audit("document.signed").with(json!({ "note": "a\u{0}b" })),
            ];
            // Each with what to do about it...
            let fixes = [
                "name what was done",
                "shorten it to 100",
                "shorten it to 255",
                "leave it out",
                "store it as a string",
                "leave it out",
            ];
            for (pending, fix) in refused.into_iter().zip(fixes) {
                let error = pending.await.unwrap_err();
                let Some(refusal @ Error::InvalidEvent { .. }) = Error::from_laravel(&error) else {
                    panic!("{error}");
                };
                assert!(refusal.hint().contains(fix), "{}", refusal.hint());
            }
            assert_eq!(Chain::current().head().await?, None);
            // A 100-character action and a 255-character ID are the most there is room for.
            audit("a".repeat(100))
                .subject("document", "é".repeat(255))
                .await?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_event_rolls_back_with_the_transaction_it_was_recorded_in() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            record(1).await?;
            let failed: laravel::Result<()> = db::transaction(async |_| {
                audit("document.signed").await?;
                Err(laravel::Error::msg("the change failed"))
            })
            .await;
            assert!(failed.is_err());
            let head = Chain::current().head().await?.unwrap();
            assert_eq!(head.seq, 1);
            let next = audit("document.signed").await?;
            assert_eq!(next.seq, Some(2));
            assert!(Chain::current().verify().await?.is_intact());
            Ok(())
        })
        .await
        .unwrap();
}

/// Records 5 events, drops the triggers, runs the statements `sql_for` makes from the chain's ID
/// and its events, and returns what verify finds, with the events as they were.
async fn tampered(
    sql_for: impl Fn(i64, &[AuditEvent]) -> Vec<String>,
) -> (Vec<Problem>, Vec<AuditEvent>) {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let events = record(5).await?;
            drop_triggers().await?;
            for statement in sql_for(chain_id(), &events) {
                sql(statement).await?;
            }
            Ok((Chain::current().verify().await?.problems, events))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_changed_event_is_altered() {
    let (problems, events) = tampered(|chain, _| {
        vec![format!("update audit_chain_events set action = 'document.voided' where organization_id = {chain} and seq = 3")]
    })
    .await;
    assert_eq!(
        problems,
        [Problem::Altered {
            seq: 3,
            id: events[2].id
        }]
    );
}

#[tokio::test]
async fn a_changed_time_is_altered() {
    let (problems, events) = tampered(|chain, _| {
        vec![format!("update audit_chain_events set created_at = '2027-01-01 00:00:00' where organization_id = {chain} and seq = 2")]
    })
    .await;
    assert_eq!(
        problems,
        [Problem::Altered {
            seq: 2,
            id: events[1].id
        }]
    );
}

#[tokio::test]
async fn a_changed_hash_breaks_the_next_link() {
    let (problems, events) = tampered(|chain, _| {
        vec![format!(
            "update audit_chain_events set hash = '{}' where organization_id = {chain} and seq = 3",
            "a".repeat(64)
        )]
    })
    .await;
    assert_eq!(
        problems,
        [
            Problem::Altered {
                seq: 3,
                id: events[2].id
            },
            Problem::BrokenLink {
                seq: 4,
                id: events[3].id
            },
        ]
    );
}

#[tokio::test]
async fn swapped_events_are_altered() {
    let (problems, events) = tampered(|chain, _| {
        let at = |seq: i64| format!("organization_id = {chain} and seq = {seq}");
        vec![
            format!("update audit_chain_events set seq = 100 where {}", at(2)),
            format!("update audit_chain_events set seq = 2 where {}", at(3)),
            format!("update audit_chain_events set seq = 3 where {}", at(100)),
        ]
    })
    .await;
    assert!(
        problems.contains(&Problem::Altered {
            seq: 2,
            id: events[2].id
        }),
        "{problems:?}"
    );
    assert!(
        problems.contains(&Problem::Altered {
            seq: 3,
            id: events[1].id
        }),
        "{problems:?}"
    );
}

#[tokio::test]
async fn a_deleted_event_leaves_a_gap() {
    let (problems, events) = tampered(|chain, _| {
        vec![format!(
            "delete from audit_chain_events where organization_id = {chain} and seq = 3"
        )]
    })
    .await;
    assert_eq!(
        problems,
        [
            Problem::Missing { from: 3, to: 3 },
            Problem::BrokenLink {
                seq: 4,
                id: events[3].id
            },
        ]
    );
}

#[tokio::test]
async fn a_cut_tail_misses_the_head() {
    let (problems, events) = tampered(|chain, _| {
        vec![format!(
            "delete from audit_chain_events where organization_id = {chain} and seq > 3"
        )]
    })
    .await;
    assert_eq!(
        problems,
        [
            Problem::Missing { from: 4, to: 5 },
            Problem::HeadMismatch {
                seq: 5,
                hash: events[4].hash.clone().unwrap()
            },
        ]
    );
}

#[tokio::test]
async fn a_head_set_back_leaves_events_past_it() {
    let (problems, _) = tampered(|chain, events| {
        vec![format!(
            "update audit_chain_heads set seq = 3, hash = '{}' where organization_id = {chain}",
            events[2].hash.clone().unwrap()
        )]
    })
    .await;
    assert_eq!(problems, [Problem::PastHead { last: 5, head: 3 }]);
}

#[tokio::test]
async fn a_deleted_head_is_missing_and_the_chain_takes_no_more() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            record(3).await?;
            drop_triggers().await?;
            sql(format!(
                "delete from audit_chain_heads where organization_id = {}",
                chain_id()
            ))
            .await?;
            let report = Chain::current().verify().await?;
            assert_eq!(report.problems, [Problem::HeadMissing { events: 3 }]);
            assert_eq!(report.checked, 3);
            // Rather than start the chain over at genesis...
            let error = audit("document.signed").await.unwrap_err();
            assert_eq!(
                Error::from_laravel(&error),
                Some(&Error::HeadMissing {
                    organization_id: chain_id()
                })
            );
            assert_eq!(rows().await?, 3);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn audit_verify_reports_each_chain_and_fails_on_a_broken_one() {
    let cluster = cluster(1).await;
    cluster.on(0, async || record(3).await).await.unwrap();
    cluster
        .app()
        .command("audit:verify")
        .await
        .assert_successful()
        .assert_error_output_contains("intact: 3 events verified.");
    cluster
        .on(0, async || {
            drop_triggers().await?;
            sql(format!(
                "update audit_chain_events set action = 'x' where organization_id = {} and seq = 2",
                chain_id()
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
        .assert_error_output_contains("BROKEN: 1 problem, 3 events walked.")
        .assert_error_output_contains("seq 2 (")
        .assert_error_output_contains("Next: find what changed");
}
