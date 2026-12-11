use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use laravel::config::Config;
use laravel::container::Inject;
use sha2::{Digest, Sha256};

use super::fake::FakeState;
use super::transport::Transport;
use crate::config::CALLBACK;
use crate::{Error, WorkOSConfig};

/// The application's WorkOS: its settings, and the SDK's client built from them. Inject it for
/// anything the package doesn't do itself:
///
/// ```no_run
/// use laravel::container::Inject;
/// use laravel_workos::WorkOS;
///
/// pub async fn show(workos: Inject<WorkOS>) -> laravel::Result<String> {
///     let organization = workos
///         .client()?
///         .organizations()
///         .get_organization("org_01HXYZ")
///         .await
///         .map_err(|error| laravel_workos::Error::from_sdk("read the organization", &error))?;
///     Ok(organization.name)
/// }
/// ```
pub struct WorkOS {
    config: WorkOSConfig,
    /// The configured cookie password, else one derived from `APP_KEY`.
    cookie_password: Option<String>,
    client: OnceLock<workos::Client>,
    fake: Mutex<Option<Arc<FakeState>>>,
}

impl WorkOS {
    pub(crate) fn new(config: &Config) -> Self {
        let section = config.section::<WorkOSConfig>().clone();
        let cookie_password = WorkOSConfig::value(&section.cookie_password)
            .map(str::to_owned)
            .or_else(|| config.app.key.as_deref().map(derive_cookie_password));
        Self {
            config: section,
            cookie_password,
            client: OnceLock::new(),
            fake: Mutex::new(None),
        }
    }

    /// The application's WorkOS, from the container.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let workos = laravel_workos::WorkOS::current().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails when the application doesn't register the
    /// [`WorkOSServiceProvider`](crate::WorkOSServiceProvider).
    pub async fn current() -> laravel::Result<Inject<Self>> {
        laravel::resolve::<Self>().await
    }

    /// The settings it was built from.
    ///
    /// ```no_run
    /// # fn example(workos: &laravel_workos::WorkOS) {
    /// let days = workos.config().prune_after_days;
    /// # }
    /// ```
    #[must_use]
    pub const fn config(&self) -> &WorkOSConfig {
        &self.config
    }

    /// WorkOS's own client, configured from the environment and sending through the framework's
    /// HTTP client; under [`fake()`](crate::fake), the fake's.
    ///
    /// ```no_run
    /// # async fn example(workos: &laravel_workos::WorkOS) -> laravel::Result<()> {
    /// let users = workos.client()?.user_management();
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NotConfigured`] while `WORKOS_API_KEY` or `WORKOS_CLIENT_ID` is unset,
    /// and with [`Error::InvalidConfig`] for a key that can't be sent in a header.
    pub fn client(&self) -> Result<workos::Client, Error> {
        if let Some(fake) = self.faked() {
            return Ok(fake.client.clone());
        }
        if let Some(client) = self.client.get() {
            return Ok(client.clone());
        }
        let api_key = WorkOSConfig::value(&self.config.api_key)
            .ok_or(Error::NotConfigured("WORKOS_API_KEY"))?;
        let client_id = WorkOSConfig::value(&self.config.client_id)
            .ok_or(Error::NotConfigured("WORKOS_CLIENT_ID"))?;
        let client = workos::Client::builder()
            .api_key(api_key)
            .client_id(client_id)
            .transport(Arc::new(Transport))
            .try_build()
            .map_err(|_| {
                Error::InvalidConfig(
                    "WORKOS_API_KEY can't be sent in a header: copy the key again from the WorkOS dashboard"
                        .to_owned(),
                )
            })?;
        Ok(self.client.get_or_init(|| client).clone())
    }

    /// The WorkOS organization `id`, as WorkOS has it now.
    pub(crate) async fn organization(&self, id: &str) -> laravel::Result<workos::Organization> {
        Ok(self
            .client()?
            .organizations()
            .get_organization(id)
            .await
            .map_err(|error| Error::from_sdk("read the organization", &error))?)
    }

    /// The password the WorkOS sessions are sealed with.
    pub(crate) fn cookie_password(&self) -> Result<&str, Error> {
        self.cookie_password
            .as_deref()
            .ok_or(Error::NotConfigured("APP_KEY (or WORKOS_COOKIE_PASSWORD)"))
    }

    /// The secret webhooks are signed with: the configured one, else the fake's.
    pub(crate) fn webhook_secret(&self) -> Result<String, Error> {
        if let Some(secret) = WorkOSConfig::value(&self.config.webhook_secret) {
            return Ok(secret.to_owned());
        }
        self.faked()
            .map(|_| super::fake::WEBHOOK_SECRET.to_owned())
            .ok_or(Error::NotConfigured("WORKOS_WEBHOOK_SECRET"))
    }

    /// Where AuthKit sends users back.
    pub(crate) fn redirect_url(&self) -> String {
        let url = WorkOSConfig::value(&self.config.redirect_url).unwrap_or(CALLBACK);
        if url.starts_with('/') {
            laravel::url::to(url)
        } else {
            url.to_owned()
        }
    }

    pub(crate) fn faked(&self) -> Option<Arc<FakeState>> {
        self.fake
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn fake_with(&self, state: Arc<FakeState>) {
        *self.fake.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
    }

    /// Makes WorkOS real again, unless a newer fake replaced `state`.
    pub(crate) fn unfake(&self, state: &Arc<FakeState>) {
        let mut fake = self.fake.lock().unwrap_or_else(PoisonError::into_inner);
        if fake
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, state))
        {
            *fake = None;
        }
    }

    /// The configured client ID, or the fake's.
    pub(crate) fn client_id(&self) -> String {
        WorkOSConfig::value(&self.config.client_id)
            .unwrap_or(super::fake::CLIENT_ID)
            .to_owned()
    }
}

/// A 32-byte key, as hex, that only this application's `APP_KEY` gives.
fn derive_cookie_password(app_key: &str) -> String {
    hex::encode(Sha256::digest(format!(
        "laravel-workos sessions\0{app_key}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_derived_password_is_what_sealing_takes() {
        let password = derive_cookie_password("base64:c2VjcmV0");
        assert_eq!(password.len(), 64);
        assert_ne!(password, derive_cookie_password("base64:b3RoZXI="));
        let sealed = workos::seal(&"hi", &password).expect("a 64-hex password seals");
        assert_eq!(
            workos::unseal::<String>(&sealed, &password).ok().as_deref(),
            Some("hi")
        );
    }
}
