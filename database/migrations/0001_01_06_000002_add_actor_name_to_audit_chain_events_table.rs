use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // A named actor's name. It's hashed only when there is one, so events recorded before the
    // column verify as they did.
    tx.schema()
        .alter("audit_chain_events", |table| {
            table.string("actor_name").nullable();
        })
        .await?;
    Ok(())
}
