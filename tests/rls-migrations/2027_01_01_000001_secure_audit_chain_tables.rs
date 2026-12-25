use laravel::db::Transaction;

// What an application's own migration does, as the README shows.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    laravel_audit_chain::enable_row_level_security(tx).await
}
