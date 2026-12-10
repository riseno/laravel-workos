use laravel::db::Transaction;

/// What the tests' listener saw: one row each time an event reached it.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("processed_events", |table| {
            table.id();
            table.string("event_id");
            table.string("event");
            table.integer("server");
        })
        .await
}
