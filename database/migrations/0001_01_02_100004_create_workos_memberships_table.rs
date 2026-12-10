use laravel::db::Transaction;

/// Each WorkOS membership's latest state, which local memberships follow, with the
/// `organizations` feature.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("workos_memberships", |table| {
            table.string("organization_id");
            table.string("user_id");
            table.string("role");
            table.boolean("active");
            table.timestamp("synced_at");
            table.primary(["organization_id", "user_id"]);
        })
        .await
}
