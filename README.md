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

## Reading the log

```rust,no_run
# use laravel_audit_chain::prelude::*;
# #[laravel::model::model] pub struct User { pub id: u64 }
# #[laravel::model::model] pub struct Request { pub id: laravel::str::Uuid }
# async fn example(member: User, request: Request, from: laravel::time::Timestamp, until: laravel::time::Timestamp, id: laravel::str::Uuid) -> laravel::Result<()> {
let chain = Chain::current();
let trail = chain.events().on(&request).latest().paginate(20).await?;   // a model's trail, newest first
let approved = chain.events().by(&member).action("request.approved").between(from, until).get().await?;

if let Some(event) = chain.events().find(id).await? {                   // Option<AuditEvent>
    let theirs = event.actor_is(&member);
    let actor: Option<User> = event.find_actor_in(User::query()).await?; // the model back
}
# Ok(()) }
```

- **Filters:** `by(&model)` or `by_system(name)`, `on(&model)` or `subject(type, id)`, `action(..)`, `between(from, until)` with both ends included, and `after_seq(n)`. **Order:** `oldest()`, the default, or `latest()`, by seq. Then `get()` (with `limit(n)`), `first()`, `find(id)` or `paginate(per_page)`, which reads the request's `page`.
- **The chained events:** an imported one shows once it's backfilled. The chain is the one `events()` was called on, so an organization reads its own.
- **The models back:** `find_actor_in(query)` and `find_subject_in(query)` read them with the query you read that model with, `Member::scoped()` for a laravel-organization scoped model, which finds it in the current organization alone. `None` for the system, another kind of model, or one that's gone.

## Importing and backfilling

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
// laravel audit:backfill [--organization acme] [--platform]
# Ok(()) }
```

- **Imported events are unchained** until a backfill: no seq or hash, no lock taken. An import is all or nothing: an event that can't be recorded, or an ID that's there already, refuses the whole call. Verify counts them as `unchained`, which isn't a problem, and reading leaves them out.
- **The backfill chains them after the head,** oldest first by their time, then their ID: after every event the chain has, so seq order isn't time order across the two. Events of the same second go in ID order, so give them IDs that sort to keep the other log's order.
- **Under the head's lock, 500 a transaction:** live appends on other servers wait for a batch and go on after it, two backfills take turns, and a second run chains nothing. A chain whose head is gone refuses with `HeadMissing`, as an append does. It dispatches no `AuditRecorded`.
- **The database allows the stamp once:** the trigger lets an unchained row take its seq and hashes, and refuses any change after.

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
- **In a shared database,** the chains share the tables, apart by `organization_id`, which every query of the package names. They aren't laravel-organization scoped models, as its purge would delete their rows, which the triggers refuse, so its `rls::enable` doesn't take them: `enable_row_level_security` gives them the same policy. Put `row_level_security()` on laravel-organization's provider too.
- **The commands** run the application's chain, then every organization's, trashed ones too, each inside it: `--organization acme` (a slug or an ID) for one, `--platform` for the application's alone. One organization's failure doesn't stop the others, and the command exits 1, naming it.
- **A purge** in a shared database takes the chain with it: on `OrganizationPurged`, the application's chain records `audit.chain_purged` on the organization, with the chain's final `seq` and `hash` and its count of `events`, and the chain's events, cursors and head are deleted, in one transaction. With a database each, the chain goes with the database: its last anchor and the sinks' copies are what's left.

## How it's hashed

Each event's `hash` is the SHA-256, as hex, of its other columns as [RFC 8785](https://www.rfc-editor.org/rfc/rfc8785) canonical JSON: `action`, `actor_id`, `actor_type`, `created_at` (to the second, as `2027-01-04T09:00:00Z`), `details`, `from_state`, `id`, `organization_id`, `prev_hash`, `seq`, `subject_id`, `subject_type` and `to_state`. `prev_hash` is the hash of the event before it, 64 zeros for the first, so an exported line is checked with any JCS library: drop `hash`, canonicalize, hash. Integers in details past ±(2^53 − 1) are refused, as JCS reads numbers as doubles: store them as strings.

## What it catches

- **A changed event**, its hash recomputed or not, and **swapped or deleted events**: verify recomputes every hash and checks every link and place.
- **A cut tail**: the head no longer matches. **A head set back**: events are chained past it.
- **The database refuses** to change a chained event, delete one, or set a head back, on all three databases, through triggers. They stop mistakes and stray statements; someone who owns the database can drop them, and the anchors and sinks of the coming steps are what catch a rewrite.
- **Appends on many servers** take turns on the chain's head row, and a unique `(organization_id, seq)` refuses a fork.

## License

MIT
