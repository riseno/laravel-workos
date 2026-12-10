//! WorkOS itself: the service that holds the SDK's client, the transport it sends through, the
//! Admin Portal, and the fake.

mod admin_portal;
mod fake;
mod service;
mod transport;

pub use self::admin_portal::{AdminPortal, PortalLink, PortalOrganization, admin_portal};
pub use self::fake::{FakeRequest, FakeUser, FakeWebhook, WorkOSFake, fake};
pub use self::service::WorkOS;
