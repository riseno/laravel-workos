//! The `workos_sessions` table: each signed-in browser's WorkOS session, its tokens sealed with
//! the cookie password. The framework session holds only the row's id, WorkOS's session id, so a
//! refresh writes here and never races a request that saves the framework session.

use laravel::db::{self, col, values};
use laravel::time::Timestamp;

const TABLE: &str = "workos_sessions";

/// The framework session's key for the WorkOS session id.
pub(crate) const SESSION_KEY: &str = "workos_session";

/// Keeps a new sign-in's tokens.
pub(crate) async fn store(
    id: &str,
    user_id: i64,
    workos_user_id: &str,
    organization_id: Option<&str>,
    tokens: &str,
) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    db::table(TABLE)
        .upsert(
            values! {
                id: id,
                user_id: user_id,
                workos_user_id: workos_user_id,
                organization_id: organization_id,
                tokens: tokens,
                created_at: now,
                updated_at: now,
            },
            ["id"],
            [
                "user_id",
                "workos_user_id",
                "organization_id",
                "tokens",
                "updated_at",
            ],
        )
        .await?;
    Ok(())
}

/// The sealed tokens of the session `id`, or `None` once it has ended.
pub(crate) async fn tokens(id: &str) -> laravel::Result<Option<String>> {
    db::table(TABLE)
        .filter(col("id").eq(id))
        .value("tokens")
        .await
}

/// Keeps a refresh's tokens. Two servers refreshing at once get the same tokens from AuthKit's
/// replay grace period, so whichever writes last writes the same session.
pub(crate) async fn refreshed(
    id: &str,
    organization_id: Option<&str>,
    tokens: &str,
) -> laravel::Result<()> {
    db::table(TABLE)
        .filter(col("id").eq(id))
        .update(values! {
            organization_id: organization_id,
            tokens: tokens,
            updated_at: laravel::now().timestamp(),
        })
        .await?;
    Ok(())
}

/// Ends the session `id` here: its browser is signed out at its next request.
pub(crate) async fn end(id: &str) -> laravel::Result<()> {
    db::table(TABLE).filter(col("id").eq(id)).delete().await?;
    Ok(())
}

/// Ends every session of the WorkOS user `workos_user_id`.
pub(crate) async fn end_all_of(workos_user_id: &str) -> laravel::Result<()> {
    db::table(TABLE)
        .filter(col("workos_user_id").eq(workos_user_id))
        .delete()
        .await?;
    Ok(())
}

/// Deletes sessions nobody has used since `before`, whose framework sessions have expired.
pub(crate) async fn prune(before: Timestamp) -> laravel::Result<u64> {
    db::table(TABLE)
        .filter(col("updated_at").lt(before))
        .delete()
        .await
}
