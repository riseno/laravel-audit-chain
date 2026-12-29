# Changelog

## 0.4.0

Released on 2026-12-29.

`Events::page(n)` picks the page `paginate` reads, for code that has the number itself, such as a server function. Without it, `paginate` reads the request's `page` as before. No migrations, and the hash is unchanged.

### Upgrading

Set `laravel-audit-chain = "0.4"`.

## 0.3.0

Released on 2026-12-27, for `laravel-rust` 0.7.0 and laravel-organization 0.6.

For `laravel-rust` 0.7.0, skipping 0.6. 0.2.x stays the line for `laravel-rust` 0.5.0. No migrations, and the package's API is unchanged: it built on 0.7.0 as it was. The hash is unchanged, so existing chains verify.

- Requires `laravel-rust` 0.7.0 and, with the `organization` feature, laravel-organization 0.6.

### Upgrading

Move the application to `laravel-rust` 0.7.0 with its upgrade guide, its 0.6.0 section first, and laravel-organization 0.6, and set `laravel-audit-chain = "0.3"`.

## 0.2.0

Released on 2026-12-27, for the same `laravel-rust` and `laravel-organization` versions as 0.1.0.

**Upgrading:** run `laravel migrate`, for each organization's database too, which adds `audit_chain_events.actor_name`. Upgrade every server before recording with `by_actor`: 0.1.0 doesn't hash the name, so its verify reports such an event as altered. Run `audit:sink-setup` again to index `actor_name` in Elastic. CSV exports gain a last `actor_name` column.

Named people as actors.

- `by_actor(Actor::new("operator", "Sam"))`, with `.id(..)` where there is one, on `PendingEvent`, `ImportedEvent`, `Events` and `Export`, for people the application has no model of. Until now they could only be recorded as `system`.
- `AuditEvent` has `actor_name`, in JSON Lines when there is one and in a new last CSV column. It's hashed only when present, so chains written by 0.1.0 verify unchanged.

## 0.1.0

Released on 2026-12-25, for `laravel-rust` 0.5.0 and laravel-organization 0.5.

The first version, for Laravel Rust 0.5, on SQLite, PostgreSQL and MySQL. The [README](README.md) shows each part and [docs/api.md](docs/api.md) lists every item.

- Recording: `audit(action)` and `Chain::current()`/`Chain::platform()` with `.by(&model)` or `.by_system(..)`, `.on(&model)` or `.subject(..)`, `.from(..)`, `.to(..)` and `.with(json)`, for any model with any key. Events are validated before anything is written (`InvalidEvent`), timed to the second, and appended under the chain head's lock, inside the caller's transaction when there is one.
- The hash: SHA-256 of the event without its `hash` as RFC 8785 canonical JSON, `prev_hash`, the chain and the seq included, so an exported JSON line checks with any JCS library. Integers past ±(2^53 − 1) and NULs are refused.
- Triggers on all three databases refuse an UPDATE of a chained event, a DELETE but for a chain's purge, and a head that doesn't move forward.
- Verify (`chain.verify()`, `audit:verify` daily): every hash, link and place, events before seq 1, the head where the chain ends, events past it, and every anchor up to the head, as `Problem`s, up to 100; `ChainBroken` for a broken chain, and for one that couldn't be verified.
- Reading: `chain.events()` with `by`, `by_system`, `on`, `subject`, `action`, `between` (both ends included), `between_days` (whole days in UTC), `after_seq`, `oldest`/`latest`, `limit`, `get`, `first`, `find` and `paginate`; `AuditEvent::actor_is`, `subject_is`, `find_actor_in` and `find_subject_in`; `chain.head()`.
- Import and backfill: `chain.import(..)` of `ImportedEvent`s with their own IDs and times, unchained, all or none (a taken ID is `IdTaken`, a `409`), and `chain.backfill()`/`audit:backfill`, which chains them after the head in time order, events of one second in the order they were imported in, 500 a transaction under the head's lock, each batch recorded as `audit.backfilled`.
- Anchors: `chain.anchor()`/`audit:anchor` (daily with a disk) write the head to `audit-anchors/{organization_id}/{seq}.json` on the anchor disk (`anchor_disk(..)` or `AUDIT_ANCHOR_DISK`) and send it to each sink, once a head; `ChainAnchored`.
- Exports: `chain.export()` as CSV, formula-safe, or JSON Lines, by range (`between`, `between_days`) and action, stored on a disk or downloaded, recorded in the chain as `audit.exported` before it's written; a download under row-level security is refused before it starts; `audit:export`.
- Sinks: the `Sink` trait, `ElasticSink` (`from_env()` reading the application's environment, a data stream, `_bulk` creates by UUID, its lifecycle policy, keeping events for good unless a retention is set, and index template through `audit:sink-setup`), and `sinks::fake()` for tests. `chain.ship()`/`audit:ship` (hourly) from a cursor per sink and chain, carrying on only from the hash the sink holds, and an event it holds already stored only with the same hash; `chain.reconcile()`/`audit:reconcile` (daily) by count, the last event's hash and a day's stall, with `SinkOutOfSync`.
- Events carrying IDs and counts alone: `AuditRecorded`, `ChainBroken`, `ChainAnchored` and `SinkOutOfSync`.
- Refusals as `laravel_audit_chain::Error`, each with its status, a short message, a stable `code()` and a developer's `hint()` that says what to do next, rendered as JSON by the provider. The commands print the hint, and their reports of a broken chain or a sink out of sync end with the next step.
- The `organization` feature: a chain per laravel-organization organization that fails closed outside one, the application's chain on the central connection, a database for each organization through `migrations()`, row-level security in a shared database through `enable_row_level_security`, the chain purged with its organization, and `--organization`/`--platform` on every command.
- Appends, backfills, ships, anchors, verifies and exports on many servers at once, raced in the tests on three servers on all three databases.
