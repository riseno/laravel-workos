use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::request::Parts;
use laravel::container::Inject;
use laravel::http::Redirect;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use workos::AuthKitAuthorizationUrlParams;

use crate::{Error, WorkOS};

/// The session's key for a sign-in that went to AuthKit and hasn't come back.
pub(crate) const PENDING_KEY: &str = "workos_sign_in";

/// The state and PKCE verifier of a sign-in, kept in the session until its callback.
#[derive(Serialize, Deserialize)]
pub(crate) struct Pending {
    pub(crate) state: String,
    pub(crate) verifier: String,
}

/// A sign-in through AuthKit, as a handler's argument, as Laravel's `AuthKitLoginRequest` is:
/// `redirect()` sends the browser to AuthKit, which signs the user in by password, a social
/// provider, a magic link or their organization's SSO, and sends them back to `/authenticate`.
/// The package's `/login` route is one line of it:
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel_workos::SignIn;
///
/// pub async fn login(sign_in: SignIn) -> laravel::Result<Redirect> {
///     sign_in.redirect()
/// }
/// ```
///
/// It reads `organization`, `connection`, `domain` and `email` from the query string, so
/// `/login?organization=org_01HXYZ` goes straight to that organization's SSO. A handler of yours
/// can choose them instead, as one that asks for a work email first:
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel_workos::SignIn;
///
/// #[laravel::input]
/// #[validate(anyone)]
/// pub struct WorkEmail {
///     #[validate(required, email)]
///     email: String,
/// }
///
/// pub async fn sso(sign_in: SignIn, Valid(form): Valid<WorkEmail>) -> laravel::Result<Redirect> {
///     sign_in.email(&form.email).redirect()
/// }
/// ```
pub struct SignIn {
    workos: Inject<WorkOS>,
    session: Option<Session>,
    inertia: bool,
    organization: Option<String>,
    connection: Option<String>,
    domain: Option<String>,
    email: Option<String>,
    sign_up: bool,
}

impl SignIn {
    /// Sends the user to their WorkOS organization's SSO, `org_...`.
    ///
    /// ```no_run
    /// # fn example(sign_in: laravel_workos::SignIn) -> laravel::Result<laravel::http::Redirect> {
    /// sign_in.organization("org_01HXYZ").redirect()
    /// # }
    /// ```
    #[must_use]
    pub fn organization(mut self, id: &str) -> Self {
        self.organization = Some(id.to_owned());
        self
    }

    /// Sends the user to an SSO connection, `conn_...`.
    ///
    /// ```no_run
    /// # fn example(sign_in: laravel_workos::SignIn) -> laravel::Result<laravel::http::Redirect> {
    /// sign_in.connection("conn_01HXYZ").redirect()
    /// # }
    /// ```
    #[must_use]
    pub fn connection(mut self, id: &str) -> Self {
        self.connection = Some(id.to_owned());
        self
    }

    /// Sends the user to the SSO of the organization that verified `domain`, as `acme.com`.
    ///
    /// ```no_run
    /// # fn example(sign_in: laravel_workos::SignIn) -> laravel::Result<laravel::http::Redirect> {
    /// sign_in.domain("acme.com").redirect()
    /// # }
    /// ```
    #[must_use]
    pub fn domain(mut self, domain: &str) -> Self {
        self.domain = Some(domain.to_owned());
        self
    }

    /// Fills in the user's email on AuthKit's page, and picks the SSO of their email's domain
    /// when an organization requires it.
    ///
    /// ```no_run
    /// # fn example(sign_in: laravel_workos::SignIn) -> laravel::Result<laravel::http::Redirect> {
    /// sign_in.email("dana@acme.com").redirect()
    /// # }
    /// ```
    #[must_use]
    pub fn email(mut self, email: &str) -> Self {
        self.email = Some(email.to_owned());
        self
    }

    /// Opens AuthKit's sign-up screen instead of its sign-in screen, as `/register` does.
    ///
    /// ```no_run
    /// # fn example(sign_in: laravel_workos::SignIn) -> laravel::Result<laravel::http::Redirect> {
    /// sign_in.sign_up().redirect()
    /// # }
    /// ```
    #[must_use]
    pub const fn sign_up(mut self) -> Self {
        self.sign_up = true;
        self
    }

    /// The redirect to AuthKit. Its state and PKCE verifier stay in the session until the
    /// callback, which checks them. An Inertia visit gets a `409` with `X-Inertia-Location`,
    /// which makes Inertia leave the application with a full page load.
    ///
    /// ```no_run
    /// # fn example(sign_in: laravel_workos::SignIn) -> laravel::Result<laravel::http::Redirect> {
    /// sign_in.redirect()
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotConfigured`] while WorkOS's keys are unset, and with a `500` on a
    /// route without a session: AuthKit's routes belong in the `web` group.
    pub fn redirect(self) -> laravel::Result<Redirect> {
        let session = self.session.ok_or_else(|| {
            laravel::Error::msg(
                "signing in through AuthKit needs a session: use it in routes of the `web` group",
            )
        })?;
        let domain = self.domain.or_else(|| {
            self.email
                .as_deref()
                .and_then(|email| email.rsplit_once('@'))
                .map(|(_, domain)| domain.to_owned())
        });
        let provider = (self.organization.is_none() && self.connection.is_none())
            .then(|| "authkit".to_owned());
        let authorization = self
            .workos
            .client()?
            .authkit()
            .pkce_authorization_url(AuthKitAuthorizationUrlParams {
                redirect_uri: self.workos.redirect_url(),
                provider,
                organization_id: self.organization,
                connection_id: self.connection,
                domain_hint: domain,
                login_hint: self.email,
                screen_hint: self.sign_up.then(|| "sign-up".to_owned()),
                ..AuthKitAuthorizationUrlParams::default()
            })
            .map_err(|error| Error::from_sdk("build AuthKit's URL", &error))?;
        session.put(
            PENDING_KEY,
            Pending {
                state: authorization.state,
                verifier: authorization.code_verifier,
            },
        );
        Ok(away(authorization.url, self.inertia))
    }
}

/// A redirect out of the application. An Inertia visit fetches responses in the background and
/// can't follow one to another site, so it gets a `409` with `X-Inertia-Location` instead, which
/// Inertia answers with a full page load.
pub(crate) fn away(url: String, inertia: bool) -> Redirect {
    if inertia {
        return Redirect::to(url.clone())
            .status(409)
            .with_header("x-inertia-location", url);
    }
    Redirect::to(url)
}

impl<S: Send + Sync> FromRequestParts<S> for SignIn {
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> laravel::Result<Self> {
        let query = parts.uri.query().unwrap_or_default();
        let mut hints: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect();
        let mut hint = |name: &str| hints.remove(name).filter(|value| !value.is_empty());
        Ok(Self {
            workos: WorkOS::current().await?,
            session: parts.extensions.get::<Session>().cloned(),
            inertia: parts.headers.contains_key("x-inertia"),
            organization: hint("organization"),
            connection: hint("connection"),
            domain: hint("domain"),
            email: hint("email"),
            sign_up: false,
        })
    }
}
