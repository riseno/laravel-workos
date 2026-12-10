use laravel::db::Transaction;

/// Each directory's users, and the local users made or linked from them.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("workos_directory_users", |table| {
            table.string("id").primary();
            table.string("directory_id").index();
            table.string("organization_id");
            table.big_integer("user_id").nullable().index();
            table.string("email").nullable();
            table.string("state").length(32);
            table.boolean("created_user").default(false);
            table.timestamp("synced_at");
        })
        .await
}
