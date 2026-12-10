use std::future::{Future, IntoFuture};
use std::pin::Pin;

use workos::admin_portal::GenerateLinkParams;
use workos::{GenerateLink, GenerateLinkIntent};

use crate::{Error, WorkOS};

/// Starts an Admin Portal link for an organization's IT admin, where they set up SSO, Directory
/// Sync or their domains themselves. Pick what the portal is for, then await it for the link:
///
/// ```no_run
/// use laravel::prelude::*;
///
/// pub async fn setup_sso() -> laravel::Result<Redirect> {
///     let url = laravel_workos::admin_portal("org_01HXYZ").sso().await?;
///     Ok(Redirect::to(url))
/// }
/// ```
///
/// With the `organizations` feature, a laravel-organization `Organization` works in place of its
/// WorkOS id.
pub fn admin_portal(organization: impl Into<PortalOrganization>) -> AdminPortal {
    AdminPortal {
        organization: organization.into(),
    }
}

/// The organization a portal link is for: a WorkOS id (`org_...`), or, with the `organizations`
/// feature, a laravel-organization `Organization` linked to one.
///
/// ```
/// let organization: laravel_workos::PortalOrganization = "org_01HXYZ".into();
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortalOrganization {
    /// WorkOS's id for the organization.
    WorkOS(String),
    /// A laravel-organization organization: its key and name.
    #[cfg(feature = "organizations")]
    Local { id: i64, name: String },
}

impl From<&str> for PortalOrganization {
    fn from(id: &str) -> Self {
        Self::WorkOS(id.to_owned())
    }
}

impl From<String> for PortalOrganization {
    fn from(id: String) -> Self {
        Self::WorkOS(id)
    }
}

impl From<&String> for PortalOrganization {
    fn from(id: &String) -> Self {
        Self::WorkOS(id.clone())
    }
}

#[cfg(feature = "organizations")]
impl From<&laravel_organization::Organization> for PortalOrganization {
    fn from(organization: &laravel_organization::Organization) -> Self {
        Self::Local {
            id: organization.id,
            name: organization.name.clone(),
        }
    }
}

/// [`admin_portal`]'s organization, waiting for what the portal is for.
#[derive(Debug, Clone)]
#[must_use = "pick what the portal is for, as in `admin_portal(id).sso().await?`"]
pub struct AdminPortal {
    organization: PortalOrganization,
}

impl AdminPortal {
    /// A portal that sets up SSO.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal("org_01HXYZ").sso().await?;
    /// # Ok(()) }
    /// ```
    pub fn sso(self) -> PortalLink {
        self.link(GenerateLinkIntent::Sso)
    }

    /// A portal that sets up Directory Sync.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal("org_01HXYZ").directory_sync().await?;
    /// # Ok(()) }
    /// ```
    pub fn directory_sync(self) -> PortalLink {
        self.link(GenerateLinkIntent::Dsync)
    }

    /// A portal that verifies the organization's domains.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal("org_01HXYZ").domain_verification().await?;
    /// # Ok(()) }
    /// ```
    pub fn domain_verification(self) -> PortalLink {
        self.link(GenerateLinkIntent::DomainVerification)
    }

    /// A portal that shows the organization's audit logs.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal("org_01HXYZ").audit_logs().await?;
    /// # Ok(()) }
    /// ```
    pub fn audit_logs(self) -> PortalLink {
        self.link(GenerateLinkIntent::AuditLogs)
    }

    /// A portal that sets up log streams of the audit logs.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal("org_01HXYZ").log_streams().await?;
    /// # Ok(()) }
    /// ```
    pub fn log_streams(self) -> PortalLink {
        self.link(GenerateLinkIntent::LogStreams)
    }

    /// A portal that renews an SSO connection's certificate.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal("org_01HXYZ").certificate_renewal().await?;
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
/// # async fn example() -> laravel::Result<()> {
/// let url = laravel_workos::admin_portal("org_01HXYZ")
///     .sso()
///     .return_url("/settings")
///     .success_url("/settings/sso")
///     .await?;
/// # Ok(()) }
/// ```
#[derive(Debug, Clone)]
#[must_use = "await the link, as in `admin_portal(id).sso().await?`"]
pub struct PortalLink {
    organization: PortalOrganization,
    intent: GenerateLinkIntent,
    return_url: Option<String>,
    success_url: Option<String>,
}

impl PortalLink {
    /// Where the portal's "back" link goes: a path of the application, or a URL.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal("org_01HXYZ").sso().return_url("/settings").await?;
    /// # Ok(()) }
    /// ```
    pub fn return_url(mut self, url: &str) -> Self {
        self.return_url = Some(absolute(url));
        self
    }

    /// Where the portal sends the admin once they're done: a path of the application, or a URL.
    ///
    /// ```no_run
    /// # async fn example() -> laravel::Result<()> {
    /// let url = laravel_workos::admin_portal("org_01HXYZ").sso().success_url("/settings/sso").await?;
    /// # Ok(()) }
    /// ```
    pub fn success_url(mut self, url: &str) -> Self {
        self.success_url = Some(absolute(url));
        self
    }

    // Without the `organizations` feature, a WorkOS id is the only kind of organization.
    #[cfg_attr(
        not(feature = "organizations"),
        allow(clippy::infallible_destructuring_match)
    )]
    async fn generate(self) -> laravel::Result<String> {
        let organization = match self.organization {
            PortalOrganization::WorkOS(id) => id,
            #[cfg(feature = "organizations")]
            PortalOrganization::Local { id, name } => crate::models::organization::workos_id_of(id)
                .await?
                .ok_or(Error::NotLinked(name))?,
        };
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
