//! The `organization` feature: each laravel-organization `Organization` has a chain of its own,
//! beside the application's. Without the feature, the application has one chain, `0`.

use std::future::IntoFuture;

/// The current organization's ID. Its chain is the current one, so none fails closed.
#[cfg(feature = "organization")]
pub(crate) fn organization() -> laravel::Result<i64> {
    laravel_organization::Organization::current()
        .map(|organization| organization.id)
        .ok_or_else(|| laravel_organization::Error::NoCurrentOrganization.into())
}

#[cfg(not(feature = "organization"))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "fails without a current organization under the feature"
)]
pub(crate) fn organization() -> laravel::Result<i64> {
    Ok(0)
}

/// Runs `work` on the application's chain: on the central connection, which is another database
/// with a database for each organization, and past row-level security, which hides organization
/// `0`'s rows inside an organization when the application turned it on for the package's tables.
#[cfg(feature = "organization")]
pub(crate) async fn platform<T, F>(work: impl FnOnce() -> F) -> laravel::Result<T>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    laravel_organization::central(|| laravel_organization::rls::bypass(work)).await
}

#[cfg(not(feature = "organization"))]
pub(crate) async fn platform<T, F>(work: impl FnOnce() -> F) -> laravel::Result<T>
where
    F: IntoFuture<Output = laravel::Result<T>>,
{
    work().await
}

/// Registers the listener that purges an organization's chain with the organization.
#[cfg(feature = "organization")]
pub(crate) fn register(app: &mut laravel::container::Registrar) {
    app.events().listen_at_dispatch(
        async |event: laravel::event::Event<laravel_organization::OrganizationPurged>| {
            purged(&event.organization).await
        },
    );
}

/// With a shared database, an organization's chain is in the central one, and laravel-organization's
/// purge leaves it, as the tables aren't its scoped models: the application's chain records the
/// chain's final head as `audit.chain_purged`, and its events, cursors and head go, in one
/// transaction. With a database each, the chain went with the database, and there's nothing here.
#[cfg(feature = "organization")]
async fn purged(organization: &laravel_organization::Organization) -> laravel::Result<()> {
    use laravel::db;

    use crate::Chain;
    use crate::models::event::EventRow;
    use crate::models::head::HeadRow;

    let id = organization.id;
    platform(|| {
        db::transaction(async |_| {
            let head = HeadRow::query()
                .filter(HeadRow::organization_id.eq(id))
                .lock_for_update()
                .first()
                .await?;
            let events = EventRow::query()
                .filter(EventRow::organization_id.eq(id))
                .count()
                .await?;
            if head.is_none() && events == 0 {
                return Ok(());
            }
            Chain::platform()
                .record("audit.chain_purged")
                .on(organization)
                .with(serde_json::json!({
                    "seq": head.as_ref().map(|head| head.seq),
                    "hash": head.map(|head| head.hash),
                    "events": events,
                }))
                .await?;
            // The marker lets the triggers delete the chain's rows, for this transaction alone...
            db::table("audit_chain_purges")
                .insert(db::values! {
                    organization_id: id,
                    created_at: laravel::now().timestamp(),
                })
                .await?;
            EventRow::query()
                .filter(EventRow::organization_id.eq(id))
                .delete()
                .await?;
            db::table("audit_chain_cursors")
                .filter(db::col("organization_id").eq(id))
                .delete()
                .await?;
            HeadRow::query()
                .filter(HeadRow::organization_id.eq(id))
                .delete()
                .await?;
            db::table("audit_chain_purges")
                .filter(db::col("organization_id").eq(id))
                .delete()
                .await?;
            Ok(())
        })
    })
    .await
}

/// Turns laravel-organization's row-level security on for the package's tables, for an
/// application's migration in a database that organizations share, as its `rls::enable` does for
/// a scoped model's table, which these aren't: the same policy, so each organization reaches its
/// own chain's rows, a query with no organization set fails, and the application's chain, which
/// [`Chain::platform`](crate::Chain::platform) reads and writes inside `rls::bypass`, is reached
/// there alone. It does nothing on MySQL and SQLite, so one migration serves every database.
///
/// ```no_run
/// use laravel::db::Transaction;
///
/// // database/migrations/2027_01_01_000000_secure_audit_chain_tables.rs
/// pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
///     laravel_audit_chain::enable_row_level_security(tx).await
/// }
/// ```
///
/// # Errors
///
/// The database's.
#[cfg(feature = "organization")]
pub async fn enable_row_level_security(
    tx: &mut laravel::db::Transaction<'_>,
) -> laravel::Result<()> {
    use laravel::db::{AssertSqlSafe, Driver};

    if tx.driver() != Driver::Postgres {
        return Ok(());
    }
    // laravel-organization's `rls::enable` makes the function the policies call; an application
    // that turned it on for none of its own tables yet has none...
    let made: Option<bool> = laravel::db::query!(
        tx,
        "select to_regprocedure('laravel_organization_id(text)') is not null"
    )
    .scalar()
    .await?;
    if made != Some(true) {
        tx.query(ORGANIZATION_FUNCTION).unprepared().await?;
    }
    for table in crate::TABLES {
        let check = format!(
            "(current_setting('laravel_organization.bypass', true) = 'on' or organization_id = laravel_organization_id('{table}'))"
        );
        let exists = !laravel::db::query!(
            tx,
            "select 1 from pg_policy where polrelid = to_regclass({table}) and polname = 'laravel_organization'"
        )
        .select()
        .await?
        .is_empty();
        let mut statements = vec![
            format!("alter table {table} enable row level security"),
            format!("alter table {table} force row level security"),
        ];
        if exists {
            statements.push(format!("drop policy laravel_organization on {table}"));
        }
        statements.push(format!(
            "create policy laravel_organization on {table} using {check} with check {check}"
        ));
        for statement in statements {
            tx.query(AssertSqlSafe(statement)).statement().await?;
        }
    }
    Ok(())
}

/// laravel-organization 0.5's function for its policies, as its `rls::enable` makes it.
#[cfg(feature = "organization")]
const ORGANIZATION_FUNCTION: &str = r"create or replace function laravel_organization_id(protected text) returns bigint language plpgsql stable as $$
begin
    if current_setting('laravel_organization.bypass', true) = 'on' then
        return null;
    end if;
    if coalesce(current_setting('laravel_organization.organization_id', true), '') = '' then
        raise exception using errcode = 'insufficient_privilege', message = format('No organization is set for row-level security, which protects `%s`: run this inside `organization.execute(..)`, a request behind `IdentifyOrganization` or a job with `InOrganization`, with `row_level_security()` on the provider, or read and write across organizations inside `rls::bypass(|| ..)`.', protected);
    end if;
    return current_setting('laravel_organization.organization_id', true)::bigint;
end
$$";
