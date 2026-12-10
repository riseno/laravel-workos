use laravel::db::Transaction;

/// Each webhook's event, stored once under WorkOS's event id.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("workos_webhook_events", |table| {
            table.string("id").primary();
            table.string("event");
            table.long_text("payload");
            table.timestamp("received_at");
            table.timestamp("processed_at").nullable();
            table.text("last_error").nullable();
            table.index(["processed_at", "received_at"]);
        })
        .await
}
