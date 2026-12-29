//! Reading a chain's events back: each filter and order, a page, one event, and the models an
//! event names.

mod common;

use common::*;
use laravel::model::Model;
use laravel::str::Uuid;
use laravel_audit_chain::ImportedEvent;
use laravel_audit_chain::prelude::*;

/// The actions of `events`, in order.
fn actions(events: &[AuditEvent]) -> Vec<&str> {
    events.iter().map(|event| event.action.as_str()).collect()
}

#[tokio::test]
async fn each_filter_and_order_reads_its_events() {
    let cluster = cluster(1).await;
    let (dana, lee, contract, lease) = cluster
        .on(0, async || {
            Ok((
                user("Dana").await,
                user("Lee").await,
                document("Contract").await,
                document("Lease").await,
            ))
        })
        .await
        .unwrap();
    let at = |time: &str| format!("2027-01-04T{time}Z");
    let recorded = [
        (
            "09:00:00",
            audit("document.drafted").by(&dana).on(&contract),
        ),
        (
            "10:00:00",
            audit("document.approved").by(&lee).on(&contract),
        ),
        ("11:00:00", audit("document.approved").by(&dana).on(&lease)),
        (
            "12:00:00",
            audit("document.archived")
                .by_system("scheduler")
                .on(&contract),
        ),
        (
            "13:00:00",
            audit("plugin.enabled").by(&dana).subject("plugin", "aws"),
        ),
    ];
    let mut events = Vec::new();
    for (time, pending) in recorded {
        cluster.travel_to(&at(time));
        events.push(cluster.on(0, async || pending.await).await.unwrap());
    }

    cluster
        .on(0, async || {
            let chain = Chain::current();
            // An import, unchained until a backfill, isn't read...
            chain
                .import([ImportedEvent::new("legacy.imported")
                    .by(&dana)
                    .on(&contract)])
                .await?;
            let all = chain.events().get().await?;
            assert_eq!(all, events);
            let latest = chain.events().latest().get().await?;
            assert_eq!(
                actions(&latest),
                [
                    "plugin.enabled",
                    "document.archived",
                    "document.approved",
                    "document.approved",
                    "document.drafted"
                ]
            );
            assert_eq!(
                actions(&chain.events().latest().oldest().get().await?),
                actions(&all)
            );

            let by_dana = chain.events().by(&dana).get().await?;
            assert_eq!(
                actions(&by_dana),
                ["document.drafted", "document.approved", "plugin.enabled"]
            );
            let by_scheduler = chain.events().by_system("scheduler").get().await?;
            assert_eq!(actions(&by_scheduler), ["document.archived"]);
            let on_contract = chain.events().on(&contract).get().await?;
            assert_eq!(
                actions(&on_contract),
                ["document.drafted", "document.approved", "document.archived"]
            );
            let on_aws = chain.events().subject("plugin", "aws").get().await?;
            assert_eq!(actions(&on_aws), ["plugin.enabled"]);
            let approved = chain.events().action("document.approved").get().await?;
            assert_eq!(approved, events[1..3]);
            let together = chain
                .events()
                .by(&dana)
                .on(&contract)
                .action("document.drafted")
                .get()
                .await?;
            assert_eq!(together, events[..1]);

            // Both ends are in the range...
            let between = chain
                .events()
                .between(at("10:00:00").parse()?, at("12:00:00").parse()?)
                .get()
                .await?;
            assert_eq!(between, events[1..4]);
            let after = chain.events().after_seq(3).get().await?;
            assert_eq!(after, events[3..]);
            let limited = chain.events().latest().limit(2).get().await?;
            assert_eq!(actions(&limited), ["plugin.enabled", "document.archived"]);

            assert_eq!(chain.events().first().await?, Some(events[0].clone()));
            assert_eq!(
                chain.events().latest().first().await?,
                Some(events[4].clone())
            );
            assert_eq!(chain.events().by(&lee).on(&lease).first().await?, None);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn one_event_and_a_page_are_read() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let events = record(5).await?;
            let chain = Chain::current();
            assert_eq!(
                chain.events().find(events[2].id).await?,
                Some(events[2].clone())
            );
            assert_eq!(chain.events().find(Uuid::nil()).await?, None);
            // The filters hold for `find` too...
            assert_eq!(chain.events().after_seq(3).find(events[2].id).await?, None);

            let page = chain.events().latest().paginate(2).await?;
            assert_eq!(page.items(), [events[4].clone(), events[3].clone()]);
            assert_eq!((page.total(), page.last_page()), (5, 3));
            assert!(page.has_more_pages());
            Ok(())
        })
        .await
        .unwrap();
}

/// With the `organization` feature, an organization reads its own chain, and the application's
/// chain is another.
#[cfg(feature = "organization")]
#[tokio::test]
async fn a_chain_reads_its_own_events_alone() {
    let cluster = cluster(1).await;
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    let theirs = cluster
        .outside(async || globex.execute(|| audit("document.signed")).await)
        .await
        .unwrap();
    cluster
        .on(0, async || {
            let ours = audit("document.signed").await?;
            let platform = Chain::platform().record("plugin.enabled").await?;
            assert_eq!(Chain::current().events().get().await?, [ours]);
            assert_eq!(Chain::current().events().find(theirs.id).await?, None);
            assert_eq!(Chain::platform().events().get().await?, [platform]);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn an_event_names_its_actor_and_subject_and_finds_them() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let dana = user("Dana").await;
            let lee = user("Lee").await;
            let contract = document("Contract").await;
            let aws = connector("aws").await;
            let event = audit("document.approved").by(&dana).on(&contract).await?;
            assert!(event.actor_is(&dana));
            assert!(!event.actor_is(&lee));
            assert!(event.subject_is(&contract));
            assert!(!event.subject_is(&aws));

            // A u64 key, a UUID and a string, each read back as the model's own...
            let found = event.find_actor_in(User::query()).await?;
            assert_eq!(found.map(|user| user.id), Some(dana.id));
            let found = event.find_subject_in(Document::query()).await?;
            assert_eq!(found.map(|document| document.id), Some(contract.id));
            let named = audit("connector.added").by(&lee).on(&aws).await?;
            let found = named.find_subject_in(Connector::query()).await?;
            assert_eq!(
                found.map(|connector| connector.slug),
                Some(aws.slug.clone())
            );

            // ..and no model for another kind, the system, a name or one that's gone.
            assert!(event.find_subject_in(Connector::query()).await?.is_none());
            let by_system = audit("document.archived")
                .by_system("scheduler")
                .subject("plugin", "aws")
                .await?;
            assert!(by_system.find_actor_in(User::query()).await?.is_none());
            assert!(
                by_system
                    .find_subject_in(Connector::query())
                    .await?
                    .is_none()
            );
            let gone = connector("gcp").await;
            let removed = audit("connector.removed").on(&gone).await?;
            Connector::query()
                .filter(Connector::slug.eq("gcp"))
                .delete()
                .await?;
            assert!(removed.find_subject_in(Connector::query()).await?.is_none());
            Ok(())
        })
        .await
        .unwrap();
}

/// An ID that the key type can't read, or that the database matched only by its collation, is no
/// model.
#[tokio::test]
async fn a_name_the_model_doesnt_have_finds_none() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let aws = connector("aws").await;
            let not_a_number = audit("user.removed")
                .subject(User::META.morph, "dana")
                .await?;
            assert!(not_a_number.find_subject_in(User::query()).await?.is_none());
            let upper = audit("connector.added").subject("connector", "AWS").await?;
            assert!(!upper.subject_is(&aws));
            assert!(upper.find_subject_in(Connector::query()).await?.is_none());
            Ok(())
        })
        .await
        .unwrap();
}

/// `page` picks the page where there's no request's `page` to read, such as in a server function.
#[tokio::test]
async fn a_page_is_picked_by_number() {
    let cluster = cluster(1).await;
    cluster
        .on(0, async || {
            let events = record(5).await?;
            let chain = Chain::current();
            let latest = || chain.events().latest();

            let first = latest().page(1).paginate(2).await?;
            assert_eq!(first.items(), [events[4].clone(), events[3].clone()]);
            assert_eq!((first.current_page(), first.total()), (1, 5));

            // The last page holds what's left..
            let last = latest().page(3).paginate(2).await?;
            assert_eq!(last.items(), [events[0].clone()]);
            assert_eq!((last.current_page(), last.last_page()), (3, 3));
            assert!(!last.has_more_pages());

            // ..past it there's nothing, and page 0 is the first.
            let past = latest().page(4).paginate(2).await?;
            assert!(past.items().is_empty());
            assert_eq!((past.current_page(), past.total()), (4, 5));
            assert_eq!(latest().page(0).paginate(2).await?.current_page(), 1);

            // Filters hold on every page.
            let filtered = chain.events().after_seq(3).page(2).paginate(1).await?;
            assert_eq!(filtered.items(), [events[4].clone()]);
            assert_eq!(filtered.total(), 2);
            Ok(())
        })
        .await
        .unwrap();
}
