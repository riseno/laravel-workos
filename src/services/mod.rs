//! WorkOS itself: the service that holds the SDK's client, the transport it sends through, the
//! Admin Portal, and the fake.

mod admin_portal;
mod fake;
mod service;
mod transport;

pub use self::admin_portal::{AdminPortal, PortalLink, admin_portal};
pub use self::fake::{
    FakeDirectory, FakeDirectoryUser, FakeGroup, FakeMembership, FakeOrganization, FakeRequest,
    FakeSession, FakeSignIn, FakeUser, FakeWebhook, WorkOSFake, fake,
};
pub use self::service::WorkOS;
