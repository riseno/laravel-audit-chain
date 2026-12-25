# laravel-audit-chain API reference

Every public item, by type. Async calls return `laravel::Result<..>`; the package's refusals are an [`Error`](#error) inside it. Instants are `laravel::time::Timestamp`, IDs `laravel::str::Uuid`, and a chain's ID is `organization_id: i64`, `0` for the application's. Any model is a `laravel::model::Model`, named by its morph name and its key as text.

## Setup

| Item | What it does |
| --- | --- |
| `AuditChainServiceProvider::new()` | Registers the `audit_chain_*` migrations, the commands and their [schedule](#commands), the purge listener with the `organization` feature, and the JSON body of an [`Error`](#error) |
| `.anchor_disk(name)` | The disk anchors are written to, else `AUDIT_ANCHOR_DISK`, else none: ideally a bucket with Object Lock. With one, `audit:anchor` is scheduled and verify checks the latest anchor |
| `.sink(sink)` | A [`Sink`](#sinks) the chains are shipped to, as many as you add. With one, `audit:ship` and `audit:reconcile` are scheduled |
| `migrations()` | The package's migrations, which the provider registers, for laravel-organization's `DatabasePerOrganization::migrations(..)`, so each organization's database has the tables |
| `TABLES` | `["audit_chain_events", "audit_chain_heads", "audit_chain_cursors", "audit_chain_purges"]` |
| `enable_row_level_security(tx)` | `organization` feature: laravel-organization's row-level security policy on each of `TABLES`, for an application's migration in a shared database on PostgreSQL; nothing on MySQL and SQLite. It makes laravel-organization's `laravel_organization_id` function when it's missing, and may run again |
| `audit(action)` | `Chain::current().record(action)`: a [`PendingEvent`](#pendingevent) |
| `async_trait` | The `async-trait` macro, re-exported for an `impl Sink` |
| `prelude::*` | `AuditChainServiceProvider`, `AuditEvent`, `Chain`, `Error`, `audit` |

## `Chain`

An audit chain, `Copy`: resolved when it's used, in the organization current then.

| Method | Returns |
| --- | --- |
| `Chain::current()` | The current chain: the current organization's with the `organization` feature, which is `NoCurrentOrganization` outside one, else the application's |
| `Chain::platform()` | The application's chain, from anywhere: on laravel-organization's central connection and inside `rls::bypass` with the feature |
| `record(action)` | [`PendingEvent`](#pendingevent); await it for the [`AuditEvent`](#auditevent) |
| `head()` | `Option<Head>`: `None` before the chain's first event |
| `verify()` | [`Verification`](#verification) |
| `events()` | [`Events`](#events): the chained events, oldest first |
| `import(events)` | `u64`, how many [`ImportedEvent`](#importedevent)s it imported, unchained, in one transaction: all of them, or none when one can't be recorded or its ID is taken |
| `backfill()` | `u64`, how many imported events it chained: after the head, by `(created_at, id)`, 500 a transaction under the head's lock. `HeadMissing` for a chain whose head is gone |
| `anchor()` | `Option<Anchor>`: the head written to the anchor disk and sent to each sink, `None` for a chain with no events. At an anchored head it writes nothing and returns that anchor. `NoAnchorDisk` without a disk |
| `export()` | [`Export`](#export) |
| `ship()` | `Vec<Shipped>`, one per sink: see [Sinks](#sinks). Each sink is shipped to, then the first sink's error is returned, if any |
| `reconcile()` | `Vec<Reconciliation>`, one per sink |

## `PendingEvent`

An event being recorded: await it to append it. Its setters take `self`.

| Method | Sets |
| --- | --- |
| `.by(&model)` | The actor: the model's morph name and key |
| `.by_system(name)` | The actor `system` and `name`, such as `scheduler` or `ops@cli` |
| `.on(&model)` | The subject: the model's morph name and key |
| `.subject(type, id)` | A subject that's no model, such as `("connector", "aws")` |
| `.from(state)`, `.to(state)` | The subject's state before and after |
| `.with(json)` | Details, any `serde_json::Value` |

Awaited, it validates (`InvalidEvent`: an action of 1 to 100 characters, types and states up to 100, IDs up to 255, no NUL, no integer in details past ±(2^53 − 1)), then in `transaction_with_attempts(5, ..)` locks the head, making a genesis head for a new chain, takes the next seq, hashes, inserts, moves the head and dispatches `AuditRecorded`. Inside the caller's transaction it's a savepoint, and commits or rolls back with it. A genesis head over chained events fails closed with `HeadMissing`.

## `AuditEvent`

An event, `Serialize` and `Deserialize`, read-only. Fields: `id: Uuid`, `organization_id: i64`, `seq: Option<i64>` (`None` while imported and unchained), `action: String`, `actor_type`, `actor_id`, `subject_type`, `subject_id`, `from_state`, `to_state: Option<String>`, `details: Option<Value>`, `prev_hash`, `hash: Option<String>`, `created_at: Timestamp` (to the second). Its JSON is what's hashed, with `hash` too.

| Method | Returns |
| --- | --- |
| `actor_is(&model)`, `subject_is(&model)` | `bool`: whether that model did it, or it was done to that model |
| `find_actor_in(query)`, `find_subject_in(query)` | `Option<M>`: the model, read with `query`, a `laravel::db::Builder<M>`, such as `Member::scoped()` for a laravel-organization scoped model or `User::query()`. `None` for the system, another kind of model, or one that's gone or out of the query's reach; only the model whose key is exactly the ID |

## `Head`

A chain's head: `organization_id`, `seq: i64` (the last event's place), `hash: String` (the last event's hash), `last_event_id: Option<Uuid>`, `updated_at`.

## `Events`

A chain's chained events, from [`Chain::events`](#chain). Filters and order take `self`.

| Method | Does |
| --- | --- |
| `.by(&model)`, `.by_system(name)` | Those that actor did |
| `.on(&model)`, `.subject(type, id)` | Those done to that subject |
| `.action(action)` | Those of one action |
| `.between(from, until)` | Those recorded from `from` to `until`, both included |
| `.after_seq(seq)` | Those after `seq` |
| `.oldest()`, `.latest()` | By seq, oldest first (the default) or newest first |
| `.limit(n)` | At most `n`, for `get` |
| `.get()` | `Vec<AuditEvent>` |
| `.first()` | `Option<AuditEvent>`: the first in the order |
| `.find(id)` | `Option<AuditEvent>`, if it's one of them |
| `.paginate(per_page)` | `laravel::pagination::Paginator<AuditEvent>`, from the request's `page` |

## `Verification`

What `verify()` found, `Serialize`: `organization_id`, `checked: u64` (the events walked), `unchained: u64` (imported events not yet chained, not a problem), `head: Option<Head>` (the head walked to), `anchor: Option<Anchor>` (the latest anchor checked against, `None` without a disk or before the first), `problems: Vec<Problem>` (in chain order, the first 100). `is_intact()` is `problems.is_empty()`.

### `Problem`

`Serialize` as `{"problem": "altered", ..fields}`, and `Display` as a line for a command's output.

| Variant | Means |
| --- | --- |
| `HeadMissing { events }` | The chain has `events` chained events and no head row |
| `Missing { from, to }` | No event has the seqs `from` to `to`, before the head's |
| `BrokenLink { seq, id }` | Its `prev_hash` isn't the hash of the event before it |
| `Altered { seq, id }` | Its stored hash isn't its fields' |
| `HeadMismatch { seq, hash }` | The head names a seq and hash the chain doesn't end with |
| `PastHead { last, head }` | Events are chained to `last`, past the head's `head` |
| `AnchorMismatch { seq, anchored, found }` | The latest anchor's hash isn't the chain's at its seq (`found`, `None` for no event there) |
| `BehindAnchor { head, anchored }` | The latest anchor is past the head (`0` for a chain with no head) |

The walk reads the head, then seq 1 to the head's in batches of 1,000; then the latest anchor, the highest seq and the head again. A head that's missing at the first read and there at the second is a chain started meanwhile, not `HeadMissing`.

## `Anchor`

A chain's head written out of the database's reach, `Serialize` and `Deserialize`, as the anchor file's JSON: `organization_id`, `seq`, `hash`, `event_id: Uuid`, `anchored_at` (to the second), `path` (on the anchor disk, `audit-anchors/{organization_id}/{seq:020}.json`). The latest anchor is the file with the highest seq in the chain's directory; other files there are ignored.

## `Export`

An export of a chain's chained events up to its head when it starts, in seq order, read 500 at a time. Its setters take `self`.

| Method | Does |
| --- | --- |
| `.between(from, until)` | The events recorded from `from` to `until`, both included, as `Events::between` |
| `.action(action)` | One action's events |
| `.by(&model)`, `.by_system(name)` | Who exported it, the actor of its `audit.exported` record |
| `.csv()`, `.json()` | CSV, the default, or JSON Lines |
| `.store(path)` | [`PendingStore`](#pendingstore): the file on a disk |
| `.download(name)` | `laravel::http::Download`, streamed as it's sent: the `audit.exported` record is made first. Fails closed under laravel-organization's row-level security, as it's read after the handler returns |

- **CSV:** a header row, `id, seq, created_at, action, actor_type, actor_id, subject_type, subject_id, from_state, to_state, details, prev_hash, hash`, details as JSON, RFC 4180 quoting, and a `'` before a cell that starts with `=`, `+`, `-`, `@`, a tab or a CR.
- **JSON Lines:** an event a line, those keys and `organization_id`, as `AuditEvent` serializes: drop `hash`, canonicalize as RFC 8785, and the SHA-256 is the hash.
- Each export records `audit.exported` in its chain with `{"from", "until", "action", "format", "rows"}`.

### `PendingStore`

| Method | Does |
| --- | --- |
| `.disk(name)` | The disk, rather than the default one |
| awaited | `u64`: the events written, through the disk's `write_stream` |

## `ImportedEvent`

An event of another log, for [`Chain::import`](#chain). `ImportedEvent::new(action)`, then the setters of [`PendingEvent`](#pendingevent) (`by`, `by_system`, `on`, `subject`, `from`, `to`, `with`), and:

| Method | Sets |
| --- | --- |
| `.id(uuid)` | Its ID, kept from the other log, else a new UUIDv7 |
| `.at(instant)` | When it happened, kept to the second, else now |

It's validated as a recorded event is. Same-second events are chained in ID order.

## Sinks

`laravel_audit_chain::sinks`.

### `Sink`

A store events are shipped to, `Send + Sync + 'static`, with `#[async_trait]`.

| Method | Does |
| --- | --- |
| `name()` | `&str`: its name, which its cursors are kept under and `--sink` names |
| `ship(&[AuditEvent])` | `Vec<Delivery>`, one per event, in order. An event it holds already is `Stored`. Another count of deliveries is an `Error::Sink` |
| `count(organization_id)` | `u64`: the events it holds for the chain |
| `hash_of(organization_id, id)` | `Option<String>`: the hash it holds for the event |
| `anchor(&Anchor)` | Stores an anchor |
| `setup()` | Prepares the store, safe to run again; nothing by default |

### `Delivery`

`Stored`, or `Refused(reason)`: shipping stops at a refused event, to try again next time.

### `Shipped`

What `ship()` did for a sink, `Serialize`: `sink`, `stored: u64` (this time, those it held already included), `seq: i64` (its cursor now), `refused: Option<String>` (why it refused the event after `seq`).

Shipping reads the chained events after the sink's cursor, 500 a batch by seq, and moves the cursor to the end of the leading run of `Stored`, never back. No transaction is held across a sink's call.

### `Reconciliation`

What `reconcile()` found in a sink, `Serialize`: `organization_id`, `sink`, `shipped: i64` (its cursor), `held: u64` (its count), `last_matches: bool` (whether it holds the chain's hash for the event at the cursor; `true` before anything was shipped, `false` when the database has no event there). `is_in_sync()` is `last_matches` and `held == shipped`.

### `ElasticSink`

Ships to an Elastic data stream over the framework's HTTP client. `Clone`, and its `Debug` redacts the API key.

| Item | Does |
| --- | --- |
| `ElasticSink::new(host)` | A sink to `host`, such as `https://audit.es.example.com:9243`, into the `audit-chain` stream |
| `ElasticSink::from_env()` | `AUDIT_ELASTIC_HOSTS` (comma-separated), `AUDIT_ELASTIC_API_KEY`, `AUDIT_ELASTIC_STREAM` (default `audit-chain`) and `AUDIT_ELASTIC_RETENTION_DAYS` (default `730`), read when it's built. Without a host, every call is an `Error::Sink` |
| `.host(host)` | Another host, tried when the ones before can't be reached; any other error isn't retried |
| `.api_key(key)` | The encoded API key, sent as `Authorization: ApiKey ..` |
| `.stream(name)` | The data stream, which the index template and lifecycle policy are named after too |
| `.retention_days(days)` | The lifecycle policy's delete phase, `days` after a backing index rolled over; `0` puts no delete phase, keeping events for good |
| `name()` | `elastic` |

| Call | Request |
| --- | --- |
| `ship` | `POST /{stream}/_bulk?refresh=wait_for`, a `create` per event with `_id` = its UUID; the document is the event's JSON with `@timestamp` and `doc_type: "event"`. `201` and `409` are `Stored`, another item status `Refused("{status} {type}: {reason}")` |
| `count` | `POST /{stream}/_count` with term filters on `organization_id` and `doc_type`; a `404` is `0` |
| `hash_of` | `POST /{stream}/_search` with an `ids` filter, as a data stream has no `GET _doc`; a `404` is `None` |
| `anchor` | `PUT /{stream}/_create/anchor-{organization_id}-{seq}?refresh=wait_for`, the anchor's JSON with `@timestamp` and `doc_type: "anchor"`; a `409` is fine |
| `setup` | `PUT /_ilm/policy/{stream}` (rollover at 30 days or 25 GB, then the retention's delete phase), then `PUT /_index_template/{stream}` (`data_stream`, priority 500, `dynamic: false`, keywords for the fields, `details` as an object that isn't indexed) |

A non-`2xx` answer is an `Error::Sink` with the status in its reason.

### `FakeSink`

`sinks::fake()`: a sink named `fake` that keeps what it's shipped in memory, for tests. Clones share what it holds.

| Method | Does |
| --- | --- |
| `.named(name)` | The fake under another name, with cursors of its own |
| `events()` | `Vec<AuditEvent>`: what it holds, from every chain, each once, in the order it stored them |
| `anchors()` | `Vec<Anchor>`: the anchors it was sent |
| `refuse(id)` | Refuses that event the next time it's shipped, and holds the events after it in the batch, as Elastic does |
| `is_set_up()` | Whether its `setup` ran |

## Events

`laravel_audit_chain::events`: `Clone`, `Event` and `Queueable`, with `#[event(at_dispatch)]`, carrying IDs and counts, never details. With the `organization` feature, each is dispatched inside the chain's organization.

| Event | Fields | Dispatched by |
| --- | --- | --- |
| `AuditRecorded` | `organization_id`, `event_id`, `seq` | Every append, inside its transaction and under the head's lock, where a listener's error undoes the append. Not a backfill |
| `ChainBroken` | `organization_id`, `problems: usize`, `first: Value` (the first problem's JSON) | `audit:verify`, for a broken chain |
| `ChainAnchored` | `organization_id`, `seq`, `path` | `chain.anchor()`, when it writes an anchor |
| `SinkOutOfSync` | `organization_id`, `sink`, `shipped: i64`, `held: u64` | `audit:reconcile`, for a sink out of sync |

## Commands

`--organization=<slug or ID>` (with the `organization` feature) is one organization's chain, `--platform` the application's alone, and neither every chain: the application's, then each organization's, trashed ones too, each inside it. Each prints a line a chain to stderr (`assert_error_output_contains` in a test), goes on past a chain that fails, and exits 1 if any did.

| Command | Schedule | What it does |
| --- | --- | --- |
| `audit:verify` | Daily at 04:30, one server | Verifies each chain: `[chain] intact: N events verified, anchored at seq S.` or `BROKEN` and each problem, and `ChainBroken` |
| `audit:backfill` | | Chains each chain's imported events |
| `audit:anchor` | Daily at 04:45, one server, with an anchor disk | Anchors each chain. Without a disk it warns and exits 0 |
| `audit:export --from=YYYY-MM-DD --to=YYYY-MM-DD [--action=] [--format=csv\|json] [--disk=local] [--path=]` | | One chain's events, the days in the application's time zone, both included, to `exports/audit-{chain}-{from}-{to}.{csv,jsonl}` by default, recorded as by `{USER}@cli`. With the `organization` feature, it needs `--organization` or `--platform` |
| `audit:ship [--sink=]` | Hourly, one server, with a sink | Ships each chain to each sink, or the one named; a refusal exits 1 |
| `audit:reconcile [--sink=]` | Daily at 03:30, one server, with a sink | Reconciles each chain with each sink, and `SinkOutOfSync` |
| `audit:sink-setup [--sink=]` | | Each sink's `setup` |

Without a sink, the three sink commands warn and exit 0; an unknown `--sink` exits 1.

## `Error`

`Error::from_laravel(&laravel::Error)` gets it back. A handler that returns it with `?` answers its status. `Display` is the short message, `code()` a stable name to match on, and `hint()` what to do next, for the developer. To a JSON request, the provider renders `{"message", "code"}`, and `"hint"` while `APP_DEBUG` is on. `#[non_exhaustive]`.

| Variant | Status | `code()` | Message | When |
| --- | --- | --- | --- | --- |
| `HeadMissing { organization_id }` | 500 | `audit.head_missing` | The audit chain's head is missing | An append or a backfill on a chain with events and no head |
| `InvalidEvent { reason }` | 422 | `audit.invalid_event` | The audit event can't be recorded: {reason} | An event or an import that can't be recorded as it is |
| `NoAnchorDisk` | 500 | `audit.no_anchor_disk` | No disk is set for audit anchors | `chain.anchor()` with no anchor disk |
| `UnknownSink { name }` | 500 | `audit.unknown_sink` | No audit sink is named `{name}` | `--sink` names no sink |
| `Sink { sink, reason }` | 502 | `audit.sink` | The audit sink `{sink}` failed | A sink's call failed; `reason` says how, for logs and commands |

With the `organization` feature, the current chain outside an organization is laravel-organization's `NoCurrentOrganization`.

## Tables

| Table | Rows |
| --- | --- |
| `audit_chain_events` | An event: `id` uuid, `organization_id` (default `0`), `seq` (null until chained), `action`, `actor_type`/`actor_id`, `subject_type`/`subject_id`, `from_state`/`to_state`, `details` json, `prev_hash`, `hash`, `created_at`. Unique `(organization_id, seq)`; indexes on `(organization_id, created_at)`, `(subject_type, subject_id)` and `(actor_type, actor_id)` |
| `audit_chain_heads` | A chain's head: `organization_id` key, `seq`, `hash`, `last_event_id`, `updated_at` |
| `audit_chain_cursors` | A sink's cursor for a chain: `sink`, `organization_id`, `seq`, `updated_at`. Unique `(sink, organization_id)` |
| `audit_chain_purges` | A chain being purged, for the transaction that deletes it |

Triggers, on PostgreSQL, MySQL and SQLite: an UPDATE of a chained event is refused (an unchained one may be stamped once), and a DELETE of an event refused unless its chain is being purged; a head's UPDATE is refused unless its seq grows, and its DELETE unless purging. TRUNCATE isn't guarded. The models are the package's own: write through `Chain`.

## Features

| Feature | Adds |
| --- | --- |
| `organization` | laravel-organization 0.5: a chain per organization, failing closed outside one, `Chain::platform()` on the central connection, `enable_row_level_security`, the purge of a shared database's chain on `OrganizationPurged` (recording `audit.chain_purged` in the application's chain), and `--organization` on the commands |

## Testing the crate

Builds go on the T9 drive: `export CARGO_TARGET_DIR=/Volumes/T9/tmp/laravel-audit-chain-target TMPDIR=/Volumes/T9/tmp CARGO_PROFILE_DEV_DEBUG=0`, `-j2`. laravel-rust's `database` builds only with a driver, so every command names one.

- SQLite: `cargo test --all-features --features laravel/database-sqlite` (unit, `tests/chain.rs`, `triggers.rs`, `reading.rs`, `backfill.rs`, `verify.rs`, `anchors.rs`, `export.rs`, `sinks.rs`, `elastic.rs`, `organizations.rs`, `tenancy.rs`, `rls.rs`, `distributed.rs`, and the doctests, the README's included). `cargo test --features laravel/database-sqlite` runs them without the feature.
- PostgreSQL, as a role that row-level security holds: `docker run -d --rm --name lac-pg -e POSTGRES_PASSWORD=password -p 55631:5432 postgres:16`, then `docker exec lac-pg psql -U postgres -c "CREATE ROLE audit LOGIN PASSWORD 'password' CREATEDB"` and `docker exec lac-pg psql -U postgres -c "CREATE DATABASE audit OWNER audit"`, then `TEST_DATABASE_URL=postgres://audit:password@127.0.0.1:55631/audit cargo test --all-features --features laravel/database-postgres --lib --tests`.
- MySQL: `docker run -d --rm --name lac-mysql -e MYSQL_ROOT_PASSWORD=password -e MYSQL_DATABASE=audit -p 55632:3306 mysql:8.4`, then the same with `TEST_DATABASE_URL=mysql://root:password@127.0.0.1:55632/audit` and `laravel/database-mysql`.
- Run each without `--all-features` too. Each test creates a database of its own on the server, and drops it.
- Elastic: `tests/elastic.rs` runs against the HTTP client's fake, and its ignored live test against a real cluster: `TEST_ELASTIC_URL=http://127.0.0.1:9200 TEST_ELASTIC_API_KEY=.. cargo test --features laravel/database-sqlite --test elastic -- --ignored`.
