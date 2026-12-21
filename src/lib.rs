// README.md is this without the lines rustdoc hides, which `tests/readme.rs` checks.
#![doc = include_str!("../docs/crate.md")]

mod config;
mod console;
mod error;
mod events;
mod http;
mod jobs;
mod models;
mod service_provider;
mod services;

pub use crate::config::WorkOSConfig;
pub use crate::error::Error;
pub use crate::events::{
    AuthenticationFactorCreated, AuthenticationFactorDeleted, AuthenticationFactorVerified,
    DirectoryGroupCreated, DirectoryGroupDeleted, DirectoryGroupUpdated, DirectoryUserAddedToGroup,
    DirectoryUserCreated, DirectoryUserDeleted, DirectoryUserRemovedFromGroup,
    DirectoryUserUpdated, MembershipCreated, MembershipDeleted, MembershipUpdated, SessionCreated,
    SessionRevoked, UserCreated, UserDeleted, UserUpdated, WebhookReceived,
};
pub use crate::http::{
    SignIn, ValidateSessionWithWorkOS, WorkOSSession, authenticate, login, logout, register,
    webhook,
};
pub use crate::jobs::ProcessWebhook;
#[cfg(feature = "organizations")]
pub use crate::models::WorkOSOrganization;
// Nameable, so a missing `HasOrganizations` reads as what it is, not as a sealed trait.
#[doc(hidden)]
pub use crate::models::OrganizationsFeature;
pub use crate::models::{HasWorkOSId, Profile, UserKey};
pub use crate::service_provider::WorkOSServiceProvider;
pub use crate::services::{
    AdminPortal, FakeDirectory, FakeDirectoryUser, FakeGroup, FakeMembership, FakeOrganization,
    FakeRequest, FakeSession, FakeSignIn, FakeUser, FakeWebhook, PortalLink, WorkOS, WorkOSFake,
    admin_portal, fake,
};
/// WorkOS's Rust SDK, the `workos` crate, which this package is built on: its types appear in the
/// events and in [`WorkOSSession`], and [`WorkOS::client`] hands out its client.
///
/// ```
/// let user: Option<laravel_workos::workos::User> = None;
/// ```
pub use workos;

/// The package's traits and common types, for `use laravel_workos::prelude::*;`.
///
/// ```
/// use laravel_workos::prelude::*;
/// ```
pub mod prelude {
    #[cfg(feature = "organizations")]
    pub use crate::WorkOSOrganization;
    pub use crate::{
        HasWorkOSId, Profile, SignIn, WorkOS, WorkOSServiceProvider, WorkOSSession, admin_portal,
    };
}
