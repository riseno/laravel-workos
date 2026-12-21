//! The Laravel events the webhooks become, dispatched after the package has synced what each
//! WorkOS event changes, from the transaction that marks the event processed, so a listener runs
//! once the change is committed. Listeners run at least once: when one fails, the event is
//! processed again on the job's retry, and its listeners run again, as Laravel's webhook packages
//! do. Every event carries WorkOS's `event_id` (`WebhookReceived` its `event.id`), the same on
//! every retry, for a listener that must act once to remember.

use laravel::event::Event;
use laravel::queue::Queueable;
use serde::{Deserialize, Serialize};

/// A user of AuthKit was created.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn welcome(event: Event<laravel_workos::UserCreated>) {
///     tracing::info!(email = event.user.email, local = ?event.user_id, "a WorkOS user signed up");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct UserCreated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The user, as WorkOS has them.
    pub user: workos::User,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// A user of AuthKit changed: their email, name or picture. The package has updated the local user.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn changed(event: Event<laravel_workos::UserUpdated>) {
///     tracing::info!(email = event.user.email, "a WorkOS user changed");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct UserUpdated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The user, as WorkOS has them now.
    pub user: workos::User,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// A user of AuthKit was deleted. The package has ended their sessions; the local user stays,
/// for a listener of yours to delete or keep.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn gone(event: Event<laravel_workos::UserDeleted>) {
///     tracing::info!(local = ?event.user_id, "a WorkOS user was deleted");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct UserDeleted {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The user, as WorkOS had them.
    pub user: workos::User,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// Someone joined a WorkOS organization (`organization_membership.created`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn joined(event: Event<laravel_workos::MembershipCreated>) {
///     tracing::info!(organization = event.membership.organization_id, role = event.membership.role.slug, "joined");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct MembershipCreated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The membership: its organization, user and role.
    pub membership: workos::OrganizationMembershipCreatedData,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// A WorkOS membership changed, as its role or status (`organization_membership.updated`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn changed(event: Event<laravel_workos::MembershipUpdated>) {
///     tracing::info!(role = event.membership.role.slug, "a membership changed");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct MembershipUpdated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The membership as it is now.
    pub membership: workos::OrganizationMembershipUpdatedData,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// Someone left a WorkOS organization (`organization_membership.deleted`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn left(event: Event<laravel_workos::MembershipDeleted>) {
///     tracing::info!(organization = event.membership.organization_id, "left");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct MembershipDeleted {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The membership as it was.
    pub membership: workos::OrganizationMembershipDeletedData,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// A directory provisioned someone (`dsync.user.created`). The package has made or linked their
/// local user.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn provisioned(event: Event<laravel_workos::DirectoryUserCreated>) {
///     tracing::info!(email = ?event.directory_user.email, local = ?event.user_id, "provisioned");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct DirectoryUserCreated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The directory's user.
    pub directory_user: workos::DirectoryUser,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// A directory's user changed (`dsync.user.updated`); a state other than `active` deprovisions
/// them.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn changed(event: Event<laravel_workos::DirectoryUserUpdated>) {
///     tracing::info!(state = %event.directory_user.state, "a directory user changed");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct DirectoryUserUpdated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The directory's user as they are now, with what changed in `previous_attributes`.
    pub directory_user: workos::DsyncUserUpdatedData,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// A directory deprovisioned someone (`dsync.user.deleted`). The package has taken them out of
/// the organization, and kept their local user unless told otherwise.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn deprovisioned(event: Event<laravel_workos::DirectoryUserDeleted>) {
///     tracing::info!(local = ?event.user_id, "deprovisioned");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct DirectoryUserDeleted {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The directory's user as they were.
    pub directory_user: workos::DirectoryUser,
    /// The local user's key, when the person had one.
    pub user_id: Option<i64>,
}

/// A directory's group was created (`dsync.group.created`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn created(event: Event<laravel_workos::DirectoryGroupCreated>) {
///     tracing::info!(group = event.group.name, "a directory group was created");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct DirectoryGroupCreated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The group.
    pub group: workos::DirectoryGroup,
}

/// A directory's group changed, as its name (`dsync.group.updated`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn renamed(event: Event<laravel_workos::DirectoryGroupUpdated>) {
///     tracing::info!(group = event.group.name, "a directory group changed");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct DirectoryGroupUpdated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The group as it is now.
    pub group: workos::DsyncGroupUpdatedData,
}

/// A directory's group was deleted (`dsync.group.deleted`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn deleted(event: Event<laravel_workos::DirectoryGroupDeleted>) {
///     tracing::info!(group = event.group.name, "a directory group was deleted");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct DirectoryGroupDeleted {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The group as it was.
    pub group: workos::DirectoryGroup,
}

/// Someone was added to a directory group (`dsync.group.user_added`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn added(event: Event<laravel_workos::DirectoryUserAddedToGroup>) {
///     tracing::info!(group = event.group.name, "added to a group");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct DirectoryUserAddedToGroup {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The directory's user.
    pub directory_user: workos::DirectoryUser,
    /// The group.
    pub group: workos::DirectoryGroup,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// Someone was removed from a directory group (`dsync.group.user_removed`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn removed(event: Event<laravel_workos::DirectoryUserRemovedFromGroup>) {
///     tracing::info!(group = event.group.name, "removed from a group");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct DirectoryUserRemovedFromGroup {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The directory's user.
    pub directory_user: workos::DirectoryUser,
    /// The group.
    pub group: workos::DirectoryGroup,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// Someone signed in, anywhere AuthKit signs them in (`session.created`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn signed_in(event: Event<laravel_workos::SessionCreated>) {
///     tracing::info!(session = event.session.id, ip = ?event.session.ip_address, "signed in");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct SessionCreated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The session.
    pub session: workos::SessionCreatedData,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// A session ended at WorkOS (`session.revoked`). The package ends it here too: its browser is
/// signed out at its next request.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn ended(event: Event<laravel_workos::SessionRevoked>) {
///     tracing::info!(session = event.session.id, "a session was revoked");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct SessionRevoked {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The session.
    pub session: workos::SessionRevokedData,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// Someone enrolled a multi-factor authentication factor (`authentication_factor.created`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn factor_enrolled(event: Event<laravel_workos::AuthenticationFactorCreated>) {
///     tracing::info!(factor = event.factor.id, "factor_enrolled");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct AuthenticationFactorCreated {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The multi-factor authentication factor.
    pub factor: workos::AuthenticationFactor,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// A multi-factor authentication factor was removed (`authentication_factor.deleted`).
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn factor_removed(event: Event<laravel_workos::AuthenticationFactorDeleted>) {
///     tracing::info!(factor = event.factor.id, "factor_removed");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct AuthenticationFactorDeleted {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The multi-factor authentication factor.
    pub factor: workos::AuthenticationFactor,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// Someone passed a multi-factor challenge with a factor (`authentication_factor.verified`); the factor's `last_verified_at` is the time.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn factor_verified(event: Event<laravel_workos::AuthenticationFactorVerified>) {
///     tracing::info!(factor = event.factor.id, "factor_verified");
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct AuthenticationFactorVerified {
    /// WorkOS's id for the event, `event_...`.
    pub event_id: String,
    /// The multi-factor authentication factor.
    pub factor: workos::AuthenticationFactor,
    /// The local user's key, when the person has one.
    pub user_id: Option<i64>,
}

/// Every verified webhook, whatever its event, as the SDK's `EventSchema`: the way to handle the
/// events the package has no type for, such as `organization.updated` or `connection.activated`.
///
/// ```no_run
/// use laravel::event::{Event, listener};
///
/// #[listener]
/// pub async fn received(event: Event<laravel_workos::WebhookReceived>) {
///     if event.event.event == "connection.activated" {
///         tracing::info!(data = ?event.event.data, "an SSO connection is live");
///     }
/// }
/// ```
#[derive(Debug, Clone, Event, Queueable, Serialize, Deserialize)]
pub struct WebhookReceived {
    /// The event, as WorkOS sent it.
    pub event: workos::EventSchema,
}
