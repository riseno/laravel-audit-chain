//! Named actors: a person recorded by type and name, with an ID where there is one, in a chain
//! that 0.1.0 started.

mod common;

use common::*;
use laravel_audit_chain::ImportedEvent;
use laravel_audit_chain::prelude::*;
use serde_json::{Value, json};

/// The application's first two events as laravel-audit-chain 0.1.0 wrote them: their IDs and
/// hashes are its own, copied from a run of it.
const WRITTEN_BY_0_1_0: [&str; 3] = [
    "insert into audit_chain_events (id, organization_id, seq, action, actor_type, actor_id, subject_type, subject_id, details, prev_hash, hash, created_at) values ('01a2b4dc-3eab-7b21-8161-8c89c07b818a', 0, 1, 'member.invited', 'system', 'ops@cli', 'member', '42', '{\"role\":\"admin\"}', '0000000000000000000000000000000000000000000000000000000000000000', 'bfc46c76b4214e11396f361dee235413be53fb57338fa1257298220fc359ccda', '2027-01-04 09:00:00')",
    "insert into audit_chain_events (id, organization_id, seq, action, from_state, to_state, prev_hash, hash, created_at) values ('01a2b4dc-3eab-7574-8a0f-4fde80f19e1a', 0, 2, 'request.approved', 'pending', 'approved', 'bfc46c76b4214e11396f361dee235413be53fb57338fa1257298220fc359ccda', '4470a96fb37c78179f804fe7d3378cd64dd7c49f2527c376887d2b06aca7fdeb', '2027-01-04 09:00:00')",
    "insert into audit_chain_heads (organization_id, seq, hash, updated_at) values (0, 2, '4470a96fb37c78179f804fe7d3378cd64dd7c49f2527c376887d2b06aca7fdeb', '2027-01-04 09:00:00')",
];

#[tokio::test]
async fn a_chain_from_0_1_0_still_verifies_and_takes_a_named_actor() {
    let cluster = cluster(1).await;
    cluster
        .outside(async || {
            for statement in WRITTEN_BY_0_1_0 {
                sql(statement).await?;
            }
            let chain = Chain::platform();
            let report = chain.verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            assert_eq!(report.checked, 2);

            chain
                .record("request.approved")
                .by_actor(Actor::new("operator", "Sam"))
                .await?;
            let report = chain.verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);
            assert_eq!(report.checked, 3);

            // An old event's JSON has no new key, so an export of it still hashes as it did.
            let events = chain.events().get().await?;
            for event in &events {
                let line = serde_json::to_value(event)?;
                assert_eq!(Some(recompute(&line).as_str()), event.hash.as_deref());
                assert_eq!(line.get("actor_name").is_some(), event.seq == Some(3));
            }
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_named_actor_is_recorded_read_exported_and_hashed() {
    let cluster = cluster(1).await;
    let disk = cluster
        .app()
        .scope(async || laravel::storage::fake("local"))
        .await
        .unwrap();
    cluster
        .on(0, async || {
            let dana = user("Dana").await;
            let member = Actor::new("user", "Dana").id(dana.id);
            let sam = Actor::new("operator", "Sam");

            let approved = audit("request.approved").by_actor(member.clone()).await?;
            assert_eq!(approved.actor_type.as_deref(), Some("user"));
            assert_eq!(approved.actor_id, Some(dana.id.to_string()));
            assert_eq!(approved.actor_name.as_deref(), Some("Dana"));
            // With the model's morph name and key, it's the same actor as the model.
            assert!(approved.actor_is(&dana));

            let denied = audit("request.denied").by_actor(sam.clone()).await?;
            assert_eq!(denied.actor_type.as_deref(), Some("operator"));
            assert_eq!(denied.actor_id, None);
            assert_eq!(denied.actor_name.as_deref(), Some("Sam"));

            // Another way of naming the actor replaces the whole of it.
            let replaced = audit("request.expired")
                .by_actor(sam.clone())
                .by_system("scheduler")
                .await?;
            assert_eq!(replaced.actor_name, None);
            assert_eq!(replaced.actor_type.as_deref(), Some("system"));

            Chain::current()
                .import([ImportedEvent::new("legacy.approved").by_actor(sam.clone())])
                .await?;
            Chain::current().backfill().await?;

            let events = Chain::current().events();
            let by_member = events.clone().by_actor(member).get().await?;
            assert_eq!(by_member, [approved]);
            let by_sam = events.by_actor(sam.clone()).get().await?;
            assert_eq!(by_sam.len(), 2);
            assert_eq!(by_sam[1].action, "legacy.approved");

            Chain::current()
                .export()
                .by_actor(sam)
                .json()
                .store("audit.jsonl")
                .await?;
            Chain::current().export().store("audit.csv").await?;
            let report = Chain::current().verify().await?;
            assert!(report.is_intact(), "{:?}", report.problems);

            let file = String::from_utf8(disk.get("audit.jsonl").await?.to_vec())?;
            let first: Value = serde_json::from_str(file.lines().next().unwrap())?;
            assert_eq!(first["actor_type"], "user");
            assert_eq!(first["actor_name"], "Dana");
            assert_eq!(first["hash"], json!(recompute(&first)));
            let csv = String::from_utf8(disk.get("audit.csv").await?.to_vec())?;
            assert!(csv.lines().next().unwrap().ends_with(",hash,actor_name"));
            assert!(csv.contains(",operator,,"));
            // The export of the export's own record names who made it.
            assert!(csv.lines().any(|line| line.contains("audit.exported,operator,")
                && line.ends_with(",Sam")));

            // A changed name is a changed event.
            drop_triggers().await?;
            sql("update audit_chain_events set actor_name = 'Lee' where seq = 2").await?;
            let report = Chain::current().verify().await?;
            assert!(!report.is_intact());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_actor_name_is_validated_as_the_other_fields_are() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            for name in ["x".repeat(256), "Sam\0".to_owned()] {
                let error = audit("request.approved")
                    .by_actor(Actor::new("operator", name))
                    .await
                    .unwrap_err();
                assert!(
                    matches!(
                        Error::from_laravel(&error),
                        Some(Error::InvalidEvent { .. })
                    ),
                    "{error}"
                );
            }
            assert_eq!(Chain::current().head().await?, None);
            Ok(())
        })
        .await
        .unwrap();
}
