//! The routes, the session middleware and the extractors.

mod controllers;
mod middleware;
mod session;
mod sign_in;
mod webhook;

pub use self::controllers::{authenticate, login, logout, register};
pub(crate) use self::middleware::RedirectIfSignedIn;
pub use self::middleware::ValidateSessionWithWorkOS;
pub use self::session::WorkOSSession;
pub(crate) use self::session::claims;
pub use self::sign_in::SignIn;
pub use self::webhook::webhook;
