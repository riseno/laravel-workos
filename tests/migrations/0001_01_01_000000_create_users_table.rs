use laravel::db::Transaction;

/// The users table of Laravel's WorkOS starter kit: no password, a `workos_id` and an avatar.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("users", |table| {
            table.id();
            table.string("name");
            table.string("email").unique();
            table.timestamp("email_verified_at").nullable();
            table.string("password").nullable();
            table.remember_token();
            table.string("workos_id").nullable().unique();
            table.text("avatar").nullable();
            table.timestamps();
        })
        .await
}
