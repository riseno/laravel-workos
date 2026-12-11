use std::collections::HashMap;

use laravel::auth::Auth;
use laravel::container::Inject;
use laravel::db;
use laravel::http::{Redirect, Request};
use laravel::session::Session;
use subtle::ConstantTimeEq;
use workos::SessionData;
use workos::user_management::{
    AuthenticateWithCodeParams, GetLogoutUrlParams, RevokeSessionParams,
};

use super::claims;
use super::session::verify;
use super::sign_in::{PENDING_KEY, Pending, SignIn, away};
use crate::models::directory::timestamp;
use crate::models::session::{self, SESSION_KEY};
use crate::models::user::{key_of, newest, sync};
use crate::{Error, HasWorkOSId, Profile, WorkOS};

/// `GET /login`: sends the browser to AuthKit, which the package marks as the application's login
/// page, so [`Authenticate`](laravel::auth::Authenticate) sends guests here. Link to it by its
/// handler:
///
/// ```no_run
/// # fn example() -> laravel::Result<()> {
/// let url = laravel::url::route(laravel_workos::login, ())?; // http://localhost/login
/// # Ok(()) }
/// ```
///
/// It reads nothing from the query string, so a link can't choose the SSO a guest signs in
/// through; a [`SignIn`] in a `POST` handler of yours chooses an organization's.
///
/// # Errors
///
/// Fails as [`SignIn::redirect`] does.
#[laravel::auth::page(login)]
pub async fn login(sign_in: SignIn) -> laravel::Result<Redirect> {
    sign_in.redirect()
}

/// `GET /register`: sends the browser to AuthKit's sign-up screen.
///
/// ```no_run
/// # fn example() -> laravel::Result<()> {
/// let url = laravel::url::route(laravel_workos::register, ())?; // http://localhost/register
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Fails as [`SignIn::redirect`] does.
pub async fn register(sign_in: SignIn) -> laravel::Result<Redirect> {
    sign_in.sign_up().redirect()
}

/// `GET /authenticate`: where AuthKit sends the user back. It checks the state against the
/// session's sign-in, exchanges the code with its PKCE verifier, checks the access token against
/// WorkOS's JWKS, finds the local user or makes one ([`HasWorkOSId`]) and their
/// organization membership, logs them in, keeps the WorkOS session, and redirects to the page they
/// wanted, else `/`.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl laravel_workos::HasWorkOSId for User {}
/// # #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
/// // The provider routes it; WORKOS_REDIRECT_URL, and the dashboard's Redirects, name its URL.
/// let url = laravel::url::to("/authenticate");
/// ```
///
/// # Errors
///
/// Fails with [`Error::InvalidState`] for a callback this browser didn't start, with
/// [`Error::SignInFailed`] when AuthKit sends an error back, and with [`Error::WorkOS`] when WorkOS
/// refuses the code.
pub async fn authenticate<U: HasWorkOSId>(
    auth: Auth<U>,
    session: Session,
    workos: Inject<WorkOS>,
    request: Request,
) -> laravel::Result<Redirect> {
    let query: HashMap<String, String> =
        url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let pending: Option<Pending> = session.pull(PENDING_KEY);
    let state = query.get("state").map(String::as_bytes).unwrap_or_default();
    let Some(pending) = pending.filter(|pending| bool::from(pending.state.as_bytes().ct_eq(state)))
    else {
        return Err(Error::InvalidState.into());
    };
    if let Some(error) = query.get("error") {
        let description = query.get("error_description").unwrap_or(error);
        return Err(Error::SignInFailed(description.clone()).into());
    }
    let code = query
        .get("code")
        .ok_or_else(|| Error::SignInFailed("AuthKit sent no code".to_owned()))?;

    let client = workos.client()?;
    let mut exchange = AuthenticateWithCodeParams::new(code.as_str());
    exchange.code_verifier = Some(pending.verifier.into());
    exchange.ip_address = Some(request.ip().to_string());
    exchange.user_agent = request.header("user-agent").map(str::to_owned);
    let authenticated = client
        .user_management()
        .authenticate_with_code(exchange)
        .await
        .map_err(|error| Error::from_sdk("sign the user in", &error))?;

    // WorkOS has signed them in, and AuthKit keeps a session of its own for them: a sign-in
    // refused from here on revokes it, or every later `/login` would come straight back as them
    // and be refused again, and nobody could sign in from that browser.
    let workos_session = claims(authenticated.access_token.expose())
        .and_then(|claims| claims["sid"].as_str().map(str::to_owned));
    let signed_in = complete(auth, &session, &workos, &client, authenticated).await;
    if signed_in.is_err()
        && let Some(id) = &workos_session
    {
        revoke(&client, id).await;
    }
    signed_in
}

/// The rest of the callback, once WorkOS has signed the user in: checks the tokens, finds or makes
/// the local user and their membership, logs them in and keeps the session.
async fn complete<U: HasWorkOSId>(
    auth: Auth<U>,
    session: &Session,
    workos: &WorkOS,
    client: &workos::Client,
    authenticated: workos::AuthenticateResponse,
) -> laravel::Result<Redirect> {
    let password = workos.cookie_password()?;
    let profile = Profile::from_user(&authenticated.user);
    let updated_at = timestamp(&authenticated.user.updated_at);
    let tokens = workos::seal_session(
        &SessionData {
            access_token: authenticated.access_token,
            refresh_token: authenticated.refresh_token,
            user: Some(authenticated.user),
            impersonator: authenticated.impersonator,
        },
        password,
    )
    .map_err(|error| Error::from_sdk("seal the session", &error))?;
    let verified = verify(client, &tokens, password).await?;
    if !verified.authenticated {
        return Err(Error::WorkOS(format!(
            "signed the user in, but its access token doesn't verify against the environment's JWKS ({}): check WORKOS_CLIENT_ID",
            verified.reason
        ))
        .into());
    }
    let organization =
        (!verified.organization_id.is_empty()).then_some(verified.organization_id.as_str());

    let user = db::transaction_with_attempts(3, async |_| {
        // A write first: SQLite then takes its one writer's lock now, so a sign-in waits for
        // another instead of failing when it writes after reading.
        if let Some(id) = &profile.id {
            newest(id, updated_at).await?;
        }
        let user = sync::<U>(profile.clone()).await?;
        #[cfg(feature = "organizations")]
        if let Some(workos_user) = &profile.id {
            let role = if verified.role.is_empty() {
                "member"
            } else {
                verified.role.as_str()
            };
            crate::models::organization::signed_in(
                workos_user,
                key_of(&user),
                organization.map(|organization| (organization, role)),
            )
            .await?;
        }
        Ok(user)
    })
    .await?;

    auth.login(&user).await?;
    let workos_user = profile.id.as_deref().unwrap_or_default();
    session::store(
        &verified.session_id,
        key_of(&user),
        workos_user,
        organization,
        &tokens,
    )
    .await?;
    session.put(SESSION_KEY, &verified.session_id);

    Ok(match session.pull::<String>("url.intended") {
        Some(url) => Redirect::to(url),
        None => Redirect::to("/"),
    })
}

/// `POST /logout`: revokes the WorkOS session, logs the user out, and redirects to WorkOS's logout
/// URL, which ends AuthKit's own session too and comes back to the application. Post a form to
/// it; it's in the `web` group, so the form needs its CSRF field:
///
/// ```html
/// <form method="POST" action="/logout">
///     {{ csrf_field() }}
///     <button>Sign out</button>
/// </form>
/// ```
///
/// # Errors
///
/// Fails when the session can't be invalidated. WorkOS being unreachable doesn't stop the sign-out:
/// the logout URL revokes the session too.
pub async fn logout<U: HasWorkOSId>(
    auth: Auth<U>,
    session: Session,
    workos: Inject<WorkOS>,
    request: Request,
) -> laravel::Result<Redirect> {
    let id: Option<String> = session.get(SESSION_KEY);
    auth.logout().await?;
    let Some(id) = id else {
        return Ok(Redirect::to("/"));
    };
    session::end(&id).await?;
    let client = workos.client()?;
    revoke(&client, &id).await;
    let mut logout = GetLogoutUrlParams::new(id);
    logout.return_to = Some(laravel::url::to("/"));
    let url = client
        .user_management()
        .get_logout_url(logout)
        .map_err(|error| Error::from_sdk("build the logout URL", &error))?;
    Ok(away(url, request.header("x-inertia").is_some()))
}

/// Revokes the WorkOS session `id`, which ends AuthKit's own session for it too. WorkOS being
/// unreachable is a warning, not a failure: a sign-out still goes to the logout URL, which revokes
/// it as well, and a refused sign-in's session lasts until it expires.
async fn revoke(client: &workos::Client, id: &str) {
    let revoked = client
        .user_management()
        .revoke_session(RevokeSessionParams::new(workos::RevokeSession {
            session_id: id.to_owned(),
        }))
        .await;
    if let Err(error) = revoked {
        tracing::warn!(error = %Error::from_sdk("revoke the session", &error), "the WorkOS session wasn't revoked");
    }
}
