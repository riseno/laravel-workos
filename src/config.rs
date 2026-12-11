use std::fmt;

use laravel::config::Section;
use laravel::time::ExactDuration;
use url::Url;

use crate::Error;

/// The callback's path while `WORKOS_REDIRECT_URL` is unset.
pub(crate) const CALLBACK: &str = "/authenticate";

/// WorkOS's settings, each from the environment. `cookie_password` is `None` while
/// `WORKOS_COOKIE_PASSWORD` is unset, and sessions are then sealed with a key derived from
/// `APP_KEY`. `with_config` can change them:
///
/// ```no_run
/// use laravel_workos::WorkOSConfig;
///
/// laravel::Application::configure().with_config(|config, _| {
///     config.section_mut::<WorkOSConfig>().prune_after_days = 90;
/// });
/// ```
#[derive(Clone, Section)]
pub struct WorkOSConfig {
    /// The environment's secret key, `sk_...`, from the WorkOS dashboard's API Keys page.
    #[env("WORKOS_API_KEY")]
    pub api_key: Option<String>,

    /// The environment's client ID, `client_...`, from the same page.
    #[env("WORKOS_CLIENT_ID")]
    pub client_id: Option<String>,

    /// Where AuthKit sends users back, which the dashboard's Redirects page must list: a path,
    /// which is on `APP_URL`, or a URL. The callback route takes its path.
    #[env("WORKOS_REDIRECT_URL", default = "/authenticate")]
    pub redirect_url: Option<String>,

    /// The webhook endpoint's secret, from the dashboard's Webhooks page, which signs each
    /// delivery to `/workos/webhook`.
    #[env("WORKOS_WEBHOOK_SECRET")]
    pub webhook_secret: Option<String>,

    /// The key WorkOS sessions are sealed with, 64 hexadecimal characters. Unset, a key derived
    /// from `APP_KEY` seals them.
    #[env("WORKOS_COOKIE_PASSWORD")]
    pub cookie_password: Option<String>,

    /// How old a webhook's signature may be, as WorkOS's SDKs check it: 180 seconds.
    #[env("WORKOS_WEBHOOK_TOLERANCE", seconds, default = 180)]
    pub webhook_tolerance: ExactDuration,

    /// How many days `workos:prune` keeps processed webhooks.
    #[env("WORKOS_PRUNE_AFTER_DAYS", default = 30)]
    pub prune_after_days: u32,
}

impl WorkOSConfig {
    /// The path of the route AuthKit sends users back to: `WORKOS_REDIRECT_URL`'s, else
    /// `/authenticate`.
    pub(crate) fn callback_path(&self) -> Result<String, Error> {
        let Some(url) = Self::value(&self.redirect_url) else {
            return Ok(CALLBACK.to_owned());
        };
        let parsed = if url.starts_with('/') {
            Url::parse("http://localhost").and_then(|base| base.join(url))
        } else {
            Url::parse(url)
        };
        match parsed {
            Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => {
                Ok(parsed.path().to_owned())
            }
            _ => Err(Error::InvalidConfig(format!(
                "WORKOS_REDIRECT_URL is `{url}`, which isn't a path or an http(s) URL: set it to the callback's URL as the WorkOS dashboard's Redirects list it, such as https://your-app.example/authenticate, or leave it unset for /authenticate on APP_URL"
            ))),
        }
    }

    /// A setting's value, with an empty variable counting as unset.
    pub(crate) fn value(setting: &Option<String>) -> Option<&str> {
        setting
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

/// The secrets show as `[redacted]`, so a debug print or a panic never shows them.
impl fmt::Debug for WorkOSConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let secret = |value: &Option<String>| Self::value(value).map(|_| "[redacted]");
        formatter
            .debug_struct("WorkOSConfig")
            .field("api_key", &secret(&self.api_key))
            .field("client_id", &self.client_id)
            .field("redirect_url", &self.redirect_url)
            .field("webhook_secret", &secret(&self.webhook_secret))
            .field("cookie_password", &secret(&self.cookie_password))
            .field("webhook_tolerance", &self.webhook_tolerance)
            .field("prune_after_days", &self.prune_after_days)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_stay_out_of_debug_output() {
        let config = WorkOSConfig {
            api_key: Some("sk_test_secret".into()),
            client_id: Some("client_123".into()),
            redirect_url: None,
            webhook_secret: Some("whsec_secret".into()),
            cookie_password: Some("ab".repeat(32)),
            webhook_tolerance: std::time::Duration::from_secs(180).into(),
            prune_after_days: 30,
        };
        let printed = format!("{config:?}");
        assert!(printed.contains("client_123"));
        for secret in ["sk_test_secret", "whsec_secret", &"ab".repeat(32)] {
            assert!(!printed.contains(secret), "{printed}");
        }
    }
}
