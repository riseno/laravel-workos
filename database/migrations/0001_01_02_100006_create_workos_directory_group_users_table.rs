use laravel::db::Transaction;

/// Who is in which directory group, as of each membership's latest event.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("workos_directory_group_users", |table| {
            table.string("group_id");
            table.string("directory_user_id").index();
            table.string("directory_id");
            table.string("group_name");
            table.boolean("member");
            table.timestamp("synced_at");
            table.primary(["group_id", "directory_user_id"]);
        })
        .await
}
