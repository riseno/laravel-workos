//! The package's tables, and the application's user as WorkOS knows them.

pub(crate) mod directory;
#[cfg(feature = "organizations")]
pub(crate) mod organization;
pub(crate) mod session;
pub(crate) mod user;
pub(crate) mod webhook_event;

/// `text` cut to the 255 characters of a `string` column: MySQL's `INSERT IGNORE` cuts a longer
/// one itself, and PostgreSQL refuses it, so the same name is kept on every database.
pub(crate) fn fit(text: &str) -> &str {
    text.char_indices()
        .nth(255)
        .map_or(text, |(end, _)| &text[..end])
}

#[cfg(feature = "organizations")]
pub use self::organization::WorkOSOrganization;
pub use self::user::{HasWorkOSId, OrganizationsFeature, Profile, UserKey};
