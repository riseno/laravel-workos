use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::http::Request;
use workos::user_management::AuthenticateWithRefreshTokenParams;
use workos::{SessionData, SessionState};

use crate::models::session;
use crate::{Error, WorkOS};

/// The signed-in user's WorkOS session, as a handler's argument: who they are at WorkOS, and the
/// organization, role and permissions their access token carries, checked against WorkOS's
/// JWKS on this request.
///
/// ```no_run
/// use laravel::auth::Authenticated;
/// use laravel_workos::WorkOSSession;
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub name: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
///
/// pub async fn dashboard(user: Authenticated<User>, workos: WorkOSSession) -> String {
///     format!("{} in {:?} as {:?}", user.name, workos.organization_id, workos.role)
/// }
/// ```
///
/// A guest gets what `Authenticated` gives them: the login page, or a `401` for JSON. A user
/// signed in another way, as with a password or `acting_as`, gets [`Error::NoWorkOSSession`], a
/// `403` that says to sign out and sign in through WorkOS, since the login page would send them
/// back.
#[derive(Debug, Clone)]
pub struct WorkOSSession {
    /// WorkOS's id for the session, `session_...`.
    pub session_id: String,
    /// The user, as WorkOS had them when the session last refreshed.
    pub user: workos::User,
    /// The organization the session is in, `org_...`.
    pub organization_id: Option<String>,
    /// Their role's slug in that organization, as `admin`.
    pub role: Option<String>,
    /// Their role's permissions there.
    pub permissions: Vec<String>,
    /// Who is impersonating them, when someone on the WorkOS dashboard is.
    pub impersonator: Option<workos::AuthenticateResponseImpersonator>,
}

impl WorkOSSession {
    /// Whether their access token carries `permission`.
    ///
    /// ```no_run
    /// # fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// laravel::abort_unless(workos.can("posts:create"), 403)?;
    /// # Ok(()) }
    /// ```
    #[must_use]
    pub fn can(&self, permission: &str) -> bool {
        self.permissions.iter().any(|granted| granted == permission)
    }

    /// The laravel-organization `Organization` of the session's WorkOS organization.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// if let Some(organization) = workos.organization().await? {
    ///     println!("Signed in to {}", organization.name);
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the database can't be read.
    #[cfg(feature = "organizations")]
    pub async fn organization(
        &self,
    ) -> laravel::Result<Option<laravel_organization::Organization>> {
        use crate::WorkOSOrganization as _;

        match &self.organization_id {
            Some(id) => laravel_organization::Organization::find_by_workos_id(id).await,
            None => Ok(None),
        }
    }

    fn of(id: &str, state: SessionState) -> Option<Self> {
        let non_empty = |text: String| (!text.is_empty()).then_some(text);
        Some(Self {
            session_id: id.to_owned(),
            user: state.user?,
            organization_id: non_empty(state.organization_id),
            role: non_empty(state.role),
            permissions: state.permissions,
            impersonator: state.impersonator,
        })
    }
}

impl<S: Send + Sync> FromRequestParts<S> for WorkOSSession {
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> laravel::Result<Self> {
        if let Some(session) = parts.extensions.get::<Self>() {
            return Ok(session.clone());
        }
        let request = Request::from_http(laravel::axum::http::Request::from_parts(
            parts.clone(),
            laravel::axum::body::Body::empty(),
        ));
        if request.authenticated().await? {
            return Err(Error::NoWorkOSSession.into());
        }
        Err(laravel_http::auth::unauthenticated())
    }
}

/// What checking a WorkOS session found.
pub(crate) enum Checked {
    Valid(Box<WorkOSSession>),
    /// It ended at WorkOS or here, or its tokens don't verify: the browser is signed out.
    Ended,
}

/// Checks the session `id`'s access token against WorkOS's JWKS, and refreshes it once it has
/// expired. A session whose tokens don't verify, or whose refresh WorkOS refuses, ends; WorkOS
/// being unreachable is an error, so an outage doesn't sign everyone out.
pub(crate) async fn check(workos: &WorkOS, id: &str) -> laravel::Result<Checked> {
    let Some(tokens) = session::tokens(id).await? else {
        return Ok(Checked::Ended);
    };
    let client = workos.client()?;
    let password = workos.cookie_password()?;
    let state = verify(&client, &tokens, password).await?;
    let state = if state.authenticated && !expired(&tokens, password) {
        Some(state)
    } else if state.authenticated || state.needs_refresh {
        refresh(&client, password, id, &tokens, &state.organization_id).await?
    } else {
        None
    };
    match state.and_then(|state| WorkOSSession::of(id, state)) {
        Some(session) => Ok(Checked::Valid(Box::new(session))),
        None => {
            session::end(id).await?;
            Ok(Checked::Ended)
        }
    }
}

/// Trades the session's refresh token for new tokens, in its organization, and keeps them: the
/// new state, or `None` when WorkOS refuses.
async fn refresh(
    client: &workos::Client,
    password: &str,
    id: &str,
    tokens: &str,
    organization_id: &str,
) -> laravel::Result<Option<SessionState>> {
    let Ok(sealed) = workos::unseal_session(tokens, password) else {
        return Ok(None);
    };
    let mut refresh = AuthenticateWithRefreshTokenParams::new(sealed.refresh_token.expose());
    refresh.organization_id = (!organization_id.is_empty()).then(|| organization_id.to_owned());
    let refreshed = match client
        .user_management()
        .authenticate_with_refresh_token(refresh)
        .await
    {
        Ok(refreshed) => refreshed,
        Err(error) if refused(&error) => return Ok(None),
        Err(error) => return Err(Error::from_sdk("refresh the session", &error).into()),
    };
    let tokens = workos::seal_session(
        &SessionData {
            access_token: refreshed.access_token,
            refresh_token: refreshed.refresh_token,
            user: Some(refreshed.user),
            impersonator: refreshed.impersonator,
        },
        password,
    )
    .map_err(|error| Error::from_sdk("seal the session", &error))?;
    let state = verify(client, &tokens, password).await?;
    if !state.authenticated {
        return Ok(None);
    }
    let organization =
        (!state.organization_id.is_empty()).then_some(state.organization_id.as_str());
    session::refreshed(id, organization, &tokens).await?;
    Ok(Some(state))
}

/// The SDK's check of the tokens against the environment's JWKS. It reports keys it couldn't
/// fetch as a token that doesn't verify, which would sign the browser out, so a failed check asks
/// for the keys once more, and an error there is WorkOS's outage, not the session's end.
pub(crate) async fn verify(
    client: &workos::Client,
    tokens: &str,
    password: &str,
) -> laravel::Result<SessionState> {
    let state = client.session(tokens, password).authenticate().await;
    if !state.authenticated
        && state.reason == "invalid_jwt"
        && let Err(error) = client.jwks().fetch().await
    {
        return Err(Error::from_sdk("read the environment's JWKS", &error).into());
    }
    Ok(state)
}

/// Whether WorkOS refused the refresh token, as it does once the session ended, rather than
/// failing to answer. A `429` is a pause, not a refusal.
fn refused(error: &workos::Error) -> bool {
    error
        .api()
        .is_some_and(|api| (400..500).contains(&api.status) && api.status != 429)
}

/// Whether the access token has expired by the application's clock, which a test can move; the
/// SDK checks it by the system's. Read only after the SDK verified the token.
fn expired(tokens: &str, password: &str) -> bool {
    let Ok(sealed) = workos::unseal_session(tokens, password) else {
        return true;
    };
    let expires = claims(sealed.access_token.expose()).and_then(|claims| claims["exp"].as_i64());
    expires.is_none_or(|expires| laravel::now().timestamp().as_second() >= expires)
}

/// An access token's claims, unverified: read only from one WorkOS just sent, or after the SDK
/// verified it.
pub(crate) fn claims(token: &str) -> Option<serde_json::Value> {
    let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    serde_json::from_slice(&payload).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answered(status: u16, code: Option<&str>) -> workos::Error {
        workos::Error::Api(Box::new(workos::ApiError {
            status,
            code: code.map(str::to_owned),
            message: "refused".to_owned(),
            request_id: None,
            retry_after: None,
            headers: laravel::http::HeaderMap::new(),
            raw_body: bytes::Bytes::new(),
        }))
    }

    #[test]
    fn a_refusal_ends_the_session_and_an_outage_doesnt() {
        assert!(refused(&answered(400, Some("invalid_grant"))));
        assert!(refused(&answered(401, Some("invalid_grant"))));
        assert!(!refused(&answered(429, None)), "a pause");
        assert!(!refused(&answered(500, None)));
        assert!(!refused(&answered(503, None)));
        assert!(!refused(&workos::Error::Builder("no network".to_owned())));
    }
}
