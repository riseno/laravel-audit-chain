//! Exporting a chain's events as CSV or JSON Lines, to a disk or as a download.

mod common;

use common::*;
use laravel::http::IntoResponse;
use laravel::storage::{self, FakeDisk};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_audit_chain::prelude::*;
use serde_json::{Value, json};

const HEADER: &str = "id,seq,created_at,action,actor_type,actor_id,subject_type,subject_id,from_state,to_state,details,prev_hash,hash,actor_name";

/// A cluster of one, its `local` disk faked.
async fn exporting() -> (Cluster, FakeDisk) {
    let cluster = cluster(1).await;
    let disk = cluster
        .outside(async || storage::fake("local"))
        .await
        .unwrap();
    (cluster, disk)
}

/// The file at `path` on `disk`.
async fn file(cluster: &Cluster, disk: &FakeDisk, path: &str) -> String {
    cluster
        .outside(async || Ok(String::from_utf8(disk.get(path).await?.to_vec())?))
        .await
        .unwrap()
}

/// Each line of JSON Lines.
fn lines(file: &str) -> Vec<Value> {
    file.lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

fn at(instant: &str) -> Timestamp {
    instant.parse().expect("an instant")
}

#[tokio::test]
async fn stores_csv_with_a_header_and_cells_kept_from_formulas() {
    let (cluster, disk) = exporting().await;
    let (events, rows) = cluster
        .on(0, async || {
            let tricky = audit("document.signed")
                .by_system("=cmd|' /C calc'!A0")
                .subject("document", "a,b")
                .from("draft")
                .to("signed \"final\"")
                .with(json!({ "n": -1 }))
                .await?;
            let plain = audit("document.filed").await?;
            let rows = Chain::current().export().store("exports/audit.csv").await?;
            Ok(([tricky, plain], rows))
        })
        .await
        .unwrap();
    assert_eq!(rows, 2);
    let file = file(&cluster, &disk, "exports/audit.csv").await;
    let [tricky, plain] = &events;
    let hashes = |event: &AuditEvent| {
        format!(
            "{},{}",
            event.prev_hash.as_deref().unwrap(),
            event.hash.as_deref().unwrap()
        )
    };
    assert_eq!(
        file.lines().collect::<Vec<_>>(),
        [
            HEADER.to_owned(),
            format!(
                "{},1,{NOW},document.signed,system,'=cmd|' /C calc'!A0,document,\"a,b\",draft,\"signed \"\"final\"\"\",\"{{\"\"n\"\":-1}}\",{},",
                tricky.id,
                hashes(tricky)
            ),
            format!(
                "{},2,{NOW},document.filed,,,,,,,,{},",
                plain.id,
                hashes(plain)
            ),
        ]
    );
}

#[tokio::test]
async fn json_lines_recompute_to_the_stored_hashes() {
    let (cluster, disk) = exporting().await;
    let events = cluster
        .on(0, async || {
            let mut events = Vec::new();
            for details in [
                json!({ "name": "Zoë 👩‍💻", "quote": "\"\\/\n\t", "nested": [{ "x": null }] }),
                json!({ "big": 1e300, "tiny": 5e-324, "max": 9_007_199_254_740_991_i64 }),
                json!([-1, 0.5, "=1+1"]),
            ] {
                events.push(
                    audit("document.signed")
                        .by_system("tests")
                        .with(details)
                        .await?,
                );
            }
            Chain::current()
                .export()
                .json()
                .store("audit.jsonl")
                .await?;
            Ok(events)
        })
        .await
        .unwrap();
    let lines = lines(&file(&cluster, &disk, "audit.jsonl").await);
    assert_eq!(lines.len(), 3);
    for (line, event) in lines.iter().zip(&events) {
        assert_eq!(line, &serde_json::to_value(event).unwrap());
        assert_eq!(Some(recompute(line)), event.hash, "{line}");
        let mut keys: Vec<&str> = line
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        // The CSV's columns and the chain, which the hash covers too, without the actor's name
        // when there's none...
        let mut columns: Vec<&str> = HEADER
            .split(',')
            .filter(|column| *column != "actor_name")
            .chain(["organization_id"])
            .collect();
        columns.sort_unstable();
        assert_eq!(keys, columns);
    }
    // The JSON Lines are left exact: a formula is a CSV's worry...
    assert_eq!(lines[2]["details"][2], "=1+1");
}

#[tokio::test]
async fn exports_a_range_of_days_and_one_action() {
    let (cluster, disk) = exporting().await;
    for (instant, action) in [
        ("2027-01-04T23:59:59Z", "document.signed"),
        ("2027-01-05T00:00:00Z", "document.signed"),
        ("2027-01-05T12:00:00Z", "document.voided"),
        ("2027-01-05T23:59:59Z", "document.signed"),
        ("2027-01-06T00:00:00Z", "document.signed"),
    ] {
        cluster.travel_to(instant);
        cluster.on(0, async || audit(action).await).await.unwrap();
    }
    let (from, until) = (at("2027-01-05T00:00:00Z"), at("2027-01-05T23:59:59Z"));
    let tuesday = laravel::time::civil::date(2027, 1, 5);
    let (day, voided, read) = cluster
        .on(0, async || {
            // The same range as reading has it, both ends included, and as the day in UTC...
            let read: Vec<i64> = Chain::current()
                .events()
                .between_days(tuesday, tuesday)
                .get()
                .await?
                .iter()
                .filter_map(|event| event.seq)
                .collect();
            let day = Chain::current()
                .export()
                .between(from, until)
                .json()
                .store("day.jsonl")
                .await?;
            let voided = Chain::current()
                .export()
                .between_days(tuesday, tuesday)
                .action("document.voided")
                .json()
                .store("voided.jsonl")
                .await?;
            Ok((day, voided, read))
        })
        .await
        .unwrap();
    assert_eq!((day, voided), (3, 1));
    assert_eq!(read, [2, 3, 4]);
    let seqs = |file: &str| -> Vec<i64> {
        lines(file)
            .iter()
            .map(|line| line["seq"].as_i64().unwrap())
            .collect()
    };
    assert_eq!(seqs(&file(&cluster, &disk, "day.jsonl").await), [2, 3, 4]);
    assert_eq!(seqs(&file(&cluster, &disk, "voided.jsonl").await), [3]);
}

#[tokio::test]
async fn each_export_is_recorded_in_the_chain() {
    let (cluster, disk) = exporting().await;
    let (from, until) = (at("2027-01-01T00:00:00Z"), at("2027-01-31T23:59:59Z"));
    cluster
        .on(0, async || {
            let dana = user("Dana").await;
            record(2).await?;
            Chain::current()
                .export()
                .between(from, until)
                .action("document.signed")
                .by(&dana)
                .store("first.csv")
                .await?;
            Chain::current().export().json().store("second.jsonl").await
        })
        .await
        .unwrap();
    let lines = lines(&file(&cluster, &disk, "second.jsonl").await);
    // The first export is in the second, after what it exported...
    assert_eq!(lines.len(), 3);
    let exported = &lines[2];
    assert_eq!(exported["action"], "audit.exported");
    assert_eq!(exported["actor_type"], "user");
    assert_eq!(
        exported["details"],
        json!({
            "from": "2027-01-01T00:00:00Z",
            "until": "2027-01-31T23:59:59Z",
            "action": "document.signed",
            "format": "csv",
            "rows": 2,
        })
    );
    // ..and the second is the head now.
    let head = cluster
        .on(0, async || Chain::current().head().await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.seq, 4);
}

#[tokio::test]
async fn a_download_is_read_as_it_is_sent() {
    let cluster = cluster(1).await;
    let (events, download) = cluster
        .on(0, async || {
            let events = record(1_100).await?;
            let download = Chain::current()
                .export()
                .json()
                .download("audit.jsonl")
                .await?;
            Ok((events, download))
        })
        .await
        .unwrap();
    // Sent after the handler returned, outside the request, in batches...
    let response = download.into_response();
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename=\"audit.jsonl\""
    );
    let body = laravel::axum::body::to_bytes(response.into_http().into_body(), usize::MAX)
        .await
        .unwrap();
    let lines = lines(std::str::from_utf8(&body).unwrap());
    assert_eq!(lines.len(), 1_100);
    assert_eq!(lines[1_099], serde_json::to_value(&events[1_099]).unwrap());
    // ..its record made before it was sent.
    let head = cluster
        .on(0, async || Chain::current().head().await)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.seq, 1_101);
}

/// The platform chain, on the central connection and past row-level security, which PostgreSQL
/// runs in a transaction of its own: the download is still read once it's over.
#[cfg(feature = "organization")]
#[tokio::test]
async fn a_download_of_the_platform_chain_from_inside_an_organization() {
    let cluster = cluster(1).await;
    let download = cluster
        .on(0, async || {
            record(1).await?;
            for _ in 0..2 {
                Chain::platform().record("organization.suspended").await?;
            }
            Chain::platform()
                .export()
                .json()
                .download("platform.jsonl")
                .await
        })
        .await
        .unwrap();
    let body =
        laravel::axum::body::to_bytes(download.into_response().into_http().into_body(), usize::MAX)
            .await
            .unwrap();
    let lines = lines(std::str::from_utf8(&body).unwrap());
    assert_eq!(lines.len(), 2);
    assert!(
        lines.iter().all(|line| line["organization_id"] == 0),
        "{lines:?}"
    );
}

#[tokio::test]
async fn audit_export_writes_a_chain_to_a_disk() {
    let (cluster, disk) = exporting().await;
    cluster.on(0, async || record(3).await).await.unwrap();
    #[cfg(feature = "organization")]
    let (chain, name) = (" --organization acme", "acme");
    #[cfg(not(feature = "organization"))]
    let (chain, name) = ("", "application");
    let app = cluster.app();
    app.command(&format!(
        "audit:export --from 2027-01-04 --to 2027-01-04{chain}"
    ))
    .await
    .assert_successful()
    .assert_error_output_contains(&format!(
        "3 events exported to local: exports/audit-{name}-2027-01-04-2027-01-04.csv."
    ));
    let csv = file(
        &cluster,
        &disk,
        &format!("exports/audit-{name}-2027-01-04-2027-01-04.csv"),
    )
    .await;
    assert_eq!(csv.lines().count(), 4);
    app.command(&format!(
        "audit:export --from 2027-01-04 --to 2027-01-04 --format json --path q1.jsonl --action audit.exported{chain}"
    ))
    .await
    .assert_successful()
    .assert_error_output_contains("1 event exported to local: q1.jsonl.");
    let exported = &lines(&file(&cluster, &disk, "q1.jsonl").await)[0];
    assert_eq!(exported["actor_type"], "system");
    assert!(
        exported["actor_id"].as_str().unwrap().ends_with("@cli"),
        "{exported}"
    );
    assert_eq!(exported["details"]["rows"], 3);
    // A day that isn't one is refused before anything runs.
    app.command(&format!(
        "audit:export --from 2027-02-30 --to 2027-03-01{chain}"
    ))
    .await
    .assert_failed();
    #[cfg(feature = "organization")]
    app.command("audit:export --from 2027-01-04 --to 2027-01-04")
        .await
        .assert_exit_code(1)
        .assert_error_output_contains("Name the chain to export");
}
