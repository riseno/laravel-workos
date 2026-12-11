//! The `workos_webhook_events` table: each delivery's event, stored once under WorkOS's event id,
//! and marked processed in the transaction that processes it.

use laravel::db::{self, col, values};
use laravel::time::Timestamp;

const TABLE: &str = "workos_webhook_events";

/// What storing a delivery found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stored {
    /// The first delivery of the event.
    New,
    /// A repeat of an event that isn't processed yet, such as one whose job failed.
    Waiting,
    /// A repeat of an event that's processed already.
    Processed,
}

/// Stores the event `id` unless it's stored already.
pub(crate) async fn store(id: &str, event: &str, payload: &str) -> laravel::Result<Stored> {
    let inserted = db::table(TABLE)
        .insert_or_ignore(values! {
            id: id,
            event: event,
            payload: payload,
            received_at: laravel::now().timestamp(),
        })
        .await?;
    if inserted > 0 {
        return Ok(Stored::New);
    }
    let processed: Option<Option<Timestamp>> = db::table(TABLE)
        .filter(col("id").eq(id))
        .value("processed_at")
        .await?;
    Ok(match processed {
        Some(Some(_)) => Stored::Processed,
        _ => Stored::Waiting,
    })
}

/// Marks the event `id` processed and returns its payload, or `None` when it's processed already.
/// Inside the transaction that processes it, the update's row lock makes any other worker wait
/// until this one commits, or rolls back and leaves the event to it. The payload is read with
/// the lock too, so MySQL doesn't take the transaction's snapshot yet: the processing's first
/// plain read takes it, once it holds the rows it changes (see `accounts_with`).
pub(crate) async fn claim(id: &str) -> laravel::Result<Option<String>> {
    let claimed = db::table(TABLE)
        .filter(col("id").eq(id) & col("processed_at").is_null())
        .update(values! { processed_at: laravel::now().timestamp(), last_error: None::<String> })
        .await?;
    if claimed == 0 {
        return Ok(None);
    }
    db::table(TABLE)
        .filter(col("id").eq(id))
        .lock_for_update()
        .value("payload")
        .await
}

/// Keeps why processing the event `id` failed, for whoever looks at it. `committed` says the
/// processing committed and a listener failed after it; the event is marked unprocessed again, so
/// the retry processes it and runs its listeners again.
pub(crate) async fn failed(id: &str, error: &str, committed: bool) -> laravel::Result<()> {
    db::table(TABLE)
        .filter(col("id").eq(id))
        .update(if committed {
            values! { processed_at: None::<Timestamp>, last_error: error }
        } else {
            values! { last_error: error }
        })
        .await?;
    Ok(())
}

/// Deletes processed events received before `before`.
pub(crate) async fn prune(before: Timestamp) -> laravel::Result<u64> {
    db::table(TABLE)
        .filter(col("processed_at").is_not_null() & col("received_at").lt(before))
        .delete()
        .await
}
