//! WorkOS organizations as laravel-organization's: the link in `workos_organizations`, and each
//! WorkOS membership's latest state in `workos_memberships`, which the local membership follows.

use laravel::db::{self, col, values};
use laravel::model::create;
use laravel::time::Timestamp;
use laravel_organization::{Member, Organization, OrganizationConfig, Role};

use crate::WorkOS;
use crate::models::{directory, fit};
use crate::service_provider::{Provisioning, Users};

const ORGANIZATIONS: &str = "workos_organizations";
const MEMBERSHIPS: &str = "workos_memberships";

/// A laravel-organization `Organization` as WorkOS's: its WorkOS id, and the organization of a
/// WorkOS id. `use laravel_workos::prelude::*;` brings it in.
///
/// ```no_run
/// use laravel_organization::Organization;
/// use laravel_workos::WorkOSOrganization;
///
/// # async fn example() -> laravel::Result<()> {
/// if let Some(acme) = Organization::find_by_workos_id("org_01HXYZ").await? {
///     assert_eq!(acme.workos_id().await?.as_deref(), Some("org_01HXYZ"));
/// }
/// # Ok(()) }
/// ```
pub trait WorkOSOrganization: Sized {
    /// The WorkOS organization it's linked to, `org_...`.
    ///
    /// ```no_run
    /// # use laravel_workos::WorkOSOrganization;
    /// # async fn example(acme: laravel_organization::Organization) -> laravel::Result<()> {
    /// let id = acme.workos_id().await?;
    /// # Ok(()) }
    /// ```
    fn workos_id(&self) -> impl Future<Output = laravel::Result<Option<String>>> + Send;

    /// The organization linked to the WorkOS organization `id`.
    ///
    /// ```no_run
    /// # use laravel_workos::WorkOSOrganization;
    /// # async fn example() -> laravel::Result<()> {
    /// let acme = laravel_organization::Organization::find_by_workos_id("org_01HXYZ").await?;
    /// # Ok(()) }
    /// ```
    fn find_by_workos_id(id: &str) -> impl Future<Output = laravel::Result<Option<Self>>> + Send;
}

impl WorkOSOrganization for Organization {
    async fn workos_id(&self) -> laravel::Result<Option<String>> {
        workos_id_of(self.id).await
    }

    async fn find_by_workos_id(id: &str) -> laravel::Result<Option<Self>> {
        linked(id).await
    }
}

async fn workos_id_of(organization_id: i64) -> laravel::Result<Option<String>> {
    db::table(ORGANIZATIONS)
        .filter(col("organization_id").eq(organization_id))
        .value("workos_id")
        .await
}

async fn linked(workos_id: &str) -> laravel::Result<Option<Organization>> {
    let id: Option<Option<i64>> = db::table(ORGANIZATIONS)
        .filter(col("workos_id").eq(workos_id))
        .value("organization_id")
        .await?;
    match id.flatten() {
        Some(id) => Organization::query().find(id).await,
        None => Ok(None),
    }
}

/// Applies a WorkOS membership's state as of `at`, then makes the local membership follow it.
/// State older than what's stored changes nothing. A person without a local user yet joins when
/// they first sign in.
pub(crate) async fn sync_membership(
    organization_id: &str,
    workos_user_id: &str,
    role: &str,
    active: bool,
    at: Timestamp,
) -> laravel::Result<()> {
    let inserted = db::table(MEMBERSHIPS)
        .insert_or_ignore(values! {
            organization_id: organization_id,
            user_id: workos_user_id,
            role: role,
            active: active,
            synced_at: at,
        })
        .await?;
    if inserted == 0 {
        let row = col("organization_id").eq(organization_id) & col("user_id").eq(workos_user_id);
        let synced_at: Option<Timestamp> = db::table(MEMBERSHIPS)
            .filter(row.clone())
            .lock_for_update()
            .value("synced_at")
            .await?;
        if synced_at.is_some_and(|synced_at| synced_at > at) {
            return Ok(());
        }
        db::table(MEMBERSHIPS)
            .filter(row)
            .update(values! { role: role, active: active, synced_at: at })
            .await?;
    }
    let users = laravel::resolve::<Users>().await?;
    let Some(user_id) = (users.find_by_workos_id)(workos_user_id.to_owned()).await? else {
        return Ok(());
    };
    if active {
        join_as(organization_id, user_id, role).await
    } else {
        leave(organization_id, user_id).await
    }
}

/// Brings a person who just signed in into their organizations: the session's, with the role
/// their token carries, as of now, and every other active membership a webhook told of before
/// they had a local user.
pub(crate) async fn signed_in(
    workos_user_id: &str,
    user_id: i64,
    session: Option<(&str, &str)>,
) -> laravel::Result<()> {
    if let Some((organization_id, role)) = session {
        sync_membership(
            organization_id,
            workos_user_id,
            role,
            true,
            laravel::now().timestamp(),
        )
        .await?;
    }
    let waiting: Vec<(String, String)> = db::table(MEMBERSHIPS)
        .select(["organization_id", "role"])
        .filter(col("user_id").eq(workos_user_id) & col("active").eq(true))
        .get()
        .await?;
    for (organization_id, role) in waiting {
        if session.is_none_or(|(current, _)| current != organization_id) {
            join_as(&organization_id, user_id, &role).await?;
        }
    }
    Ok(())
}

/// Makes the local user a member of the WorkOS organization's local one with the role WorkOS
/// gives them, named `role`, unless a directory of the organization decides their role there
/// ([`directory::role_of`]): one source per member, so a sign-in and a directory event don't take
/// turns changing it.
pub(crate) async fn join_as(
    organization_id: &str,
    user_id: i64,
    role: &str,
) -> laravel::Result<()> {
    let role = directory::role_of(organization_id, user_id)
        .await?
        .unwrap_or_else(|| role.to_owned());
    join(organization_id, user_id, &role, true).await
}

/// Makes the local user a member of the WorkOS organization's local one, with the role named
/// `role`, creating the organization if it's new, owned by the user `choose_owner_using` chooses,
/// else by them. With `change` false, someone who is a member already keeps their role.
pub(crate) async fn join(
    organization_id: &str,
    user_id: i64,
    role: &str,
    change: bool,
) -> laravel::Result<()> {
    let role = role_named(role);
    let organization = ensure(organization_id, user_id, role).await?;
    let users = laravel::resolve::<Users>().await?;
    (users.set_member)(
        organization_id.to_owned(),
        organization,
        user_id,
        Some(role),
        change,
    )
    .await
}

/// Takes the local user out of the WorkOS organization's local one.
pub(crate) async fn leave(organization_id: &str, user_id: i64) -> laravel::Result<()> {
    let Some(organization) = linked(organization_id).await? else {
        return Ok(());
    };
    let users = laravel::resolve::<Users>().await?;
    (users.set_member)(
        organization_id.to_owned(),
        organization,
        user_id,
        None,
        true,
    )
    .await
}

/// The user the provider's `choose_owner_using` chooses to own the WorkOS organization
/// `workos_id`'s local one, among `members`; `None` without it, or when it leaves the choice to
/// the package.
pub(crate) async fn chosen_owner(
    workos_id: &str,
    members: Vec<Member>,
) -> laravel::Result<Option<i64>> {
    let Some(choose) = laravel::resolve::<Provisioning>()
        .await?
        .choose_owner
        .clone()
    else {
        return Ok(None);
    };
    let organization = WorkOS::current().await?.organization(workos_id).await?;
    choose(organization, members).await
}

/// The user `user_id`, joining with `role` now, as `choose_owner_using` is told of them.
pub(crate) fn joining(user_id: i64, role: Role) -> Member {
    Member {
        user_id,
        role,
        inherited: false,
        joined_at: laravel::now().timestamp(),
    }
}

/// The local organization of a WorkOS one, made and linked the first time, with the user
/// `choose_owner_using` chooses, else the user `user_id` joining with `role`, as its owner, as
/// every laravel-organization organization has one. Two servers making it at once make one: the
/// link's insert waits for the other's to commit, then finds it.
async fn ensure(workos_id: &str, user_id: i64, role: Role) -> laravel::Result<Organization> {
    if let Some(organization) = linked(workos_id).await? {
        return Ok(organization);
    }
    let name = WorkOS::current().await?.organization(workos_id).await?.name;
    let name = fit(&name);
    let owner = chosen_owner(workos_id, vec![joining(user_id, role)])
        .await?
        .unwrap_or(user_id);
    db::transaction(async |_| {
        let now = laravel::now().timestamp();
        let claimed = db::table(ORGANIZATIONS)
            .insert_or_ignore(
                values! { workos_id: workos_id, name: name, created_at: now, updated_at: now },
            )
            .await?;
        if claimed > 0 {
            let organization = create!(Organization {
                name: name,
                owner_id: owner
            })
            .await?;
            db::table(ORGANIZATIONS)
                .filter(col("workos_id").eq(workos_id))
                .update(values! { organization_id: organization.id })
                .await?;
            return Ok(organization);
        }
        let id: Option<Option<i64>> = db::table(ORGANIZATIONS)
            .filter(col("workos_id").eq(workos_id))
            .lock_for_update()
            .value("organization_id")
            .await?;
        let id = id.flatten().ok_or_else(|| {
            laravel::Error::msg(format!(
                "the WorkOS organization `{workos_id}` is being linked; try again"
            ))
        })?;
        // Locking, as MySQL's plain reads keep the transaction's snapshot, from before the other
        // server made it.
        Organization::query()
            .lock_for_update()
            .find_or_fail(id)
            .await
    })
    .await
}

/// Renames the local organization when WorkOS's is renamed.
pub(crate) async fn renamed(workos_id: &str, name: &str) -> laravel::Result<()> {
    let name = fit(name);
    db::table(ORGANIZATIONS)
        .filter(col("workos_id").eq(workos_id))
        .update(values! { name: name, updated_at: laravel::now().timestamp() })
        .await?;
    if let Some(mut organization) = linked(workos_id).await?
        && organization.name != name
    {
        laravel::model::update!(organization { name: name }).await?;
    }
    Ok(())
}

/// Trashes the local organization when WorkOS's is deleted; laravel-organization purges it later.
pub(crate) async fn deleted(workos_id: &str) -> laravel::Result<()> {
    if let Some(mut organization) = linked(workos_id).await?
        && !organization.trashed()
    {
        organization.trash().await?;
    }
    Ok(())
}

/// The configured role named `name`, never the owner, which only an ownership transfer gives;
/// an unknown name is the lowest role, with a warning that says how to add it.
pub(crate) fn role_named(name: &str) -> Role {
    let roles = laravel::config()
        .section::<OrganizationConfig>()
        .roles
        .clone();
    if let Some(role) = roles
        .iter()
        .find(|role| role.name() == name && **role != Role::Owner)
    {
        return *role;
    }
    let lowest = roles
        .iter()
        .rev()
        .find(|role| **role != Role::Owner)
        .copied()
        .unwrap_or(Role::Member);
    tracing::warn!(
        role = name,
        given = lowest.name(),
        "WorkOS gave a role laravel-organization doesn't have, so the member gets its lowest role: add `Role::custom(\"{name}\")` to OrganizationServiceProvider::roles"
    );
    lowest
}
