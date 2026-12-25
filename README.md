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

## Verifying

```rust,no_run
# use laravel_audit_chain::prelude::*;
# async fn example() -> laravel::Result<()> {
let report = Chain::current().verify().await?;
for problem in &report.problems {
    eprintln!("{problem}");                        // seq 7 (0190..): its hash isn't its fields'
}
# Ok(()) }
```

Verify reads the chain's head, then walks from seq 1 to the head's in batches of 1,000, recomputing each event's hash and checking its link to the one before and its place. Events appended meanwhile wait for the next run. Then it reads the latest anchor, the highest seq and the head again, and lists the first 100 problems:

- `Altered`: an event's hash isn't its fields'. `BrokenLink`: its `prev_hash` isn't the hash before it. `Missing { from, to }`: seqs no event has.
- `HeadMismatch`: the chain doesn't end where its head says. `PastHead`: events are chained past it. `HeadMissing`: the chain has events and no head.
- `AnchorMismatch`: the latest anchor's hash isn't the chain's at its seq, so the chain was rewritten. `BehindAnchor`: the latest anchor is past the head, so the chain was cut and its head set back, or deleted.

`report.unchained` counts imported events not chained yet, which aren't a problem, and `report.anchor` is the anchor the chain was checked against.

`laravel audit:verify [--organization=acme] [--platform]` runs daily at 04:30 on one server. It prints a line for each chain, such as ``[Acme (`acme`)] intact: 120 events verified, anchored at seq 118.``, and each problem of a broken one, and exits 1 if any chain is broken or can't be read. For each broken chain it dispatches `ChainBroken { organization_id, problems, first }`, inside the chain's organization: listen to it to alert operations.

## Anchors

```rust,no_run
# use laravel_audit_chain::prelude::*;
# async fn example(providers: &mut laravel::foundation::Providers) -> laravel::Result<()> {
// Setup: src/app.rs, or AUDIT_ANCHOR_DISK=audit-anchors
providers.add(AuditChainServiceProvider::new().anchor_disk("audit-anchors"));

let anchor = Chain::current().anchor().await?;    // None for a chain with no events yet
// laravel audit:anchor [--organization acme] [--platform]
# Ok(()) }
```

An anchor is a chain's head written out of the database's reach: its seq, its hash, its last event's ID and when it was anchored, as JSON in `audit-anchors/{organization_id}/{seq:020}.json` on the anchor disk. It's then sent to each sink, and `ChainAnchored` is dispatched. At a head that's anchored already, nothing is written, and the anchor in the file is returned. `audit:anchor` runs daily at 04:45 on one server when a disk is set; without one, it warns and succeeds.

With a disk set, verify checks the chain against its latest anchor, the file with the highest seq. Its hash commits to every event up to its seq, so a rewrite of the database, every hash and the head recomputed to match, still doesn't match it. Events after it are only consistent with themselves until the next anchor.

The disk should be one the application can write to and not delete from or overwrite: an S3 bucket with Object Lock, through laravel-rust's `s3` feature, with an IAM policy that allows `s3:PutObject`, `s3:GetObject` and `s3:ListBucket` alone. Then whoever owns the database still can't change what was anchored.

## Exports

```rust,no_run
# use laravel_audit_chain::prelude::*;
# use laravel::time::Timestamp;
# async fn example(member: impl laravel::model::Model, from: Timestamp, until: Timestamp) -> laravel::Result<()> {
let rows = Chain::current()
    .export()
    .between(from, until)                          // both included; every event without it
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

An export has the chain's events up to its head when it starts, in seq order, read 500 at a time. Each export is recorded in the chain it exported as `audit.exported`, with `from`, `until`, `action`, `format` and `rows` in its details.

- **CSV** has a header row: `id, seq, created_at, action, actor_type, actor_id, subject_type, subject_id, from_state, to_state, details, prev_hash, hash`, with `details` as JSON. A cell that starts with `=`, `+`, `-`, `@`, a tab or a CR gets a `'` before it, so a spreadsheet shows it rather than runs it.
- **JSON Lines** have an event a line, with those keys and `organization_id`, exactly as the hash has them. Each line checks offline with any RFC 8785 library: drop `hash`, canonicalize, and compare the SHA-256.

`laravel audit:export --from=2027-01-01 --to=2027-03-31 [--organization=acme|--platform] [--action=..] [--format=csv|json] [--disk=local] [--path=..]` exports one chain, from the first day to the last in the application's time zone, to `exports/audit-{chain}-{from}-{to}.csv` (or `.jsonl`) on the disk. Its record names the actor `{user}@cli`, as the operating system names the user.

A download is read after the handler returns. With laravel-organization's row-level security, which holds a request's queries to its transaction, store the export and send the file instead.

## How it's hashed

Each event's `hash` is the SHA-256, as hex, of its other columns as [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785) canonical JSON: `action`, `actor_id`, `actor_type`, `created_at` (to the second, as `2027-01-04T09:00:00Z`), `details`, `from_state`, `id`, `organization_id`, `prev_hash`, `seq`, `subject_id`, `subject_type` and `to_state`. `prev_hash` is the hash of the event before it, 64 zeros for the first, so an exported line is checked with any JCS library: drop `hash`, canonicalize, hash. Integers in details past ±(2^53 − 1) are refused, as JCS reads numbers as doubles: store them as strings.

## What it catches

- **A changed event**, its hash recomputed or not, and **swapped or deleted events**: verify recomputes every hash and checks every link and place.
- **A cut tail**: the head no longer matches. **A head set back**: events are chained past it.
- **The database refuses** to change a chained event, delete one, or set a head back, on all three databases, through triggers. They stop mistakes and stray statements; someone who owns the database can drop them, and the anchors and sinks of the coming steps are what catch a rewrite.
- **Appends on many servers** take turns on the chain's head row, and a unique `(organization_id, seq)` refuses a fork.

## License

MIT
