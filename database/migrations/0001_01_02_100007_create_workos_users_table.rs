use laravel::db::Transaction;

/// Each WorkOS user's `updated_at` as last applied to their local user, so an older event changes
/// nothing.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("workos_users", |table| {
            table.string("id").primary();
            table.timestamp("synced_at");
        })
        .await
}
