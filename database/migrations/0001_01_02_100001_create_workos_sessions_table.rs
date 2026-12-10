use laravel::db::Transaction;

/// Each signed-in browser's WorkOS session: its tokens, sealed with the cookie password.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("workos_sessions", |table| {
            table.string("id").primary();
            table.big_integer("user_id").index();
            table.string("workos_user_id").index();
            table.string("organization_id").nullable();
            table.long_text("tokens");
            table.timestamp("created_at");
            table.timestamp("updated_at").index();
        })
        .await
}
