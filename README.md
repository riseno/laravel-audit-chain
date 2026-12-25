# laravel-audit-chain

A tamper-evident audit log for [Laravel Rust](https://github.com/laravel/rust-framework): append-only events in a hash chain, one for each organization and one for the application, so a changed, removed, reordered or inserted row is caught, with chain heads, a verify command, anchors on a disk, exports and sinks.

> Pass 1 is being built, and nothing is on crates.io yet. This README covers what's on `main`: recording, chain heads and verifying. Backfill, anchors, exports, sinks and the `organization` feature's guide come with their steps.

## Why

An audit log that an administrator, a bug or an intruder can quietly edit proves nothing. Here every event's hash covers its fields and the hash before it, so editing one breaks every link after it, and the database refuses to change or delete a chained event at all. Anchors written outside the database, and copies shipped to a store such as Elastic, catch even a rewrite by someone who owns the database. It reads the Laravel way, `audit("request.approved").by(&member).on(&request)`, as spatie/laravel-activitylog's `activity()` does.

## Installation

Requires Rust 1.99 or newer and `laravel-rust` 0.5.0, on SQLite, PostgreSQL or MySQL.

```toml
[dependencies]
laravel-audit-chain = { git = "https://github.com/riseno/laravel-audit-chain" }
# laravel-audit-chain = { git = "https://github.com/riseno/laravel-audit-chain", features = ["organization"] }   # laravel-organization 0.5
```

## At a glance

```rust,no_run
# use laravel_audit_chain::prelude::*;
# use serde_json::json;
# #[laravel::model::model] pub struct Member { pub id: u64 }
# #[laravel::model::model] pub struct Request { pub id: laravel::str::Uuid }
# async fn example(providers: &mut laravel::foundation::Providers, member: Member, request: Request) -> laravel::Result<()> {
// Setup: src/app.rs
providers.add(AuditChainServiceProvider::new());   // the audit_chain_* tables, audit:verify daily

// Record: in the current organization's chain, or the application's
let event = audit("request.approved")
    .by(&member)                                   // any model, or .by_system("scheduler")
    .on(&request)                                  // any model, or .subject("plugin", "aws")
    .from("pending")
    .to("approved")
    .with(json!({ "reason": "on call" }))          // any JSON
    .await?;                                       // its seq, hash and prev_hash
Chain::platform().record("organization.suspended").by_system("ops").await?; // the application's chain

// Verify: every hash recomputed, every link and place checked, the head where the chain ends
let report = Chain::current().verify().await?;
assert!(report.is_intact(), "{:?}", report.problems);
// laravel audit:verify [--organization acme] [--platform]
# Ok(()) }
```

## How it's hashed

Each event's `hash` is the SHA-256, as hex, of its other columns as [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785) canonical JSON: `action`, `actor_id`, `actor_type`, `created_at` (to the second, as `2027-01-04T09:00:00Z`), `details`, `from_state`, `id`, `organization_id`, `prev_hash`, `seq`, `subject_id`, `subject_type` and `to_state`. `prev_hash` is the hash of the event before it, 64 zeros for the first, so an exported line is checked with any JCS library: drop `hash`, canonicalize, hash. Integers in details past ±(2^53 − 1) are refused, as JCS reads numbers as doubles: store them as strings.

## What it catches

- **A changed event**, its hash recomputed or not, and **swapped or deleted events**: verify recomputes every hash and checks every link and place.
- **A cut tail**: the head no longer matches. **A head set back**: events are chained past it.
- **The database refuses** to change a chained event, delete one, or set a head back, on all three databases, through triggers. They stop mistakes and stray statements; someone who owns the database can drop them, and the anchors and sinks of the coming steps are what catch a rewrite.
- **Appends on many servers** take turns on the chain's head row, and a unique `(organization_id, seq)` refuses a fork.

## Sinks

```rust,no_run
# use laravel_audit_chain::prelude::*;
# use laravel_audit_chain::sinks::ElasticSink;
# async fn example(providers: &mut laravel::foundation::Providers) -> laravel::Result<()> {
// Setup: src/app.rs
providers.add(AuditChainServiceProvider::new().sink(ElasticSink::from_env()));

for shipped in Chain::current().ship().await? {    // each sink, from where its cursor is
    println!("{} holds the chain to seq {}", shipped.sink, shipped.seq);
}
for sink in Chain::current().reconcile().await? {  // as many events as shipped, and the last one's hash
    assert!(sink.is_in_sync(), "{sink:?}");
}
// laravel audit:ship [--sink=elastic] [--organization acme] [--platform]
// laravel audit:reconcile [--sink=elastic] [--organization acme] [--platform]
# Ok(()) }
```

A sink is another store the chains are copied to, out of the database's reach. Each has a cursor for each chain: the last seq it holds, with every seq before it. Shipping sends the events after the cursor, 500 at a time in seq order, and moves the cursor to the end of the run the sink stored. An event the sink refuses stops shipping there, to try again next time, and `shipped.refused` says why. An event it holds already, as after a crash, counts as stored, so shipping again is safe. Servers shipping at once share the cursor, which only moves forward, and one sink's failure doesn't stop the others.

Reconcile compares the events a sink holds for the chain with its cursor, and the hash it holds for the event at the cursor with the database's. A rewrite of the database, every hash and the head recomputed, doesn't match the sink's copy, and a chain deleted, cursor and all, leaves the sink holding events nothing says were shipped. `audit:reconcile` prints a line for each chain and sink, such as ``[Acme (`acme`)] elastic: in sync, 120 events to seq 120.``, dispatches `SinkOutOfSync { organization_id, sink, shipped, held }` inside the chain's organization for each sink out of sync, and exits 1 then: listen to it to alert operations.

With a sink, `audit:ship` runs hourly and `audit:reconcile` daily at 03:30, each on one server, so they don't meet: a reconcile while a ship runs can find the sink ahead of its cursor. A sink such as Elastic also takes the events after one it refuses, past its cursor, so reconcile reports the difference until the refused event ships. `audit:sink-setup [--sink=]` prepares each sink, and is safe to run again.

Any store can be a sink through the `Sink` trait: `name`, `ship`, `count`, `hash_of`, `anchor` and an optional `setup`. For tests, `sinks::fake()` keeps what it's shipped in memory:

```rust,no_run
# use laravel_audit_chain::prelude::*;
# fn example(event: AuditEvent) {
let sink = laravel_audit_chain::sinks::fake();
let provider = AuditChainServiceProvider::new().sink(sink.clone());
// ..record events and ship them, then:
assert_eq!(sink.events().len(), 3);
sink.refuse(event.id);                             // refused the next time it's shipped
# }
```

## Elastic

```sh
AUDIT_ELASTIC_HOSTS=https://audit.es.example.com:9243   # one or more, separated by commas, tried in turn
AUDIT_ELASTIC_API_KEY=..                                 # the API key's encoded form
AUDIT_ELASTIC_STREAM=audit-chain                         # the default
```

`ElasticSink::from_env()` reads these, and `ElasticSink::new(url).api_key(..).stream(..)` sets them in code. Without a host, every call fails, rather than pass for a sink that holds the chain. Every chain ships into one data stream, apart by `organization_id`, as a `_bulk` of `create`s with each event's UUID as its `_id`: an event the stream holds already is a `409`, which counts as stored. A document is the event's JSON exactly, as an export's JSON line has it, with `@timestamp` and `doc_type: "event"` added, so an auditor checks Elastic's copy as an export: drop those and `hash`, canonicalize, and compare the SHA-256. Anchors go in as `doc_type: "anchor"`, with the `_id` `anchor-{organization_id}-{seq}`. Each call returns once what it wrote can be searched, so a reconcile straight after a ship agrees.

Run `laravel audit:sink-setup` once, before the first ship: it puts a lifecycle policy (roll over at 30 days or 25 GB, delete after 730 days, as reqit had it) and an index template that makes the stream a data stream, with keywords for the event's fields. Details are kept as they are and not indexed, since `flattened` refuses details that aren't an object, and would stop shipping at them. Without the template, the first ship makes a plain index.

The API key needs `create_doc`, `auto_configure` and `read` on the stream, and the setup needs `manage_ilm` and `manage_index_templates` too. The key goes in the `Authorization` header alone, which the HTTP client keeps out of its logs, and errors name the URL and Elastic's answer.

- `create` checks an `_id` within the stream's current backing index only, so an event shipped again across a rollover, as after a crash at the turn of the month, is held twice, and reconcile reports one more than shipped.
- The policy's delete phase drops backing indices after 730 days, so from then on reconcile counts fewer events than shipped.
- Elastic Serverless has no index lifecycle policies, so `audit:sink-setup` fails there.

## License

MIT
