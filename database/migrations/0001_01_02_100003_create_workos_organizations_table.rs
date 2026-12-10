use laravel::db::Transaction;

/// WorkOS organizations linked to laravel-organization's, with the `organizations` feature.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("workos_organizations", |table| {
            table.string("workos_id").primary();
            table.big_integer("organization_id").nullable().unique();
            table.string("name");
            table.timestamp("created_at");
            table.timestamp("updated_at");
        })
        .await
}
