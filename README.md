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

## License

MIT
