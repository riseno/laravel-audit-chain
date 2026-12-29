# laravel-audit-chain

A tamper-evident audit log for [Laravel Rust](https://github.com/laravel/rust-framework): append-only events, each hashed with the one before it, so a changed, removed, reordered or inserted row breaks the chain. One chain for the application and, with the `organization` feature, one for each laravel-organization organization, with a verify command, anchors on a disk out of the database's reach, copies shipped to Elastic and reconciled, CSV and JSON Lines exports, and a backfill for another log's events. It reads the Laravel way, `audit("request.approved").by(&member).on(&request)`, as spatie/laravel-activitylog's `activity()` does.

## At a glance

```rust,no_run
# use laravel_audit_chain::prelude::*;
# use laravel_audit_chain::sinks::ElasticSink;
# use serde_json::json;
# #[laravel::model::model] pub struct Member { pub id: u64 }
# #[laravel::model::model] pub struct Request { pub id: laravel::str::Uuid }
# async fn example(providers: &mut laravel::foundation::Providers, member: Member, request: Request) -> laravel::Result<()> {
// Setup: src/app.rs
providers.add(
    AuditChainServiceProvider::new()
        .anchor_disk("anchors")                    // a bucket with Object Lock, or AUDIT_ANCHOR_DISK
        .sink(ElasticSink::from_env()),            // AUDIT_ELASTIC_HOSTS, _API_KEY and _STREAM
);

// Record: in the current organization's chain, or the application's
let event = audit("request.approved")
    .by(&member)                                   // any model, .by_actor(..) or .by_system(..)
    .on(&request)                                  // any model, or .subject("connector", "aws")
    .from("pending").to("approved")                // a state change, if it is one
    .with(json!({ "reason": "on call" }))          // any JSON
    .await?;                                       // its seq, hash and prev_hash
Chain::platform().record("organization.suspended").by_system("ops").await?; // the application's

// Verify, anchor and ship: the schedule runs them daily, daily and hourly
let report = Chain::current().verify().await?;     // every hash, link and place, the head, the anchor
assert!(report.is_intact(), "{:?}", report.problems);
Chain::current().anchor().await?;                  // audit-anchors/{organization}/{seq}.json on it
Chain::current().ship().await?;                    // to each sink, from its cursor
# Ok(()) }
```

Every type, method, event, error, table and command is in the [reference](docs/api.md).

## Contents

- [Install](#install)
- [Record an event](#record-an-event)
- [Read the log](#read-the-log)
- [Verify a chain](#verify-a-chain)
- [Anchor a chain](#anchor-a-chain)
- [Ship to a sink](#ship-to-a-sink)
- [Elastic](#elastic)
- [Export](#export)
- [Import and backfill](#import-and-backfill)
- [Events](#events)
- [When a call is refused](#when-a-call-is-refused)
- [Organizations](#organizations)
- [Many servers at once](#many-servers-at-once)
- [What it catches](#what-it-catches)
- [How it's hashed](#how-its-hashed)
- [Test your app](#test-your-app)
- [Not supported yet](#not-supported-yet)
- [Testing the crate](#testing-the-crate)

## Install

```toml
[dependencies]
laravel-audit-chain = "0.4"
# laravel-audit-chain = { version = "0.4", features = ["organization"] }   # laravel-organization 0.6
```

laravel-audit-chain 0.4 is for laravel-rust 0.7.0 and, with the feature, laravel-organization 0.6, on SQLite, PostgreSQL or MySQL. For laravel-rust 0.5, use laravel-audit-chain 0.2.x. It needs Rust 1.99 or newer.

```rust,no_run
# use laravel::Application;
// src/app.rs
Application::configure().with_providers(|providers| {
    providers.add(laravel_audit_chain::AuditChainServiceProvider::new());
});
```

The provider registers the `audit_chain_*` migrations, with their triggers, a JSON body for the package's errors, the commands and their schedule, each on one server:

| Command | Runs |
| --- | --- |
| `audit:verify` | Daily at 04:30 |
| `audit:anchor` | Daily at 04:45, with an anchor disk |
| `audit:ship` | Hourly, with a sink |
| `audit:reconcile` | Daily at 03:30, with a sink |
| `audit:backfill`, `audit:export`, `audit:sink-setup` | When you run them |

On MySQL with binary logging, creating the triggers needs `SUPER` or `log_bin_trust_function_creators = 1`, which RDS sets in a parameter group.

## Record an event

```rust,no_run
# use laravel_audit_chain::prelude::*;
# use serde_json::json;
# #[laravel::model::model] pub struct Member { pub id: u64 }
# async fn example(member: Member) -> laravel::Result<()> {
let event = audit("plugin.enabled")                // Chain::current().record(..)
    .by(&member)
    .subject("plugin", "aws-identity-center")
    .with(json!({ "scopes": ["users", "groups"] }))
    .await?;
assert_eq!(event.seq, Some(1));                    // its place in the chain, from 1, with no gaps

Chain::platform().record("plugin.published").by_system("ops@cli").await?;
# Ok(()) }
```

- **Who and what:** `by(&model)` and `on(&model)` take any model, kept as its morph name and its key as text, whatever the key's type; `by_actor(..)`, `by_system(name)` and `subject(type, id)` are for what isn't one. `from(..)` and `to(..)` name a state change, and `with(json)` any details.
- **The chain:** `audit(..)` records in the current chain, the current organization's with the `organization` feature, where it fails with `NoCurrentOrganization` outside one, else the application's. `Chain::platform()` is the application's chain from anywhere.
- **Refused before anything is written,** as `Error::InvalidEvent`: an action of 1 to 100 characters, types and states up to 100, IDs up to 255, no NUL anywhere, and no integer in details past ±(2^53 − 1), as the hash reads numbers as doubles: store bigger ones as strings. Its `reason` names the rule broken, and its hint what to do about it.
- **The time** is the application clock's, `laravel::now()`, to the second, so it hashes the same whatever the database keeps. Order is by seq.
- **The append locks the chain's head** for the rest of its transaction, takes the next seq, hashes, inserts and moves the head. Inside your transaction, it commits or rolls back with what you changed; otherwise it's a transaction of its own, retried 5 times if the database makes it a deadlock's victim. As appends to one chain take turns, an event recorded early in a long transaction holds the others back: record late, or keep transactions short.

### A person who isn't a model

When there's no model to pass, as with a member or an operator known by name, record an `Actor`: a type, a name, and their ID where there is one. Keep `by_system(name)` for processes.

```rust,no_run
# use laravel_audit_chain::prelude::*;
# async fn example(member_id: u64) -> laravel::Result<()> {
audit("request.approved")
    .by_actor(Actor::new("user", "Dana").id(member_id))  // actor_type user, actor_id, actor_name
    .await?;
audit("request.denied")
    .by_actor(Actor::new("operator", "Sam"))             // no ID: actor_type operator, actor_name
    .await?;
# Ok(()) }
```

- **In reads and exports** the type is `actor_type`, the ID `actor_id` and the name `actor_name`, the last column of a CSV. `events().by_actor(..)` finds them by type and ID, or by type and name for one with no ID.
- **With a model's morph name as the type and its key as the ID,** `Actor::new("user", "Dana").id(dana.id)` is the same actor as `by(&dana)`, with the name kept as it was that day.
- **The name is hashed** when there is one, so a changed name breaks the chain. It can't be changed or erased later, so record only what you may keep.

## Read the log

```rust,no_run
# use laravel_audit_chain::prelude::*;
# #[laravel::model::model] pub struct User { pub id: u64 }
# #[laravel::model::model] pub struct Request { pub id: laravel::str::Uuid }
# async fn example(member: User, request: Request, from: laravel::time::Timestamp, until: laravel::time::Timestamp, id: laravel::str::Uuid) -> laravel::Result<()> {
# use laravel::time::civil::date;
let chain = Chain::current();
let trail = chain.events().on(&request).latest().paginate(20).await?;   // a model's trail, newest first
let approved = chain.events().by(&member).action("request.approved").between(from, until).get().await?;
let january = chain.events().between_days(date(2027, 1, 1), date(2027, 1, 31)).get().await?; // UTC

if let Some(event) = chain.events().find(id).await? {                   // Option<AuditEvent>
    let theirs = event.actor_is(&member);
    let actor: Option<User> = event.find_actor_in(User::query()).await?; // the model back
}
let head = chain.head().await?;                                          // its last seq and hash
# Ok(()) }
```

- **Filters:** `by(&model)`, `by_actor(..)` or `by_system(name)`, `on(&model)` or `subject(type, id)`, `action(..)`, `between(from, until)` with both ends included, `between_days(first, last)` for whole days in UTC, as the application's clock is, and `after_seq(n)`. **Order:** `oldest()`, the default, or `latest()`, by seq. Then `get()` (with `limit(n)`), `first()`, `find(id)` or `paginate(per_page)`, which reads the request's `page`, or the number `page(n)` gives it, for a server function or a job that has no `?page=`.
- **The chained events:** an imported one shows once it's backfilled. The chain is the one `events()` was called on, so an organization reads its own.
- **The models back:** `find_actor_in(query)` and `find_subject_in(query)` read them with the query you read that model with, `Member::scoped()` for a laravel-organization scoped model, which finds it in the current organization alone. `None` for the system, another kind of model, or one that's gone. With a database each, a central model such as `User` is read on the central connection, as laravel-organization reads it: `central(|| event.find_actor_in(User::query())).await?`.

## Verify a chain

```rust,no_run
# use laravel_audit_chain::prelude::*;
# async fn example() -> laravel::Result<()> {
let report = Chain::current().verify().await?;
for problem in &report.problems {
    eprintln!("{problem}");                        // seq 7 (0190..): its hash isn't its fields'
}
// laravel audit:verify [--organization=acme] [--platform]
# Ok(()) }
```

Verify reads the chain's head, then walks every chained event up to the head's seq in batches of 1,000, recomputing each event's hash and checking its link to the one before and its place. Events appended meanwhile wait for the next run, so it needs no snapshot. Then it reads the anchors, the highest seq and the head again, and lists the first 100 problems:

- `Altered`: an event's hash isn't its fields'. `BrokenLink`: its `prev_hash` isn't the hash before it. `Missing { from, to }`: seqs no event has.
- `HeadMismatch`: the chain doesn't end where its head says. `PastHead`: events are chained past it. `BeforeFirst`: an event is chained below seq 1. `HeadMissing`: the chain has events and no head.
- `AnchorMismatch`: an anchor's hash isn't the chain's at its seq, so the chain was rewritten, or the anchor's file and content disagree. `BehindAnchor`: the latest anchor is past the head, so the chain was cut and its head set back, or deleted.

`report.checked` counts the events walked, `report.unchained` the imported ones not chained yet, which aren't a problem, and `report.anchor` is the anchor the chain was checked against.

`audit:verify` prints a line for each chain, such as ``[Acme (`acme`)] intact: 120 events verified, anchored at seq 118.``, and each problem of a broken one with what to do next, and exits 1 if any chain is broken or can't be read; an anchor file that can't be read is named, with how to restore it. For each broken chain, and each it couldn't verify, as when a row or an anchor can't be read, it dispatches `ChainBroken`, inside the chain's organization: listen to it to alert operations, as [Events](#events) shows.

## Anchor a chain

```rust,no_run
# use laravel_audit_chain::prelude::*;
# async fn example(providers: &mut laravel::foundation::Providers) -> laravel::Result<()> {
// Setup: src/app.rs, or AUDIT_ANCHOR_DISK=anchors
providers.add(AuditChainServiceProvider::new().anchor_disk("anchors"));

let anchor = Chain::current().anchor().await?;    // None for a chain with no events yet
// laravel audit:anchor [--organization=acme] [--platform]
# Ok(()) }
```

An anchor is a chain's head written out of the database's reach: its seq, its hash, its last event's ID and when it was anchored, as JSON in `audit-anchors/{organization_id}/{seq:020}.json` on the anchor disk: the `audit-anchors/` prefix is the same whatever the disk is named. It's then sent to each sink, and `ChainAnchored` is dispatched. At a head that's anchored already, nothing is written, and the anchor in the file is returned. Without a disk, `chain.anchor()` is `Error::NoAnchorDisk`, and `audit:anchor` warns and succeeds.

With a disk set, verify checks the chain against every anchor up to its head. An anchor's hash commits to every event up to its seq, so a rewrite of the database, every hash and the head recomputed to match, still doesn't match it, and the anchors written after the rewrite, which match it, don't hide it. Events after the latest anchor are only consistent with themselves until the next one: anchor daily, and ship hourly.

The disk should be one the application can write to and not delete from: an S3 bucket with versioning and Object Lock in compliance mode, through laravel-rust's `s3` feature, with an IAM policy that allows `s3:PutObject`, `s3:GetObject` and `s3:ListBucket` alone. Then whoever owns the database can't delete what was anchored, and an anchor they add doesn't hide anything. A `PutObject` to an anchor's name still adds a new version, which verify reads, so the package never writes an anchor's name twice, and a name with more than one version (`aws s3api list-object-versions --prefix audit-anchors/`) was overwritten by someone else.

## Ship to a sink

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
// laravel audit:ship [--sink=elastic] [--organization=acme] [--platform]
// laravel audit:reconcile [--sink=elastic] [--organization=acme] [--platform]
# Ok(()) }
```

A sink is another store the chains are copied to, out of the database's reach. Each has a cursor for each chain: the last seq it holds, with every seq before it. Shipping sends the events after the cursor, 500 at a time in seq order, and moves the cursor to the end of the run the sink stored. An event the sink refuses stops shipping there, to try again next time, and `shipped.refused` says why. An event it holds already, as after a crash, counts as stored when it holds the same hash, so shipping again is safe, and is refused when it holds another. Before it sends anything, the sink must hold the chain's hash at the cursor: a chain rewritten after it was shipped isn't shipped on, so the sink keeps the copy the rewrite differs from. Servers shipping at once share the cursor, which only moves forward, and one sink's failure doesn't stop the others.

Reconcile compares the events a sink holds for the chain with its cursor, and the hash it holds for the event at the cursor with the database's, and finds a sink a day behind out of sync: an event recorded over a day ago that it doesn't hold, with its cursor unmoved as long, as when Elastic refuses every write past its disk's flood stage. A rewrite of the database, every hash and the head recomputed, doesn't match the sink's copy, and a chain deleted, cursor and all, leaves the sink holding events nothing says were shipped. `audit:reconcile` prints a line for each chain and sink, such as ``[Acme (`acme`)] elastic: in sync, 120 events to seq 120.``, and for a sink out of sync what to do next, dispatches `SinkOutOfSync` inside the chain's organization for each sink out of sync, and exits 1 then.

`audit:ship` and `audit:reconcile` run apart, as a reconcile while a ship runs can find the sink ahead of its cursor. A sink such as Elastic also takes the events after one it refuses, past its cursor, so reconcile reports the difference until the refused event ships. `audit:sink-setup [--sink=elastic]` prepares each sink, and is safe to run again. Without a sink, the three warn and succeed; an unknown `--sink` exits 1.

Any store can be a sink through the `Sink` trait: `name`, `ship`, `count`, `hash_of`, `anchor` and an optional `setup`, as [the reference](docs/api.md#sinks) shows.

## Elastic

```sh
AUDIT_ELASTIC_HOSTS=https://audit.es.example.com:9243   # one or more, separated by commas, tried in turn
AUDIT_ELASTIC_API_KEY=..                                 # the API key's encoded form
AUDIT_ELASTIC_STREAM=audit-chain                         # the default
AUDIT_ELASTIC_RETENTION_DAYS=0                           # the default: kept for good
```

`ElasticSink::from_env()` reads these from the application's environment as the provider configures it, so `.env`, the process's and a test's `with_env(..)` all reach it, and invalid days stop the application at startup, as other settings do. `ElasticSink::new(url).api_key(..).stream(..).retention_days(..)` sets them in code, and after `from_env()` those setters go over the environment's. Without a host, every call fails, rather than pass for a sink that holds the chain. Every chain ships into one data stream, apart by `organization_id`, as a `_bulk` of `create`s with each event's UUID as its `_id`: an event the stream holds already is a `409`, which counts as stored. A document is the event's JSON exactly, as an export's JSON line has it, with `@timestamp` and `doc_type: "event"` added, so an auditor checks Elastic's copy as an export: drop those and `hash`, canonicalize, and compare the SHA-256. Anchors go in as `doc_type: "anchor"`, with the `_id` `anchor-{organization_id}-{seq}`. Each call returns once what it wrote can be searched, so a reconcile straight after a ship agrees.

Run `laravel audit:sink-setup` once, before the first ship: it puts a lifecycle policy (roll over at 30 days or 25 GB, and with a retention, delete a backing index its days after it rolled over; none by default, as the database keeps every event) and an index template that makes the stream a data stream, with keywords for the event's fields. Details are kept as they are and not indexed, since `flattened` refuses details that aren't an object, and would stop shipping at them. Without the template, the first ship makes a plain index.

The API key needs `create_doc`, `auto_configure` and `read` on the stream (shipping reads the copy it carries on from, and reconcile counts), and the setup needs `manage_ilm` and `manage_index_templates` too: give the setup a key of its own. Every chain is in the one stream, so whoever reads it reads every organization's events and details: give people Kibana roles with document-level security on `organization_id`. The key goes in the `Authorization` header alone, which the HTTP client keeps out of its logs, and the sink's `Debug` redacts it.

- `create` checks an `_id` within the stream's current backing index only, so an event shipped again across a rollover, as after a crash at the turn of the month, is held twice, and reconcile reports one more than shipped.
- With a retention, once the delete phase drops a backing index, the sink no longer holds those events and reconcile counts fewer than shipped, every day after: keep events as long as you reconcile them.
- Elastic Serverless has no index lifecycle policies, so `audit:sink-setup` fails there.

## Export

```rust,no_run
# use laravel_audit_chain::prelude::*;
# use laravel::time::Timestamp;
# async fn example(member: impl laravel::model::Model, from: Timestamp, until: Timestamp) -> laravel::Result<()> {
let rows = Chain::current()
    .export()
    .between(from, until)                          // both included, or between_days(first, last)
    .action("request.approved")                    // one action's alone
    .by(&member)                                   // who exported it, for the record
    .json()                                        // JSON Lines; CSV unless asked
    .store("exports/acme-q1.jsonl")
    .disk("s3")                                    // the default disk without it
    .await?;                                       // the number of events written

// A handler's download, made as it's sent
let download = Chain::current().export().download("audit.csv").await?;
# Ok(()) }
```

An export has the chain's events up to its head when it starts, in seq order, read 500 at a time as the file is written. Each export is recorded in the chain it exported as `audit.exported`, with `from`, `until`, `action`, `format` and `rows` in its details, before the file is written, so there's no export without its record. Store exports on a private disk: they have every field, details included.

- **CSV** has a header row: `id, seq, created_at, action, actor_type, actor_id, subject_type, subject_id, from_state, to_state, details, prev_hash, hash, actor_name`, with `details` as JSON. A cell that starts with `=`, `+`, `-`, `@`, a tab or a CR gets a `'` before it, so a spreadsheet shows it rather than runs it. CSV is for reading: it can't tell an empty text from none.
- **JSON Lines** have an event a line, with those keys and `organization_id`, exactly as the hash has them. Each line checks offline with any RFC 8785 library: drop `hash`, canonicalize, and compare the SHA-256.

`laravel audit:export --from=2027-01-01 --to=2027-03-31 [--organization=acme|--platform] [--action=..] [--format=csv|json] [--disk=local] [--path=..]` exports one chain, from the first day to the last in UTC, as `between_days` reads them, to `exports/audit-{chain}-{from}-{to}.csv` (or `.jsonl`) on the disk. With the `organization` feature it needs `--organization` or `--platform`. Its record names the actor `{user}@cli`, as the operating system names the user.

A download is read after the handler returns. With row-level security on the package's tables, which holds a request's queries to its transaction, `download` is `Error::DownloadUnderRowLevelSecurity` before anything is recorded or sent: store the export and send the file instead, `storage::disk(..)?.download(path)`.

## Import and backfill

```rust,no_run
# use laravel_audit_chain::{Chain, ImportedEvent};
# struct Row { id: laravel::str::Uuid, at: laravel::time::Timestamp, kind: String, member: String, details: serde_json::Value }
# async fn example(legacy: Vec<Row>) -> laravel::Result<()> {
let chain = Chain::current();
let imported = chain
    .import(legacy.into_iter().map(|row| {
        ImportedEvent::new(row.kind)
            .id(row.id)                      // kept, else a new UUIDv7
            .at(row.at)                      // kept, to the second
            .by_system("legacy")
            .subject("member", row.member)
            .with(row.details)
    }))
    .await?;                                 // unchained, in one transaction
let chained = chain.backfill().await?;       // after the head, in time order
// laravel audit:backfill [--organization=acme] [--platform]
# Ok(()) }
```

- **Imported events are unchained** until a backfill: no seq or hash, no lock taken. An import is all or nothing: an event that can't be recorded, or an ID that's there already, refuses the whole call, the second as `Error::IdTaken` naming the ID, a `409`. Verify counts them as `unchained`, which isn't a problem, and reading, exports and sinks leave them out.
- **The backfill chains them after the head,** oldest first by their time, then in the order they were imported in, across imports too, whatever their IDs: after every event the chain has, so seq order isn't time order across the two. Imports that run at once keep each their own order.
- **Under the head's lock, 500 a transaction:** live appends on other servers wait for a batch and go on after it, two backfills take turns, and a second run chains nothing. A chain whose head is gone refuses with `HeadMissing`, as an append does. It dispatches no `AuditRecorded` for the imported events.
- **Each batch is followed by `audit.backfilled`,** by the system `backfill`, with the first and last seq it chained as `from` and `to`: an imported event reads as a live one, with its own time, so the chain says which events came from another log.
- **Whoever can write the table can import:** an unchained row is anyone's until it's chained, so run the backfill straight after your import, and check its count is the import's.
- **The database allows the stamp once:** the trigger lets an unchained row take its seq and hashes, and refuses any change after.

## Events

```rust,no_run
use laravel::event::{Event, listener};
use laravel_audit_chain::events::ChainBroken;

pub struct PageOperations;

#[listener(queued)]
impl PageOperations {
    async fn handle(event: Event<ChainBroken>) -> laravel::Result<()> {
        // chain event.organization_id has event.problems problems, the first event.first:
        // mail or Slack the on-call engineer
        Ok(())
    }
}
```

| Event | Fields, with `organization_id` | When |
| --- | --- | --- |
| `AuditRecorded` | `event_id`, `seq` | Every append, inside its transaction |
| `ChainBroken` | `problems` (how many), `first` (the first, as JSON) | `audit:verify` finds a broken chain, or can't verify one: `problems` 0 and `first` `{"problem": "unverified"}` |
| `ChainAnchored` | `seq`, `path` | `chain.anchor()` writes an anchor |
| `SinkOutOfSync` | `sink`, `shipped`, `held` | `audit:reconcile` finds a sink out of sync, or a day behind |

- **They're in `laravel_audit_chain::events`,** and carry IDs and counts, never an event's details, so they're safe to queue.
- **Each runs its listeners as it's dispatched** (`#[event(at_dispatch)]`). `AuditRecorded`'s run inside the append's transaction, under the head's lock, where a listener's error undoes the append: queue what's slow. A queued listener's job is pushed once the transaction commits.
- **With the `organization` feature,** they're dispatched inside the chain's organization, so a queued listener with laravel-organization's `InOrganization` as its `middleware` runs there.

## When a call is refused

A refusal is a `laravel_audit_chain::Error` inside the `laravel::Error` the call returns, so a handler that returns it with `?` answers its status, and `Error::from_laravel` gets it back to match on. To a JSON request, the provider renders it as `{"message": "..", "code": "audit.invalid_event"}`, with a `"hint"` for the developer while `APP_DEBUG` is on; `error.hint()` gives it too.

```rust,no_run
# use laravel_audit_chain::prelude::*;
# async fn example(name: String) -> laravel::Result<()> {
match audit(name).by_system("importer").await {
    Ok(event) => { /* recorded */ }
    Err(error) if matches!(Error::from_laravel(&error), Some(Error::InvalidEvent { .. })) => { /* fix the input */ }
    Err(error) => return Err(error),
}
# Ok(()) }
```

| Error | Status | Code | When |
| --- | --- | --- | --- |
| `HeadMissing` | 500 | `audit.head_missing` | The chain has events and no head: an append or a backfill fails closed rather than start it over |
| `InvalidEvent` | 422 | `audit.invalid_event` | An event that can't be recorded as it is: its `reason`, and the hint what to do |
| `IdTaken` | 409 | `audit.id_taken` | An imported event's ID is another event's, as when an import runs again: nothing of the import is recorded |
| `UnreadableAnchor` | 500 | `audit.unreadable_anchor` | Verify can't read an anchor file: its message names it, and the hint says how to restore it |
| `DownloadUnderRowLevelSecurity` | 500 | `audit.download_under_row_level_security` | `download` with row-level security on the package's tables: store the export and send the file |
| `NoAnchorDisk` | 500 | `audit.no_anchor_disk` | `chain.anchor()` with no anchor disk set |
| `UnknownSink` | 500 | `audit.unknown_sink` | `--sink` names no sink |
| `Sink` | 502 | `audit.sink` | A sink failed: its message names the sink, and its `reason` is for logs |

With the `organization` feature, the current chain outside an organization is laravel-organization's `NoCurrentOrganization`.

## Organizations

With the `organization` feature, each laravel-organization `Organization` has a chain of its own, beside the application's.

```rust,no_run
# #[cfg(feature = "organization")]
# fn example(tenant_migrations: laravel::db::Migrations) {
// src/app.rs, with a database for each organization: its chain is in its database
let isolation = laravel_organization::DatabasePerOrganization::new()
    .migrations(tenant_migrations)
    .migrations(laravel_audit_chain::migrations());
# }
```

```rust,no_run
// database/migrations/2027_01_01_000000_secure_audit_chain_tables.rs: in a shared database, on PostgreSQL
# #[cfg(feature = "organization")]
pub async fn migrate(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
    laravel_audit_chain::enable_row_level_security(tx).await
}
```

- **The current chain is the current organization's:** in a request behind `IdentifyOrganization`, a job with `InOrganization`, or `organization.execute(..)`. Outside one, `audit()` fails with `NoCurrentOrganization`, so a job that forgot its organization can't put a tenant's event in the application's chain.
- **`Chain::platform()` is the application's chain** from anywhere: on the central connection, inside `rls::bypass`, in a transaction of its own there, so with a database each it doesn't commit with the organization's writes.
- **With a database each,** an organization's chain is in its database, from the migrations above, and the application's in the central one.
- **In a shared database,** the chains share the tables, apart by `organization_id`, which every query of the package names. They aren't laravel-organization scoped models, as its purge would delete their rows, which the triggers refuse, so its `rls::enable` doesn't take them: `enable_row_level_security` gives them the same policy, and does nothing on MySQL and SQLite. Put `row_level_security()` on laravel-organization's provider too.
- **The commands** run the application's chain, then every organization's, trashed ones too, each inside it: `--organization=acme` (a slug or an ID) for one, `--platform` for the application's alone. One organization's failure doesn't stop the others, and the command exits 1, naming it.
- **A purge** in a shared database takes the chain with it: on `OrganizationPurged`, the application's chain records `audit.chain_purged` on the organization, with the chain's final `seq` and `hash` and its count of `events`, and the chain's events, cursors and head are deleted, in one transaction. With a database each, the chain goes with the database: its last anchor and the sinks' copies are what's left.
- **Exports:** laravel-organization's `export()` doesn't have the chain; `audit:export --organization=acme` does.

## Many servers at once

- **Appends to one chain take turns** on its head row: `SELECT .. FOR UPDATE` on PostgreSQL and MySQL, and the write lock SQLite takes as the transaction begins. Each takes the next seq, none skipped or shared, and `unique (organization_id, seq)` refuses a fork should a lock ever fail. A chain's first two appends at once both insert its head; one waits for the other's.
- **A backfill chains its batches under the same lock,** so it and live appends interleave by batch.
- **Shipping servers share one cursor** per sink and chain, which only moves forward, and a sink holds each event once.
- **Verify, anchor and export** read the head first and go no further than it, so they run beside appends. The schedule runs each command on one server.
- **`tests/distributed.rs`** races these on three servers at once, every part together too, on SQLite, PostgreSQL 16 (as a role without `BYPASSRLS`) and MySQL 8.4, as CI does.

## What it catches

| Attack | Stopped by | Caught by |
| --- | --- | --- |
| A chained event changed | A trigger refuses the UPDATE, on all three databases | `Altered`; with its hash recomputed, `BrokenLink` at the next event, or `HeadMismatch` at the last |
| Events swapped, or one inserted in the middle | The trigger; `unique (organization_id, seq)` | `Altered` (the seq is hashed), `BrokenLink`, `Missing` |
| Events deleted from the middle | A trigger refuses the DELETE | `Missing` and `BrokenLink` |
| The tail cut | The DELETE trigger | `Missing` up to the head's seq, and `HeadMismatch` |
| The tail cut and the head set back | A trigger refuses a head that doesn't move forward | `BehindAnchor` |
| The head deleted | The DELETE trigger | `HeadMissing`; the next append fails closed with `Error::HeadMissing` |
| Events added past the head | Nothing | `PastHead` |
| An event added before seq 1 | Nothing | `BeforeFirst` |
| The head moved forward with a forged hash | Nothing: the trigger lets a head move forward | `Missing` and `HeadMismatch` |
| The whole chain rewritten, triggers dropped and every hash and the head recomputed | Nothing in the database | `AnchorMismatch` at every anchor from the rewrite on, those anchored after it aside; shipping refuses to carry on from it, and reconcile finds the sink's hash differs |
| An anchor added to the disk for a rewritten chain | Object Lock keeps the earlier anchors | `AnchorMismatch` at the earlier anchors |
| Shipping stopped, by the sink or the schedule | Nothing | Reconcile, a day on |
| A row or an anchor file made unreadable, to stop verify | Nothing | `ChainBroken`, as `unverified` |
| A whole chain deleted, head and all | The DELETE trigger | `BehindAnchor`; reconcile finds the sink holding events the database doesn't |
| An event in another organization's chain | `audit()` fails closed outside an organization; every query names `organization_id`; row-level security | `Altered`, if a row is moved between chains |
| Numbers that hash the same but differ (integers past 2^53) | `InvalidEvent` | |

What it doesn't do:

- **The triggers stop mistakes, not a database owner,** who can drop them, nor anyone with the application's credentials: a purge's marker is a row they can write, which lets DELETE through. Anchors and sinks are the evidence against them. Without either, a chain proves only that it's consistent with itself.
- **Each anchor proves everything before it,** as its hash commits to every event up to its seq. Events after the latest are only consistent with themselves until the next anchor.
- **A sink is evidence while it's honest:** reconcile believes its count and hashes, so keep its credentials from whoever owns the database.
- **TRUNCATE and DROP skip row triggers.** PostgreSQL could refuse TRUNCATE; MySQL and SQLite can't, so none does, and the head and the anchor catch it.
- **The application's chain from inside an organization** runs on the central connection in a transaction of its own: with a database each, it can't commit with the organization's writes.

## How it's hashed

Each event's `hash` is the SHA-256, as hex, of its other fields as [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785) canonical JSON: `action`, `actor_id`, `actor_type`, `created_at` (to the second, as `2027-01-04T09:00:00Z`), `details`, `from_state`, `id`, `organization_id`, `prev_hash`, `seq`, `subject_id`, `subject_type` and `to_state`, and `actor_name` for an event that has one, left out, not `null`, for one that hasn't. `prev_hash` is the hash of the event before it, 64 zeros for the first, so an exported line is checked with any JCS library: drop `hash`, canonicalize, hash. The details are hashed as they're stored, and integers in them past ±(2^53 − 1) are refused, as JCS reads numbers as doubles.

## Test your app

```rust,no_run
# use laravel_audit_chain::prelude::*;
# use laravel_audit_chain::events::ChainAnchored;
# use laravel_audit_chain::sinks::{self, FakeSink};
# use laravel::testing::prelude::*;
# fn configure() -> laravel::foundation::ApplicationBuilder { laravel::Application::configure() }
// src/testing.rs: the application your tests get, with the fake in its container
pub fn create() -> Application {
    let sink = sinks::fake();                      // keeps what it's shipped, in memory
    let provider = AuditChainServiceProvider::new().anchor_disk("anchors").sink(sink.clone());
    configure()
        .with_providers(|providers| {
            providers.add(provider);
        })
        .with_services(move |app| {
            app.instance(sink);
        })
        .create()
}

// A #[laravel::test], before anything reads the disk
# async fn example(app: Application) -> laravel::Result<()> {
let sink = app.resolve::<FakeSink>().await;        // the provider's, as clones share what it holds
let anchors = laravel::storage::fake("anchors")?;
let events = laravel::event::fake();
audit("document.signed").by_system("tests").await?;
Chain::current().anchor().await?;
Chain::current().ship().await?;
assert_eq!(sink.events().len(), 1);
assert_eq!(sink.anchors().len(), 1);
events.assert_dispatched::<ChainAnchored>();
# Ok(()) }
```

- **`sinks::fake()`** holds each event once, as a sink should, and `sink.refuse(event.id)` makes it refuse that event the next time it's shipped. `.named("archive")` gives a second one cursors of its own. Its clones share what it holds, so the one in the container is the provider's.
- **The package reads `laravel::now()`,** so `app.travel_to(..)` moves when events are recorded.
- **`laravel::event::fake()`** records the events and runs none of your listeners.

## Not supported yet

- Pruning old events: a chain is kept whole. Retention past a date would need a signed checkpoint to verify from.
- Named chains beyond the organizations' and the application's.
- Deferred chaining, recorded unchained and chained in a job, for very high write rates.
- Verifying an export file offline from a command (`audit:verify --file`): the JSON Lines have what it needs.
- Importing laravel-organization's `organization_audit` rows into the chain.
- Sinks other than Elastic, which the `Sink` trait makes a small addition, such as one for an NDJSON HTTP endpoint.
- A model observer that records model changes on its own, as owen-it/laravel-auditing does: record the actions that matter.
- A download under row-level security: store the export and send the file.

## Testing the crate

`cargo test --all-features --features laravel/database-sqlite` runs everything on SQLite. [docs/api.md](docs/api.md#testing-the-crate) says how to run it on PostgreSQL and MySQL, as CI does.

## License

MIT
