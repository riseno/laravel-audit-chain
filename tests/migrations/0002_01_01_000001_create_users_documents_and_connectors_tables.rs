use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email").unique();
            table.string("password");
            table.string("remember_token").length(100).nullable();
            table.timestamps();
        })
        .await?;
    tx.schema()
        .create("documents", |table| {
            table.uuid("id").primary();
            table.string("title");
            table.timestamps();
        })
        .await?;
    tx.schema()
        .create("connectors", |table| {
            table.string("slug").primary();
            table.timestamps();
        })
        .await
}
