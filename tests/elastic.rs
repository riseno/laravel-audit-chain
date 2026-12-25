//! The Elastic sink's requests and how it reads the answers, against the HTTP client's fake, and
//! one run against a real Elasticsearch, with `--ignored`.

mod common;

use common::*;
use laravel::http::Method;
use laravel::http::client::{self, Request};
use laravel::testing::prelude::*;
use laravel_audit_chain::Anchor;
use laravel_audit_chain::prelude::*;
use laravel_audit_chain::sinks::{Delivery, ElasticSink, Sink};
use serde_json::{Value, json};

const KEY: &str = "aWQ6c2VjcmV0LWtleQ==";

fn elastic() -> ElasticSink {
    ElasticSink::new("https://es.test").api_key(KEY)
}

/// A `_bulk` answer with an item of each status.
fn bulk(statuses: &[u16]) -> Value {
    let items: Vec<Value> = statuses
        .iter()
        .map(|status| match status {
            201 => json!({ "create": { "_id": "..", "status": 201, "result": "created" } }),
            409 => json!({ "create": { "_id": "..", "status": 409, "error": {
                "type": "version_conflict_engine_exception",
                "reason": "[..]: version conflict, document already exists (current version [1])",
            } } }),
            status => json!({ "create": { "_id": "..", "status": status, "error": {
                "type": "document_parsing_exception",
                "reason": "failed to parse field [details]",
            } } }),
        })
        .collect();
    json!({ "errors": statuses.iter().any(|status| *status != 201), "items": items })
}

/// The documents of a `_bulk` request, each after a `create` of its own `id`.
fn documents(request: &Request) -> Vec<Value> {
    let body = std::str::from_utf8(request.body()).expect("NDJSON");
    assert!(body.ends_with('\n'), "{body}");
    let lines: Vec<Value> = body
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect();
    lines
        .chunks(2)
        .map(|pair| {
            assert_eq!(pair[0], json!({ "create": { "_id": pair[1]["id"] } }));
            pair[1].clone()
        })
        .collect()
}

/// `document` without what the sink adds, which leaves the event as it's hashed.
fn event_of(document: &Value) -> Value {
    let mut event = document.clone();
    let fields = event.as_object_mut().expect("an object");
    fields.remove("@timestamp");
    fields.remove("doc_type");
    event
}

#[tokio::test]
async fn ships_events_as_creates_with_their_ids_into_the_stream() {
    let cluster = cluster_with(1, |url| {
        application_with(url, AuditChainServiceProvider::new().sink(elastic()))
    })
    .await;
    let http = cluster
        .outside(async || {
            Ok(client::fake()
                .with("es.test/*", bulk(&[201, 201, 201]))
                .prevent_stray_requests())
        })
        .await
        .unwrap();
    let (events, shipped) = cluster
        .on(0, async || {
            let events = vec![
                audit("document.signed").by_system("tests").await?,
                audit("document.signed").with(json!("just text")).await?,
                audit("document.signed")
                    .with(json!({ "reason": "on call", "n": [1, 2.5, null] }))
                    .await?,
            ];
            Ok((events, Chain::current().ship().await?))
        })
        .await
        .unwrap();
    assert_eq!((shipped[0].stored, shipped[0].seq), (3, 3));
    let [request]: [Request; 1] = http.sent().try_into().expect("one request");
    assert_eq!(request.method(), Method::POST);
    assert_eq!(
        request.url(),
        "https://es.test/audit-chain/_bulk?refresh=wait_for"
    );
    assert_eq!(
        request.header("authorization"),
        Some(&*format!("ApiKey {KEY}"))
    );
    assert_eq!(request.header("content-type"), Some("application/x-ndjson"));
    let documents = documents(&request);
    assert_eq!(documents.len(), 3);
    for (document, event) in documents.iter().zip(&events) {
        assert_eq!(document["@timestamp"], NOW);
        assert_eq!(document["doc_type"], "event");
        assert_eq!(document["organization_id"], chain_id_of(&cluster).await);
        // The rest is the event exactly, which an auditor recomputes its hash from...
        assert_eq!(event_of(document), serde_json::to_value(event).unwrap());
    }
}

/// The current chain's ID in the cluster's first instance.
async fn chain_id_of(cluster: &Cluster) -> i64 {
    cluster.on(0, async || Ok(chain_id())).await.unwrap()
}

#[tokio::test]
async fn reads_each_items_status_as_a_delivery() {
    let cluster = cluster_with(1, |url| {
        application_with(url, AuditChainServiceProvider::new().sink(elastic()))
    })
    .await;
    let (deliveries, shipped, http) = cluster
        .on(0, async || {
            let events = record(4).await?;
            // The stream holds the second event as it is, and another version of the third...
            let held = |event: &AuditEvent, hash: &str| json!({ "_id": event.id, "_source": { "hash": hash } });
            let http = client::fake()
                .with("es.test/audit-chain/_bulk*", bulk(&[201, 409, 409, 400]))
                .with(
                    "es.test/audit-chain/_search",
                    json!({ "hits": { "hits": [
                        held(&events[1], events[1].hash.as_deref().unwrap_or_default()),
                        held(&events[2], &"f".repeat(64)),
                    ] } }),
                );
            let deliveries = elastic().ship(&events).await?;
            Ok((deliveries, Chain::current().ship().await?, http))
        })
        .await
        .unwrap();
    let refused = "400 document_parsing_exception: failed to parse field [details]";
    assert_eq!(
        deliveries,
        [
            Delivery::Stored,
            Delivery::Stored,
            Delivery::Refused("409: it holds another version of the event".to_owned()),
            Delivery::Refused(refused.to_owned())
        ]
    );
    // ..so a 409 is stored only with the same hash, which one search for the 409s checks.
    assert_eq!(
        (
            shipped[0].stored,
            shipped[0].seq,
            shipped[0].refused.as_deref()
        ),
        (2, 2, Some("409: it holds another version of the event"))
    );
    http.assert_sent(|request| {
        request.url().ends_with("/_search")
            && request.data()["query"]["bool"]["filter"][2]["ids"]["values"]
                .as_array()
                .is_some_and(|ids| ids.len() == 2)
    });
}

#[tokio::test]
async fn a_failed_bulk_moves_no_cursor_and_an_unreachable_host_tries_the_next() {
    let sink = ElasticSink::new("https://es-1.test").host("https://es-2.test");
    let cluster = cluster_with(1, |url| {
        application_with(url, AuditChainServiceProvider::new().sink(sink.clone()))
    })
    .await;
    let http = cluster
        .outside(async || {
            Ok(client::fake()
                .with("es-1.test/*", client::failed_connection())
                .with(
                    "es-2.test/*",
                    client::sequence().push(503).push(bulk(&[201, 201])),
                ))
        })
        .await
        .unwrap();
    let (failed, shipped) = cluster
        .on(0, async || {
            record(2).await?;
            let failed = Chain::current().ship().await.unwrap_err();
            Ok((failed, Chain::current().ship().await?))
        })
        .await
        .unwrap();
    let Some(Error::Sink { sink, reason }) = Error::from_laravel(&failed) else {
        panic!("{failed}");
    };
    assert_eq!(sink, "elastic");
    assert!(reason.contains("503"), "{reason}");
    // The second run ships both again, from the cursor the failure left...
    assert_eq!((shipped[0].stored, shipped[0].seq), (2, 2));
    // ..each run trying the first host, then the second.
    let hosts: Vec<String> = http
        .sent()
        .iter()
        .map(|request| {
            request
                .url()
                .split('/')
                .nth(2)
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(hosts, ["es-1.test", "es-2.test", "es-1.test", "es-2.test"]);
}

#[tokio::test]
async fn without_a_host_every_call_fails() {
    let cluster = cluster(1).await;
    let error = cluster
        .outside(async || Ok(ElasticSink::from_env().count(0).await.unwrap_err()))
        .await
        .unwrap();
    assert_eq!(
        Error::from_laravel(&error),
        Some(&Error::Sink {
            sink: "elastic".to_owned(),
            reason: "no host is set: set AUDIT_ELASTIC_HOSTS".to_owned(),
        })
    );
}

/// `from_env` reads the application's environment, which a test's `with_env` sets, and what's set
/// in code goes over it.
#[tokio::test]
async fn from_env_reads_the_applications_environment() {
    let cluster = cluster_with(1, |url| {
        application_with(
            url,
            AuditChainServiceProvider::new().sink(ElasticSink::from_env().stream("acme-audit")),
        )
        .with_envs([
            (
                "AUDIT_ELASTIC_HOSTS",
                "https://es-1.test, https://es-2.test",
            ),
            ("AUDIT_ELASTIC_API_KEY", KEY),
            ("AUDIT_ELASTIC_STREAM", "audit-chain"),
            ("AUDIT_ELASTIC_RETENTION_DAYS", "90"),
        ])
    })
    .await;
    let http = cluster
        .outside(async || {
            Ok(client::fake()
                .with("es-1.test/*", json!({ "acknowledged": true }))
                .prevent_stray_requests())
        })
        .await
        .unwrap();
    cluster
        .app()
        .command("audit:sink-setup")
        .await
        .assert_successful();
    let policy = &http.sent()[0];
    assert_eq!(policy.url(), "https://es-1.test/_ilm/policy/acme-audit");
    assert_eq!(
        policy.header("authorization"),
        Some(&*format!("ApiKey {KEY}"))
    );
    assert_eq!(
        policy.data()["policy"]["phases"]["delete"]["min_age"],
        "90d"
    );
}

#[tokio::test]
async fn counts_and_finds_a_chains_events_with_term_filters() {
    let cluster = cluster(1).await;
    let event = laravel::str::uuid7();
    let http = cluster
        .outside(async || {
            Ok(client::fake()
                .with(
                    "es.test/audit-chain/_count",
                    client::sequence()
                        .push(json!({ "count": 7 }))
                        .push(404)
                        .push(500),
                )
                .with(
                    "es.test/audit-chain/_search",
                    client::sequence()
                        .push(json!({ "hits": { "hits": [{ "_id": event, "_source": { "hash": "abc" } }] } }))
                        .push(json!({ "hits": { "hits": [] } }))
                        .push(404),
                ))
        })
        .await
        .unwrap();
    let (counts, hashes, failed) = cluster
        .outside(async || {
            let sink = elastic();
            let counts = (sink.count(5).await?, sink.count(5).await?);
            let mut hashes = Vec::new();
            for _ in 0..3 {
                hashes.push(sink.hash_of(5, event).await?);
            }
            Ok((counts, hashes, sink.count(5).await.unwrap_err()))
        })
        .await
        .unwrap();
    // A stream that doesn't exist yet holds nothing...
    assert_eq!(counts, (7, 0));
    assert_eq!(hashes, [Some("abc".to_owned()), None, None]);
    assert!(
        matches!(Error::from_laravel(&failed), Some(Error::Sink { .. })),
        "{failed}"
    );
    let chain = [
        json!({ "term": { "organization_id": 5 } }),
        json!({ "term": { "doc_type": "event" } }),
    ];
    http.assert_sent(|request| {
        request.url().ends_with("/_count")
            && request.data() == json!({ "query": { "bool": { "filter": chain } } })
    });
    // ..and a hash is searched for, as a data stream has no `GET _doc`.
    http.assert_sent(|request| {
        let [term, doc_type] = chain.clone();
        request.url().ends_with("/_search")
            && request.data()
                == json!({
                    "size": 1,
                    "_source": ["hash"],
                    "query": { "bool": { "filter": [term, doc_type, { "ids": { "values": [event] } }] } },
                })
    });
}

/// An anchor, as the anchor disk has it.
fn anchor() -> Anchor {
    serde_json::from_value(json!({
        "organization_id": 7,
        "seq": 42,
        "hash": "a".repeat(64),
        "event_id": laravel::str::uuid7(),
        "anchored_at": "2027-01-05T04:45:00Z",
        "path": "audit-anchors/7/00000000000000000042.json",
    }))
    .unwrap()
}

#[tokio::test]
async fn an_anchor_is_created_once() {
    let cluster = cluster(1).await;
    let http = cluster
        .outside(async || {
            Ok(client::fake().with(
                "es.test/*",
                client::sequence().push(201).push(409).push(500),
            ))
        })
        .await
        .unwrap();
    let anchor = anchor();
    let failed = cluster
        .outside(async || {
            elastic().anchor(&anchor).await?;
            // A re-run's anchor is there already...
            elastic().anchor(&anchor).await?;
            Ok(elastic().anchor(&anchor).await.unwrap_err())
        })
        .await
        .unwrap();
    assert!(
        matches!(Error::from_laravel(&failed), Some(Error::Sink { .. })),
        "{failed}"
    );
    let request = &http.sent()[0];
    assert_eq!(request.method(), Method::PUT);
    assert_eq!(
        request.url(),
        "https://es.test/audit-chain/_create/anchor-7-42?refresh=wait_for"
    );
    let mut document = serde_json::to_value(&anchor).unwrap();
    document["@timestamp"] = json!("2027-01-05T04:45:00Z");
    document["doc_type"] = json!("anchor");
    assert_eq!(request.data(), document);
}

#[tokio::test]
async fn setup_puts_the_lifecycle_policy_and_then_the_index_template() {
    let sink = elastic().stream("acme-audit");
    let cluster = cluster_with(1, |url| {
        application_with(url, AuditChainServiceProvider::new().sink(sink.clone()))
    })
    .await;
    let http = cluster
        .outside(async || Ok(client::fake().with("es.test/*", json!({ "acknowledged": true }))))
        .await
        .unwrap();
    cluster
        .app()
        .command("audit:sink-setup")
        .await
        .assert_successful()
        .assert_error_output_contains("elastic: set up.");
    let [policy, template]: [Request; 2] = http.sent().try_into().expect("two requests");
    assert_eq!(
        (policy.method(), policy.url()),
        (&Method::PUT, "https://es.test/_ilm/policy/acme-audit")
    );
    let phases = &policy.data()["policy"]["phases"];
    assert_eq!(phases["hot"]["actions"]["rollover"]["max_age"], "30d");
    // Events kept for good, as the database keeps them, unless a retention is asked...
    assert_eq!(phases["delete"], Value::Null);
    for (days, delete) in [
        (90, json!({ "min_age": "90d", "actions": { "delete": {} } })),
        (0, Value::Null),
    ] {
        let sink = elastic().retention_days(days);
        let http = cluster
            .outside(async || {
                let http = client::fake().with("es.test/*", json!({ "acknowledged": true }));
                sink.setup().await?;
                Ok(http)
            })
            .await
            .unwrap();
        assert_eq!(http.sent()[0].data()["policy"]["phases"]["delete"], delete);
    }
    assert_eq!(
        (template.method(), template.url()),
        (&Method::PUT, "https://es.test/_index_template/acme-audit")
    );
    let template = template.data();
    assert_eq!(template["index_patterns"], json!(["acme-audit"]));
    assert_eq!(template["data_stream"], json!({}));
    assert_eq!(
        template["template"]["settings"]["index.lifecycle.name"],
        "acme-audit"
    );
    let fields = &template["template"]["mappings"]["properties"];
    assert_eq!(fields["organization_id"]["type"], "keyword");
    assert_eq!(fields["hash"]["type"], "keyword");
    assert_eq!(fields["seq"]["type"], "long");
    // Details of any shape, kept as they are...
    assert_eq!(
        fields["details"],
        json!({ "type": "object", "enabled": false })
    );
}

#[tokio::test]
async fn a_failing_sink_fails_the_command_and_the_others_still_ship() {
    let fake = laravel_audit_chain::sinks::fake();
    let provider = AuditChainServiceProvider::new()
        .sink(elastic())
        .sink(fake.clone());
    let cluster = cluster_with(1, |url| application_with(url, provider.clone())).await;
    let _http = cluster
        .outside(async || {
            Ok(client::fake().with(
                "es.test/*",
                client::response()
                    .status(401)
                    .json(json!({ "error": { "type": "security_exception", "reason": "unable to authenticate with provided credentials" } })),
            ))
        })
        .await
        .unwrap();
    cluster.on(0, async || record(2).await).await.unwrap();
    let output = cluster.app().command("audit:ship").await;
    output
        .assert_exit_code(1)
        .assert_error_output_contains("elastic: couldn't ship: The audit sink `elastic` failed: the HTTP request to https://es.test/audit-chain/_bulk")
        .assert_error_output_contains("401")
        .assert_error_output_contains("fake: 2 shipped, up to seq 2.")
        // The API key stays out of what's printed and logged...
        .assert_error_output_missing(KEY)
        .assert_output_missing(KEY);
    // ..and out of the sink's `Debug`.
    let debug = format!("{:?}", elastic());
    assert!(
        !debug.contains(KEY) && debug.contains("[redacted]"),
        "{debug}"
    );
}

/// Ships, reconciles and anchors against the Elasticsearch at `TEST_ELASTIC_URL`, with the API key
/// `TEST_ELASTIC_API_KEY`, into a stream of its own, which it deletes afterwards.
#[tokio::test]
#[ignore = "needs an Elasticsearch at TEST_ELASTIC_URL"]
async fn ships_reconciles_and_anchors_against_elasticsearch() {
    let url = std::env::var("TEST_ELASTIC_URL").expect("TEST_ELASTIC_URL");
    let key = std::env::var("TEST_ELASTIC_API_KEY").expect("TEST_ELASTIC_API_KEY");
    let stream = format!("audit-chain-test-{}", std::process::id());
    let sink = ElasticSink::new(&url).api_key(&key).stream(&stream);
    let call = |method: Method, path: &str| {
        client::request(method, format!("{url}{path}"))
            .header("authorization", format!("ApiKey {key}"))
            .ensure_successful()
    };
    let cluster = cluster_with(1, |url| {
        application_with(url, AuditChainServiceProvider::new().sink(sink.clone()))
    })
    .await;
    let ran = cluster
        .on(0, async || {
            sink.setup().await?;
            sink.setup().await?;
            let mut events = vec![
                audit("document.signed")
                    .with(json!({ "reason": "on call", "n": [1, 2.5, null, 1e300, -0.0] }))
                    .await?,
                audit("document.signed").with(json!("just text")).await?,
                audit("document.signed").with(json!([1, "two"])).await?,
                audit("document.signed").by_system("tests").await?,
            ];
            let shipped = Chain::current().ship().await?;
            let reconciled = Chain::current().reconcile().await?;
            // Shipped again from the start, as after a crash: each a 409, none held twice...
            sql("delete from audit_chain_cursors").await?;
            let again = Chain::current().ship().await?;
            let after = Chain::current().reconcile().await?;
            // ..and one more carries on from the hash the stream holds at the cursor.
            events.push(audit("document.signed").await?);
            let carried = Chain::current().ship().await?;
            let anchor = anchor();
            sink.anchor(&anchor).await?;
            sink.anchor(&anchor).await?;
            // ..each document the event exactly, with what the sink adds, the anchor held once,
            // and the stream a data stream in its lifecycle policy.
            let found: Value = call(Method::POST, &format!("/{stream}/_search"))
                .json(json!({ "size": 10, "sort": [{ "seq": "asc" }], "query": { "term": { "doc_type": "event" } } }))
                .await?
                .json()?;
            let copies: Vec<Value> = found["hits"]["hits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|hit| event_of(&hit["_source"]))
                .collect();
            let events: Vec<Value> = events
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<_, _>>()?;
            let anchors: Value = call(Method::POST, &format!("/{stream}/_count"))
                .json(json!({ "query": { "term": { "doc_type": "anchor" } } }))
                .await?
                .json()?;
            let data_stream: Value = call(Method::GET, &format!("/_data_stream/{stream}"))
                .await?
                .json()?;
            let found = (anchors["count"].clone(), data_stream["data_streams"][0].clone());
            Ok((shipped, reconciled, (again, carried), after, (copies, events), found))
        })
        .await;
    let _ = cluster
        .outside(async || {
            for path in ["_data_stream", "_index_template", "_ilm/policy"] {
                call(Method::DELETE, &format!("/{path}/{stream}")).await?;
            }
            Ok(())
        })
        .await;
    let (shipped, reconciled, (again, carried), after, (copies, events), (anchors, data_stream)) =
        ran.unwrap();
    assert_eq!(anchors, 1);
    assert_eq!(data_stream["ilm_policy"], stream);
    assert_eq!(
        data_stream["indices"][0]["managed_by"],
        "Index Lifecycle Management"
    );
    assert_eq!(
        (
            shipped[0].stored,
            shipped[0].seq,
            shipped[0].refused.as_deref()
        ),
        (4, 4, None)
    );
    assert!(reconciled[0].is_in_sync(), "{reconciled:?}");
    assert_eq!((again[0].stored, again[0].seq), (4, 4));
    assert_eq!((after[0].shipped, after[0].held), (4, 4));
    assert_eq!(
        (
            carried[0].stored,
            carried[0].seq,
            carried[0].refused.as_deref()
        ),
        (1, 5, None)
    );
    assert_eq!(copies, events);
}
