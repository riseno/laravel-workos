//! `workos:prune`, which the provider schedules daily.

use laravel::console::{Console, clap};
use laravel::time::ToSpan;

use crate::WorkOSConfig;
use crate::models::{session, webhook_event};

/// Delete processed webhooks older than `WORKOS_PRUNE_AFTER_DAYS`, and WorkOS sessions nobody has
/// used for longer than a framework session lives, plus a week.
///
/// ```shell
/// laravel workos:prune
/// ```
#[derive(clap::Parser)]
#[command(name = "workos:prune")]
pub(crate) struct Prune;

#[laravel::console::command]
impl Prune {
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let config = laravel::config();
        let days = config.section::<WorkOSConfig>().prune_after_days;
        let received_before = laravel::now()
            .checked_sub(i64::from(days).days())?
            .timestamp();
        let webhooks = webhook_event::prune(received_before).await?;

        // A session's framework session holds its id; once that has expired, nobody can reach it.
        let idle_before = laravel::now()
            .checked_sub(config.session.lifetime)?
            .checked_sub(7.days())?
            .timestamp();
        let sessions = session::prune(idle_before).await?;

        console.info(format!(
            "Pruned {webhooks} processed webhooks and {sessions} unused WorkOS sessions."
        ));
        Ok(())
    }
}
