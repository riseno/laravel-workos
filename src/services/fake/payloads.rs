//! The data of every webhook the package handles, besides [`FakeUser`](super::FakeUser)'s, shaped
//! as WorkOS sends each event and dated now, by the application's clock, so a later one is newer.
//! The directory's events follow WorkOS's documentation, as no live directory has sent one yet.

use laravel_core::clock::system_now;
use serde_json::{Value, json};

use super::iso;

/// When the fake's objects were created.
const CREATED_AT: &str = "2026-01-01T00:00:00.000Z";

/// A member of a WorkOS organization, for the `organization_membership.*` webhooks: active, with
/// the role `member`, unless set. Sent through the fake, it changes what the fake's next refresh
/// of the user's session carries, as WorkOS's would.
///
/// ```no_run
/// # async fn example(app: laravel::Application) {
/// # use laravel::testing::prelude::*;
/// use laravel_workos::FakeMembership;
///
/// let workos = laravel_workos::fake();
/// workos
///     .webhook("organization_membership.updated", FakeMembership::new("user_01", "org_01").role("admin"))
///     .send(&app)
///     .await
///     .assert_ok();
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeMembership {
    user: String,
    organization: String,
    role: String,
    status: &'static str,
}

impl FakeMembership {
    /// The WorkOS user `user`'s membership of the organization `organization`.
    ///
    /// ```
    /// let membership = laravel_workos::FakeMembership::new("user_01", "org_01");
    /// ```
    #[must_use]
    pub fn new(user: &str, organization: &str) -> Self {
        Self {
            user: user.to_owned(),
            organization: organization.to_owned(),
            role: "member".to_owned(),
            status: "active",
        }
    }

    /// Their role's slug there.
    ///
    /// ```
    /// let membership = laravel_workos::FakeMembership::new("user_01", "org_01").role("admin");
    /// ```
    #[must_use]
    pub fn role(mut self, slug: &str) -> Self {
        slug.clone_into(&mut self.role);
        self
    }

    /// Invited, and not a member until they accept.
    ///
    /// ```
    /// let membership = laravel_workos::FakeMembership::new("user_01", "org_01").pending();
    /// ```
    #[must_use]
    pub const fn pending(mut self) -> Self {
        self.status = "pending";
        self
    }

    /// No longer a member, as WorkOS's deactivated memberships.
    ///
    /// ```
    /// let membership = laravel_workos::FakeMembership::new("user_01", "org_01").inactive();
    /// ```
    #[must_use]
    pub const fn inactive(mut self) -> Self {
        self.status = "inactive";
        self
    }
}

impl From<FakeMembership> for Value {
    fn from(membership: FakeMembership) -> Self {
        json!({
            "object": "organization_membership",
            "id": format!("om_{}_{}", membership.user, membership.organization),
            "user_id": membership.user,
            "organization_id": membership.organization,
            "status": membership.status,
            "role": { "slug": membership.role },
            "roles": [{ "slug": membership.role }],
            "custom_attributes": {},
            "directory_managed": false,
            "created_at": CREATED_AT,
            "updated_at": iso(system_now()),
        })
    }
}

/// A user of a WorkOS directory, for the `dsync.user.*` webhooks: active, with the email
/// `{id}@example.com`, in the directory `directory_fake` of the organization `org_fake`, unless
/// set. Directory Sync provisions them only on a domain the organization verified, as
/// [`WorkOSFake::verified_domain`](super::WorkOSFake::verified_domain) does.
///
/// ```no_run
/// # async fn example(app: laravel::Application) {
/// # use laravel::testing::prelude::*;
/// use laravel_workos::FakeDirectoryUser;
///
/// let workos = laravel_workos::fake().verified_domain("org_01", "acme.com");
/// let eve = FakeDirectoryUser::new("directory_user_01").email("eve@acme.com").organization("org_01");
/// workos.webhook("dsync.user.created", eve).send(&app).await.assert_ok();
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeDirectoryUser {
    id: String,
    email: String,
    first_name: Option<String>,
    last_name: Option<String>,
    organization: String,
    directory: String,
    state: &'static str,
}

impl FakeDirectoryUser {
    /// The directory user `id`, such as `directory_user_01`.
    ///
    /// ```
    /// let eve = laravel_workos::FakeDirectoryUser::new("directory_user_01");
    /// ```
    #[must_use]
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            email: format!("{id}@example.com"),
            first_name: None,
            last_name: None,
            organization: "org_fake".to_owned(),
            directory: "directory_fake".to_owned(),
            state: "active",
        }
    }

    /// Their email address.
    ///
    /// ```
    /// let eve = laravel_workos::FakeDirectoryUser::new("directory_user_01").email("eve@acme.com");
    /// ```
    #[must_use]
    pub fn email(mut self, email: &str) -> Self {
        email.clone_into(&mut self.email);
        self
    }

    /// Their name: the first word is the first name, the rest the last name.
    ///
    /// ```
    /// let eve = laravel_workos::FakeDirectoryUser::new("directory_user_01").name("Eve Adams");
    /// ```
    #[must_use]
    pub fn name(mut self, name: &str) -> Self {
        let (first, last) = name.split_once(' ').unwrap_or((name, ""));
        self.first_name = Some(first.to_owned());
        self.last_name = (!last.is_empty()).then(|| last.to_owned());
        self
    }

    /// The WorkOS organization whose directory lists them.
    ///
    /// ```
    /// let eve = laravel_workos::FakeDirectoryUser::new("directory_user_01").organization("org_01");
    /// ```
    #[must_use]
    pub fn organization(mut self, id: &str) -> Self {
        id.clone_into(&mut self.organization);
        self
    }

    /// The directory that lists them.
    ///
    /// ```
    /// let eve = laravel_workos::FakeDirectoryUser::new("directory_user_01").directory("directory_01");
    /// ```
    #[must_use]
    pub fn directory(mut self, id: &str) -> Self {
        id.clone_into(&mut self.directory);
        self
    }

    /// Suspended in the directory, which deprovisions them.
    ///
    /// ```
    /// let eve = laravel_workos::FakeDirectoryUser::new("directory_user_01").suspended();
    /// ```
    #[must_use]
    pub const fn suspended(mut self) -> Self {
        self.state = "suspended";
        self
    }
}

impl From<FakeDirectoryUser> for Value {
    fn from(user: FakeDirectoryUser) -> Self {
        json!({
            "id": user.id,
            "directory_id": user.directory,
            "organization_id": user.organization,
            "idp_id": user.id,
            "email": user.email,
            "first_name": user.first_name,
            "last_name": user.last_name,
            "state": user.state,
            "created_at": CREATED_AT,
            "updated_at": iso(system_now()),
            "custom_attributes": {},
        })
    }
}

/// A group of a WorkOS directory, for the `dsync.group.*` webhooks, in the directory
/// `directory_fake` of the organization `org_fake` unless set. [`member`](Self::member) makes the
/// data of `dsync.group.user_added` and `dsync.group.user_removed`.
///
/// ```no_run
/// # async fn example(app: laravel::Application) {
/// # use laravel::testing::prelude::*;
/// use laravel_workos::{FakeDirectoryUser, FakeGroup};
///
/// let workos = laravel_workos::fake().verified_domain("org_fake", "example.com");
/// let admins = FakeGroup::new("directory_group_01", "IT Admins");
/// workos
///     .webhook("dsync.group.user_added", admins.member(FakeDirectoryUser::new("directory_user_01")))
///     .send(&app)
///     .await
///     .assert_ok();
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeGroup {
    id: String,
    name: String,
    organization: String,
    directory: String,
}

impl FakeGroup {
    /// The directory group `id`, named `name`.
    ///
    /// ```
    /// let admins = laravel_workos::FakeGroup::new("directory_group_01", "IT Admins");
    /// ```
    #[must_use]
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            organization: "org_fake".to_owned(),
            directory: "directory_fake".to_owned(),
        }
    }

    /// The WorkOS organization whose directory has it.
    ///
    /// ```
    /// let admins = laravel_workos::FakeGroup::new("directory_group_01", "IT Admins").organization("org_01");
    /// ```
    #[must_use]
    pub fn organization(mut self, id: &str) -> Self {
        id.clone_into(&mut self.organization);
        self
    }

    /// The directory that has it.
    ///
    /// ```
    /// let admins = laravel_workos::FakeGroup::new("directory_group_01", "IT Admins").directory("directory_01");
    /// ```
    #[must_use]
    pub fn directory(mut self, id: &str) -> Self {
        id.clone_into(&mut self.directory);
        self
    }

    /// The data of `dsync.group.user_added` and `dsync.group.user_removed`: `user` and this
    /// group, which the event's time dates.
    ///
    /// ```
    /// use laravel_workos::{FakeDirectoryUser, FakeGroup};
    ///
    /// let data = FakeGroup::new("directory_group_01", "IT Admins").member(FakeDirectoryUser::new("directory_user_01"));
    /// assert_eq!(data["group"]["name"], "IT Admins");
    /// ```
    #[must_use]
    pub fn member(&self, user: FakeDirectoryUser) -> Value {
        json!({
            "directory_id": self.directory,
            "user": Value::from(user),
            "group": Value::from(self.clone()),
        })
    }
}

impl From<FakeGroup> for Value {
    fn from(group: FakeGroup) -> Self {
        json!({
            "id": group.id,
            "idp_id": group.id,
            "directory_id": group.directory,
            "organization_id": group.organization,
            "name": group.name,
            "created_at": CREATED_AT,
            "updated_at": iso(system_now()),
        })
    }
}

/// A WorkOS directory of an organization, for `dsync.deleted`.
///
/// ```no_run
/// # async fn example(app: laravel::Application) {
/// # use laravel::testing::prelude::*;
/// use laravel_workos::FakeDirectory;
///
/// let workos = laravel_workos::fake();
/// workos.webhook("dsync.deleted", FakeDirectory::new("directory_fake", "org_fake")).send(&app).await.assert_ok();
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeDirectory {
    id: String,
    organization: String,
}

impl FakeDirectory {
    /// The directory `id` of the WorkOS organization `organization`.
    ///
    /// ```
    /// let directory = laravel_workos::FakeDirectory::new("directory_01", "org_01");
    /// ```
    #[must_use]
    pub fn new(id: &str, organization: &str) -> Self {
        Self {
            id: id.to_owned(),
            organization: organization.to_owned(),
        }
    }
}

impl From<FakeDirectory> for Value {
    fn from(directory: FakeDirectory) -> Self {
        json!({
            "object": "directory",
            "id": directory.id,
            "organization_id": directory.organization,
            "type": "generic scim v2.0",
            "state": "deleting",
            "name": format!("{}'s directory", directory.organization),
            "created_at": CREATED_AT,
            "updated_at": iso(system_now()),
        })
    }
}

/// A WorkOS organization, for `organization.updated` and `organization.deleted`.
///
/// ```no_run
/// # async fn example(app: laravel::Application) {
/// # use laravel::testing::prelude::*;
/// use laravel_workos::FakeOrganization;
///
/// let workos = laravel_workos::fake();
/// workos.webhook("organization.updated", FakeOrganization::new("org_01", "Acme Inc.")).send(&app).await.assert_ok();
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeOrganization {
    id: String,
    name: String,
}

impl FakeOrganization {
    /// The organization `id`, named `name`.
    ///
    /// ```
    /// let acme = laravel_workos::FakeOrganization::new("org_01", "Acme");
    /// ```
    #[must_use]
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
        }
    }
}

impl From<FakeOrganization> for Value {
    fn from(organization: FakeOrganization) -> Self {
        json!({
            "object": "organization",
            "id": organization.id,
            "name": organization.name,
            "domains": [],
            "created_at": CREATED_AT,
            "updated_at": iso(system_now()),
        })
    }
}

/// A WorkOS session of a user, for `session.created` and `session.revoked`; `session.revoked`
/// signs out the browser whose sign-in it is, as [`FakeUser::session`](super::FakeUser::session)
/// names one.
///
/// ```no_run
/// # async fn example(app: laravel::Application) {
/// # use laravel::testing::prelude::*;
/// use laravel_workos::FakeSession;
///
/// let workos = laravel_workos::fake();
/// workos.webhook("session.revoked", FakeSession::new("session_01", "user_01")).send(&app).await.assert_ok();
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeSession {
    id: String,
    user: String,
    organization: Option<String>,
}

impl FakeSession {
    /// The session `id` of the WorkOS user `user`.
    ///
    /// ```
    /// let session = laravel_workos::FakeSession::new("session_01", "user_01");
    /// ```
    #[must_use]
    pub fn new(id: &str, user: &str) -> Self {
        Self {
            id: id.to_owned(),
            user: user.to_owned(),
            organization: None,
        }
    }

    /// The organization the session is in.
    ///
    /// ```
    /// let session = laravel_workos::FakeSession::new("session_01", "user_01").organization("org_01");
    /// ```
    #[must_use]
    pub fn organization(mut self, id: &str) -> Self {
        self.organization = Some(id.to_owned());
        self
    }
}

impl From<FakeSession> for Value {
    fn from(session: FakeSession) -> Self {
        json!({
            "object": "session",
            "id": session.id,
            "user_id": session.user,
            "organization_id": session.organization,
            "ip_address": "192.0.2.1",
            "user_agent": "laravel_workos::fake()",
            "auth_method": "password",
            "status": "active",
            "expires_at": "2026-01-08T00:00:00.000Z",
            "ended_at": null,
            "created_at": CREATED_AT,
            "updated_at": iso(system_now()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // WorkOS's real payloads carry every field the SDK's types require, which its documentation's
    // examples leave out, so the fake's do too.
    #[test]
    fn memberships_and_sessions_are_shaped_as_workos_sends_them() {
        let membership: Value = FakeMembership::new("user_01", "org_01")
            .role("admin")
            .into();
        let membership: workos::OrganizationMembershipCreatedData =
            serde_json::from_value(membership).unwrap();
        assert_eq!(membership.role.slug, "admin");
        let session: Value = FakeSession::new("session_01", "user_01").into();
        serde_json::from_value::<workos::SessionCreatedData>(session.clone()).unwrap();
        serde_json::from_value::<workos::SessionRevokedData>(session).unwrap();
    }
}
