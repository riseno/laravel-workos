use laravel::http::{Json, Request};
use laravel_core::clock::system_now;
use serde_json::{Value, json};
use workos::WebhookVerifier;

use crate::jobs::envelope;
use crate::models::webhook_event::{self, Stored};
use crate::{Error, ProcessWebhook, WorkOS};

/// `POST /workos/webhook`, outside the session and CSRF check: where WorkOS delivers events. It
/// checks the `WorkOS-Signature` against `WORKOS_WEBHOOK_SECRET` and `WORKOS_WEBHOOK_TOLERANCE`,
/// stores the event once under its id, and queues [`ProcessWebhook`] unless it's processed
/// already, then answers `200`. Add the URL on the WorkOS dashboard's Webhooks page:
///
/// ```no_run
/// let url = laravel::url::to("/workos/webhook"); // https://example.com/workos/webhook
/// ```
///
/// # Errors
///
/// Answers `400` for a signature that doesn't verify or a body that isn't an event, and `500` when
/// the event can't be stored or queued, so WorkOS sends it again.
pub async fn webhook(request: Request) -> laravel::Result<Json<Value>> {
    let workos = WorkOS::current().await?;
    let secret = workos.webhook_secret()?;
    let body = request
        .content()
        .and_then(|body| std::str::from_utf8(body).ok())
        .ok_or_else(|| Error::InvalidWebhook("its body isn't text".to_owned()))?;
    let signature = request
        .header("workos-signature")
        .ok_or_else(|| Error::InvalidSignature("there's no WorkOS-Signature header".to_owned()))?;
    WebhookVerifier::new(secret)
        .with_tolerance(workos.config().webhook_tolerance.into())
        .with_clock(system_now)
        .verify_payload(signature, body)
        .map_err(|error| {
            Error::InvalidSignature(match error {
                workos::Error::Webhook(reason) => reason,
                other => other.to_string(),
            })
        })?;
    let event = envelope(body)?;
    if webhook_event::store(&event.id, &event.event, body).await? != Stored::Processed {
        ProcessWebhook { id: event.id }.dispatch().await?;
    }
    Ok(Json(json!({ "received": true })))
}
