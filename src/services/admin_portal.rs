use std::future::{Future, IntoFuture};
use std::pin::Pin;

use workos::admin_portal::GenerateLinkParams;
use workos::{GenerateLink, GenerateLinkIntent};

use crate::{Error, WorkOS, WorkOSSession};

/// The WorkOS role whose members may open their organization's Admin Portal.
const ADMIN: &str = "admin";

/// Starts an Admin Portal link for the signed-in user's WorkOS organization, where its IT admin
/// sets up SSO, Directory Sync or its domains. Pick what the portal is for, then await it for the
/// link:
///
/// ```no_run
/// use laravel::prelude::*;
/// use laravel_workos::WorkOSSession;
///
/// pub async fn setup_sso(workos: WorkOSSession) -> laravel::Result<Redirect> {
///     let url = laravel_workos::admin_portal(&workos).sso().await?;
///     Ok(Redirect::to(url))
/// }
/// ```
///
/// The portal can point the organization's SSO at any identity provider, so the link is only for
/// the session's own organization, and only when the session's WorkOS role there is `admin`;
/// anyone else gets [`Error::NotAdmin`], a `403`. A link for another organization, as for a
/// support tool of yours, comes from the SDK, `WorkOS::client()?.admin_portal()`, which checks
/// nothing, so authorize it yourself.
pub fn admin_portal(workos: &WorkOSSession) -> AdminPortal {
    AdminPortal {
        organization: workos
            .organization_id
            .clone()
            .filter(|_| workos.role.as_deref() == Some(ADMIN)),
    }
}

/// [`admin_portal`]'s organization, waiting for what the portal is for.
#[derive(Debug, Clone)]
#[must_use = "pick what the portal is for, as in `admin_portal(&workos).sso().await?`"]
pub struct AdminPortal {
    /// The session's organization, when the session may open its portal.
    organization: Option<String>,
}

impl AdminPortal {
    /// A portal that sets up SSO.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal(&workos).sso().await?;
    /// # Ok(()) }
    /// ```
    pub fn sso(self) -> PortalLink {
        self.link(GenerateLinkIntent::Sso)
    }

    /// A portal that sets up Directory Sync.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal(&workos).directory_sync().await?;
    /// # Ok(()) }
    /// ```
    pub fn directory_sync(self) -> PortalLink {
        self.link(GenerateLinkIntent::Dsync)
    }

    /// A portal that verifies the organization's domains.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal(&workos).domain_verification().await?;
    /// # Ok(()) }
    /// ```
    pub fn domain_verification(self) -> PortalLink {
        self.link(GenerateLinkIntent::DomainVerification)
    }

    /// A portal that shows the organization's audit logs.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal(&workos).audit_logs().await?;
    /// # Ok(()) }
    /// ```
    pub fn audit_logs(self) -> PortalLink {
        self.link(GenerateLinkIntent::AuditLogs)
    }

    /// A portal that sets up log streams of the audit logs.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal(&workos).log_streams().await?;
    /// # Ok(()) }
    /// ```
    pub fn log_streams(self) -> PortalLink {
        self.link(GenerateLinkIntent::LogStreams)
    }

    /// A portal that renews an SSO connection's certificate.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal(&workos).certificate_renewal().await?;
    /// # Ok(()) }
    /// ```
    pub fn certificate_renewal(self) -> PortalLink {
        self.link(GenerateLinkIntent::CertificateRenewal)
    }

    fn link(self, intent: GenerateLinkIntent) -> PortalLink {
        PortalLink {
            organization: self.organization,
            intent,
            return_url: None,
            success_url: None,
        }
    }
}

/// An Admin Portal link, made when awaited: the URL to send the IT admin to. It works for five
/// minutes, so make it when they click, not ahead of time.
///
/// ```no_run
/// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
/// let url = laravel_workos::admin_portal(&workos)
///     .sso()
///     .return_url("/settings")
///     .success_url("/settings/sso")
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Debug, Clone)]
#[must_use = "await the link, as in `admin_portal(&workos).sso().await?`"]
pub struct PortalLink {
    organization: Option<String>,
    intent: GenerateLinkIntent,
    return_url: Option<String>,
    success_url: Option<String>,
}

impl PortalLink {
    /// Where the portal's "back" link goes: a path of the application, or a URL.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal(&workos).sso().return_url("/settings").await?;
    /// # Ok(()) }
    /// ```
    pub fn return_url(mut self, url: &str) -> Self {
        self.return_url = Some(absolute(url));
        self
    }

    /// Where the portal sends the admin once they're done: a path of the application, or a URL.
    ///
    /// ```no_run
    /// # async fn example(workos: laravel_workos::WorkOSSession) -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal(&workos).sso().success_url("/settings/sso").await?;
    /// # Ok(()) }
    /// ```
    pub fn success_url(mut self, url: &str) -> Self {
        self.success_url = Some(absolute(url));
        self
    }

    async fn generate(self) -> laravel::Result<String> {
        let organization = self.organization.ok_or(Error::NotAdmin)?;
        let link = WorkOS::current()
            .await?
            .client()?
            .admin_portal()
            .generate_link(GenerateLinkParams::new(GenerateLink {
                return_url: self.return_url,
                success_url: self.success_url,
                organization,
                external_user_id: None,
                intent: Some(self.intent),
                it_contact_emails: None,
            }))
            .await
            .map_err(|error| Error::from_sdk("make an Admin Portal link", &error))?;
        Ok(link.link.expose().to_owned())
    }
}

impl IntoFuture for PortalLink {
    type Output = laravel::Result<String>;
    type IntoFuture = Pin<Box<dyn Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.generate())
    }
}

fn absolute(url: &str) -> String {
    if url.starts_with('/') {
        laravel::url::to(url)
    } else {
        url.to_owned()
    }
}
