use laravel::errors::Status;

/// What can go wrong between the application and WorkOS, each with its HTTP status and a message
/// that says what to do next. Keys, the cookie password and tokens never appear in one.
///
/// ```
/// let error = laravel_workos::Error::NotConfigured("WORKOS_API_KEY");
/// assert!(error.to_string().contains("set WORKOS_API_KEY"));
/// ```
#[derive(Debug, thiserror::Error, Status)]
#[non_exhaustive]
pub enum Error {
    /// A setting WorkOS needs is missing: the variable to set.
    #[error("WorkOS isn't configured: set {0} in the environment. {hint}", hint = where_to_find(.0))]
    #[status(500)]
    NotConfigured(&'static str),

    /// A setting has a value that can't work.
    #[error("{0}")]
    #[status(500)]
    InvalidConfig(String),

    /// The callback's state isn't the one this browser's sign-in started with: an old or copied
    /// link, or a sign-in started in another browser.
    #[error("This sign-in has expired or was started in another browser. Sign in again.")]
    #[status(403)]
    InvalidState,

    /// AuthKit sent the user back without signing them in, as when they cancel; WorkOS's
    /// description of why.
    #[error("The sign-in didn't complete: {0}. Sign in again.")]
    #[status(403)]
    SignInFailed(String),

    /// WorkOS refused a request or couldn't be reached: what it said, and its request id.
    #[error("WorkOS {0}")]
    #[status(502)]
    WorkOS(String),

    /// A webhook whose `WorkOS-Signature` doesn't match its body and the secret.
    #[error(
        "The webhook's WorkOS-Signature doesn't verify ({0}): check that WORKOS_WEBHOOK_SECRET is this endpoint's secret on the WorkOS dashboard's Webhooks page."
    )]
    #[status(400)]
    InvalidSignature(String),

    /// A webhook signed further from this server's time than `WORKOS_WEBHOOK_TOLERANCE` allows:
    /// how many seconds.
    #[error(
        "The webhook was signed {0} seconds away from this server's clock, more than WORKOS_WEBHOOK_TOLERANCE allows: check that the server's clock is right and that WORKOS_WEBHOOK_TOLERANCE isn't too short. A delivery someone kept and sent again later is refused on purpose."
    )]
    #[status(400)]
    StaleSignature(u64),

    /// A webhook body that isn't a WorkOS event.
    #[error("The webhook isn't a WorkOS event: {0}")]
    #[status(400)]
    InvalidWebhook(String),

    /// Someone asked for an Admin Portal link who isn't an admin of their session's WorkOS
    /// organization, or whose session is in none.
    #[error(
        "Only an admin of a WorkOS organization can open its Admin Portal: sign in to the organization as one of its admins."
    )]
    #[status(403)]
    NotAdmin,

    /// A page that takes a [`WorkOSSession`](crate::WorkOSSession) was opened by a user signed in
    /// another way, as with a password or `acting_as`: sending them to `/login`, which sends a
    /// signed-in user back, would loop.
    #[error(
        "This page needs a WorkOS sign-in, and you're signed in another way: sign out, then sign in through WorkOS."
    )]
    #[status(403)]
    NoWorkOSSession,

    /// Someone signed in with an email that an account here already has, which their WorkOS user
    /// can't take: WorkOS hasn't verified the address, the account hasn't either, or the account
    /// is linked to another WorkOS user. A `403`, as the other refused sign-ins are, so the
    /// application's error page shows the message.
    #[error(
        "An account with {0} already exists, and this sign-in can't be linked to it: verify the email address on that account first, and with WorkOS, or sign in to it as you did before."
    )]
    #[status(403)]
    AccountExists(String),

    /// A user model the package can't create users of: what to change.
    #[error("{0}")]
    #[status(500)]
    UserModel(String),
}

/// Where the setting `variable` comes from, for [`Error::NotConfigured`].
fn where_to_find(variable: &str) -> &'static str {
    match variable {
        "WORKOS_WEBHOOK_SECRET" => {
            "It's the endpoint's secret, on the WorkOS dashboard's Webhooks page. An application that never receives webhooks can turn the route off with `WorkOSServiceProvider::without_webhooks()`."
        }
        "WORKOS_API_KEY" | "WORKOS_CLIENT_ID" => "It's on the WorkOS dashboard's API Keys page.",
        "APP_KEY (or WORKOS_COOKIE_PASSWORD)" => {
            "Sessions are sealed with WORKOS_COOKIE_PASSWORD, 64 hexadecimal characters from `openssl rand -hex 32`, or with a key derived from APP_KEY."
        }
        _ => "",
    }
}

impl Error {
    /// An error of the SDK's as one of ours, a `502` that says what failed: WorkOS's status, code,
    /// message and request id, never the request it answered, which may hold a key or a token.
    /// `context` is what the call was for, as "read the organization".
    ///
    /// ```no_run
    /// # async fn example(client: laravel_workos::workos::Client) -> laravel::Result<()> {
    /// use laravel_workos::Error;
    ///
    /// let organization = client
    ///     .organizations()
    ///     .get_organization("org_01HXYZ")
    ///     .await
    ///     .map_err(|error| Error::from_sdk("read the organization", &error))?;
    /// # Ok(()) }
    /// ```
    pub fn from_sdk(context: &str, error: &workos::Error) -> Self {
        let Some(api) = error.api() else {
            // A body the SDK can't read could be an answer that holds tokens, which serde's
            // message would quote, so only the kind of failure is kept.
            return Self::WorkOS(match error {
                workos::Error::Decode(_) => {
                    format!("answered in a shape the SDK doesn't read, to {context}")
                }
                workos::Error::Network(error) => {
                    format!("couldn't be reached to {context}: {error}")
                }
                _ => format!("couldn't {context}: {error}"),
            });
        };
        let mut message = format!("refused to {context} ({}", api.status);
        if let Some(code) = &api.code {
            message.push_str(&format!(" {code}"));
        }
        message.push_str(&format!("): {}", api.message));
        if let Some(id) = &api.request_id {
            message.push_str(&format!(" (request id {id})"));
        }
        Self::WorkOS(message)
    }
}
