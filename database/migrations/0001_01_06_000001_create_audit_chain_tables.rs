use laravel::db::{Driver, Transaction};

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // `organization_id` names the chain: 0 for the application's, an organization's ID for its
    // own. An actor or subject is any model: its morph name and its key as text.
    tx.schema()
        .create("audit_chain_events", |table| {
            table.uuid("id").primary();
            table.big_integer("organization_id").default(0);
            // Its place in the chain, from 1; null for an imported row until it's chained.
            table.big_integer("seq").nullable();
            // An imported row's place in the order it was imported in, for the backfill, as
            // neither its time to the second nor its ID keeps it; null once it's chained.
            table.big_integer("import_order").nullable();
            table.string("action").length(100);
            table.string("actor_type").length(100).nullable();
            table.string("actor_id").nullable();
            table.string("subject_type").length(100).nullable();
            table.string("subject_id").nullable();
            table.string("from_state").length(100).nullable();
            table.string("to_state").length(100).nullable();
            table.json("details").nullable();
            table.char("prev_hash").length(64).nullable();
            table.char("hash").length(64).nullable();
            // To the second, as it's hashed, whatever the connection's time precision.
            table.timestamp("created_at");
            // One row a place: two appends that ever read the same head can't both commit.
            table.unique(["organization_id", "seq"]);
            table.index(["organization_id", "created_at"]);
            table
                .index(["subject_type", "subject_id"])
                .name("audit_chain_events_subject_index");
            table
                .index(["actor_type", "actor_id"])
                .name("audit_chain_events_actor_index");
        })
        .await?;
    // Each chain's last event, locked by every append so appends take turns.
    tx.schema()
        .create("audit_chain_heads", |table| {
            table.big_integer("organization_id").primary();
            table.big_integer("seq");
            table.char("hash").length(64);
            table.uuid("last_event_id").nullable();
            table.timestamp("updated_at");
        })
        .await?;
    // How far each sink has the chain.
    tx.schema()
        .create("audit_chain_cursors", |table| {
            table.id();
            table.string("sink").length(100);
            table.big_integer("organization_id").default(0);
            table.big_integer("seq");
            table.timestamp("updated_at");
            table.unique(["sink", "organization_id"]);
        })
        .await?;
    // A chain being purged, for the transaction that deletes it: the triggers let its rows go.
    tx.schema()
        .create("audit_chain_purges", |table| {
            table.big_integer("organization_id").primary();
            table.timestamp("created_at");
        })
        .await?;
    let statements: &[&'static str] = match tx.driver() {
        Driver::Postgres => &POSTGRES,
        Driver::MySql | Driver::MariaDb => &MYSQL,
        _ => &SQLITE,
    };
    for statement in statements {
        tx.query(*statement).unprepared().await?;
    }
    Ok(())
}

// The guards: a chained event never changes, a head only moves forward, and neither is deleted
// but with its chain's purge. They stop a stray statement, not a database owner, who can drop
// them; the chain's hashes and its anchors are what catch that.

const POSTGRES: [&str; 3] = [
    r"create or replace function audit_chain_guard() returns trigger language plpgsql as $$
begin
    if tg_op = 'DELETE' then
        if exists (select 1 from audit_chain_purges where organization_id = old.organization_id) then
            return old;
        end if;
        raise exception 'audit_chain: % is append-only: a row goes only with its chain''s purge', tg_table_name;
    end if;
    if tg_table_name = 'audit_chain_events' then
        if old.hash is not null then
            raise exception 'audit_chain: a chained event never changes';
        end if;
    elsif new.seq <= old.seq then
        raise exception 'audit_chain: a chain''s head only moves forward';
    end if;
    return new;
end
$$",
    "create trigger audit_chain_events_guard before update or delete on audit_chain_events for each row execute function audit_chain_guard()",
    "create trigger audit_chain_heads_guard before update or delete on audit_chain_heads for each row execute function audit_chain_guard()",
];

const MYSQL: [&str; 4] = [
    "create trigger audit_chain_events_update before update on audit_chain_events for each row
begin
    if old.hash is not null then
        signal sqlstate '45000' set message_text = 'audit_chain: a chained event never changes';
    end if;
end",
    "create trigger audit_chain_events_delete before delete on audit_chain_events for each row
begin
    if not exists (select 1 from audit_chain_purges where organization_id = old.organization_id) then
        signal sqlstate '45000' set message_text = 'audit_chain: audit_chain_events is append-only: a row goes only with its chain''s purge';
    end if;
end",
    "create trigger audit_chain_heads_update before update on audit_chain_heads for each row
begin
    if new.seq <= old.seq then
        signal sqlstate '45000' set message_text = 'audit_chain: a chain''s head only moves forward';
    end if;
end",
    "create trigger audit_chain_heads_delete before delete on audit_chain_heads for each row
begin
    if not exists (select 1 from audit_chain_purges where organization_id = old.organization_id) then
        signal sqlstate '45000' set message_text = 'audit_chain: audit_chain_heads is append-only: a row goes only with its chain''s purge';
    end if;
end",
];

const SQLITE: [&str; 4] = [
    "create trigger audit_chain_events_update before update on audit_chain_events
when old.hash is not null
begin
    select raise(abort, 'audit_chain: a chained event never changes');
end",
    "create trigger audit_chain_events_delete before delete on audit_chain_events
when not exists (select 1 from audit_chain_purges where organization_id = old.organization_id)
begin
    select raise(abort, 'audit_chain: audit_chain_events is append-only: a row goes only with its chain''s purge');
end",
    "create trigger audit_chain_heads_update before update on audit_chain_heads
when new.seq <= old.seq
begin
    select raise(abort, 'audit_chain: a chain''s head only moves forward');
end",
    "create trigger audit_chain_heads_delete before delete on audit_chain_heads
when not exists (select 1 from audit_chain_purges where organization_id = old.organization_id)
begin
    select raise(abort, 'audit_chain: audit_chain_heads is append-only: a row goes only with its chain''s purge');
end",
];
