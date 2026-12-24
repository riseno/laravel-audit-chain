//! The `organization` feature: a chain for each organization and one for the application, the
//! current one failing closed outside an organization.

#![cfg(feature = "organization")]

mod common;

use common::*;
use laravel::testing::prelude::*;
use laravel_audit_chain::prelude::*;

#[tokio::test]
async fn the_current_chain_fails_closed_outside_an_organization() {
    let cluster = cluster(1).await;
    let error = cluster
        .outside(async || audit("document.signed").await)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<laravel_organization::Error>(),
            Some(laravel_organization::Error::NoCurrentOrganization)
        ),
        "{error}"
    );
    // The application's chain needs none...
    let event = cluster
        .outside(async || Chain::platform().record("plugin.enabled").await)
        .await
        .unwrap();
    assert_eq!((event.organization_id, event.seq), (0, Some(1)));
}

#[tokio::test]
async fn each_organization_has_its_chain_beside_the_applications() {
    let cluster = cluster(1).await;
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    cluster
        .on(0, async || {
            let acme = audit("document.signed").await?;
            assert_eq!(
                (acme.organization_id, acme.seq),
                (cluster.organization.id, Some(1))
            );
            // From inside Acme, the application's chain is still its own...
            let platform = Chain::platform().record("organization.suspended").await?;
            assert_eq!((platform.organization_id, platform.seq), (0, Some(1)));
            assert_eq!(Chain::current().head().await?.unwrap().seq, 1);
            Ok(())
        })
        .await
        .unwrap();
    let in_globex = cluster
        .outside(async || globex.execute(|| audit("document.signed")).await)
        .await
        .unwrap();
    assert_eq!(
        (in_globex.organization_id, in_globex.seq),
        (globex.id, Some(1))
    );
}

#[tokio::test]
async fn audit_verify_runs_on_the_chains_it_is_told() {
    let cluster = cluster(1).await;
    let globex = cluster
        .outside(async || Ok(organization("Globex").await))
        .await
        .unwrap();
    cluster.on(0, async || record(2).await).await.unwrap();
    cluster
        .outside(async || globex.execute(|| record(3)).await)
        .await
        .unwrap();
    let app = cluster.app();
    app.command("audit:verify")
        .await
        .assert_successful()
        .assert_error_output_contains("[application] intact: 0 events verified.")
        .assert_error_output_contains("[Acme (`acme`)] intact: 2 events verified.")
        .assert_error_output_contains("[Globex (`globex`)] intact: 3 events verified.");
    app.command("audit:verify --organization globex")
        .await
        .assert_successful()
        .assert_error_output_contains("[Globex (`globex`)] intact")
        .assert_error_output_missing("[Acme")
        .assert_error_output_missing("[application]");
    app.command(&format!("audit:verify --organization {}", globex.id))
        .await
        .assert_successful()
        .assert_error_output_contains("[Globex (`globex`)] intact");
    app.command("audit:verify --platform")
        .await
        .assert_successful()
        .assert_error_output_contains("[application] intact")
        .assert_error_output_missing("[Acme");
    app.command("audit:verify --organization initech")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("no organization has the slug or ID `initech`");
}
