use std::fmt;

use laravel::config::Section;
use laravel::time::ExactDuration;

/// WorkOS's settings, each from the environment. `with_config` can change them:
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

    /// Where AuthKit sends users back, which the dashboard's Redirects page must list. By
    /// default, the application's `/authenticate` route, on `APP_URL`.
    #[env("WORKOS_REDIRECT_URL")]
    pub redirect_url: Option<String>,

    /// The webhook endpoint's secret, from the dashboard's Webhooks page, which signs each
    /// delivery to `/workos/webhook`.
    #[env("WORKOS_WEBHOOK_SECRET")]
    pub webhook_secret: Option<String>,

    /// The key WorkOS sessions are sealed with, 64 hexadecimal characters. By default, one
    /// derived from `APP_KEY`.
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
