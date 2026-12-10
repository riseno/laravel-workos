use laravel::http::{Middleware, Next, Request, Response};

use super::session::{Checked, check};
use crate::WorkOS;
use crate::models::session::SESSION_KEY;

/// Keeps each request's WorkOS session valid, as Laravel's `ValidateSessionWithWorkOS` does: it
/// checks the access token against WorkOS's JWKS, refreshes it once it has expired, and signs the
/// browser out when the session has ended at WorkOS, or here after a `session.revoked` webhook.
/// [`Authenticate`](laravel::auth::Authenticate) then sends them to sign in again.
///
/// The provider appends it to the `web` group, so every page has it. A request without a WorkOS
/// session, a guest's or a user's signed in another way, passes through untouched. To run it only
/// on some routes instead:
///
/// ```no_run
/// use laravel::auth::Authenticate;
/// use laravel_workos::ValidateSessionWithWorkOS;
///
/// laravel::Application::configure()
///     .with_middleware(|middleware, _| {
///         middleware.remove::<ValidateSessionWithWorkOS>();
///     })
///     .with_routing(|routing, _| {
///         routing.web(|route| {
///             # async fn dashboard() {}
///             route.middleware((Authenticate, ValidateSessionWithWorkOS)).group(|route| {
///                 route.get("/dashboard", dashboard);
///             });
///         });
///     });
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidateSessionWithWorkOS;

impl Middleware for ValidateSessionWithWorkOS {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        let Ok(session) = request.session().cloned() else {
            return Ok(next.run(request).await);
        };
        let Some(id) = session.get::<String>(SESSION_KEY) else {
            return Ok(next.run(request).await);
        };
        match check(&*WorkOS::current().await?, &id).await? {
            Checked::Valid(workos) => {
                request.extensions_mut().insert(*workos);
            }
            Checked::Ended => session.invalidate()?,
        }
        Ok(next.run(request).await)
    }
}
