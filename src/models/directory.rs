//! Directory Sync: each directory's users in `workos_directory_users`, their groups in
//! `workos_directory_group_users`, and the local users and memberships made from them. Every
//! change is an upsert keyed by WorkOS's ids that keeps the newest data, so a repeated, retried or
//! late event changes nothing. Each runs in the transaction that processes its webhook, and locks
//! the rows it changes, so two events about one person apply one after the other.

use laravel::db::{self, col, values};
use laravel::time::Timestamp;
use workos::{DirectoryGroup, DirectoryUser, DsyncUserUpdatedData, OrganizationDomainState};

use crate::models::fit;
use crate::models::user::{accounts_with, email_verified, text_column, updated};
use crate::service_provider::{Provisioning, Users};
use crate::{HasWorkOSId, Profile, WorkOS};

const USERS: &str = "workos_directory_users";
const GROUPS: &str = "workos_directory_group_users";

/// A directory's user, as an event describes them.
pub(crate) struct Person<'a> {
    pub(crate) id: &'a str,
    pub(crate) directory_id: &'a str,
    pub(crate) organization_id: &'a str,
    pub(crate) email: Option<&'a str>,
    pub(crate) first_name: Option<&'a str>,
    pub(crate) last_name: Option<&'a str>,
    /// `active`, `suspended`, `inactive`, or `deleted`.
    pub(crate) state: &'a str,
    pub(crate) updated_at: Timestamp,
}

impl<'a> Person<'a> {
    pub(crate) fn of(user: &'a DirectoryUser, deleted: bool) -> Self {
        Self {
            id: &user.id,
            directory_id: &user.directory_id,
            organization_id: &user.organization_id,
            email: user.email.as_deref().map(fit),
            first_name: user.first_name.as_deref(),
            last_name: user.last_name.as_deref(),
            state: if deleted {
                "deleted"
            } else {
                user.state.as_ref()
            },
            updated_at: timestamp(&user.updated_at),
        }
    }

    pub(crate) fn of_updated(user: &'a DsyncUserUpdatedData) -> Self {
        Self {
            id: &user.id,
            directory_id: &user.directory_id,
            organization_id: &user.organization_id,
            email: user.email.as_deref().map(fit),
            first_name: user.first_name.as_deref(),
            last_name: user.last_name.as_deref(),
            state: user.state.as_ref(),
            updated_at: timestamp(&user.updated_at),
        }
    }
}

/// A WorkOS timestamp, or the epoch for one that isn't, which any real one is newer than.
pub(crate) fn timestamp(text: &str) -> Timestamp {
    text.parse().unwrap_or(Timestamp::UNIX_EPOCH)
}

/// Applies a directory user's state and provisions or deprovisions them; returns their local
/// user's key. Data older than what's stored changes nothing.
pub(crate) async fn sync_user(person: &Person<'_>) -> laravel::Result<Option<i64>> {
    let inserted = db::table(USERS)
        .insert_or_ignore(values! {
            id: person.id,
            directory_id: person.directory_id,
            organization_id: person.organization_id,
            email: person.email,
            state: person.state,
            created_user: false,
            synced_at: person.updated_at,
        })
        .await?;
    let (user_id, synced_at): (Option<i64>, Timestamp) = db::table(USERS)
        .select(["user_id", "synced_at"])
        .filter(col("id").eq(person.id))
        .lock_for_update()
        .first()
        .await?
        .ok_or_else(|| {
            laravel::Error::msg(format!("the directory user `{}` disappeared", person.id))
        })?;
    if inserted == 0 {
        if synced_at > person.updated_at {
            return Ok(user_id);
        }
        db::table(USERS)
            .filter(col("id").eq(person.id))
            .update(
                values! { email: person.email, state: person.state, synced_at: person.updated_at },
            )
            .await?;
    }
    if person.state == "active" {
        provision(person, user_id).await
    } else {
        deprovision(person.id, person.organization_id, user_id).await?;
        Ok(user_id)
    }
}

/// Makes or updates the local user, and their membership with their groups' role. The person
/// keeps the local user they had, if any, when no account may be theirs.
async fn provision(person: &Person<'_>, user_id: Option<i64>) -> laravel::Result<Option<i64>> {
    let Some(linked) = link(person, user_id).await? else {
        return Ok(user_id);
    };
    #[cfg(feature = "organizations")]
    assign_role(person.organization_id, linked).await?;
    Ok(Some(linked))
}

/// The person's local user, brought up to date. The account their directory linked is updated
/// through that link, whatever its verification is now, as laravel-scim does, and so is one with
/// their address that another of the organization's directory users links, as when someone is
/// provisioned again. A new link is made only on one of the organization's verified domains:
/// otherwise one customer's directory could make an account for another company's address, which
/// that person's own sign-up would then land in, or bring another company's user into its
/// organization. An account whose own address nobody verified isn't linked either, as whoever
/// registered it could still sign in to it. `None`, with a warning, when no account may be theirs.
async fn link(person: &Person<'_>, user_id: Option<i64>) -> laravel::Result<Option<i64>> {
    let Some(profile) = Profile::from_directory(person.email, person.first_name, person.last_name)
    else {
        return Err(laravel::Error::msg(format!(
            "the directory user `{}` has no email, which their local user needs",
            person.id
        )));
    };
    let users = laravel::resolve::<Users>().await?;
    let organization = person.organization_id;
    if let Some(key) = user_id
        && (users.update)(organization.to_owned(), key, profile.clone()).await?
    {
        return Ok(Some(key));
    }
    let account = (users.find_by_email)(profile.email.clone()).await?;
    let linked = match account {
        Some((key, _)) if linked_by(organization, key).await? => {
            (users.update)(organization.to_owned(), key, profile).await?;
            key
        }
        Some((_, false)) => {
            return skip(
                person,
                "a directory lists the email of an account here whose address isn't verified, so it isn't linked: the account's owner can verify it",
            );
        }
        _ if on_verified_domain(organization, &profile.email).await? => {
            (users.sync)(profile).await?
        }
        _ => {
            return skip(
                person,
                "a directory lists an email outside its organization's verified domains, so the person isn't provisioned: verify the email's domain for the organization in WorkOS",
            );
        }
    };
    let existed = user_id.is_some() || account.is_some();
    db::table(USERS)
        .filter(col("id").eq(person.id))
        .update(if existed {
            values! { user_id: linked }
        } else {
            values! { user_id: linked, created_user: true }
        })
        .await?;
    Ok(Some(linked))
}

/// Leaves the person without a local user, with a warning that says why.
fn skip(person: &Person<'_>, reason: &str) -> laravel::Result<Option<i64>> {
    tracing::warn!(
        directory_user = person.id,
        organization = person.organization_id,
        "{reason}"
    );
    Ok(None)
}

/// Brings the account `key`, which a directory of the WorkOS organization linked, up to date
/// through that link: whether it's still there. The directory vouches for an address only on the
/// organization's verified domains, as laravel-scim's does, so `email_verified_at` is set only
/// there. A change to an address outside them isn't applied, with a warning: a directory could
/// otherwise give an account it made another company's address, whose owner, resetting its
/// password, would land in the directory's organization. Nor is one to an address another account
/// has, which the database would refuse in every later event about the person. WorkOS is asked
/// about the domain only when the address changes or the account's isn't verified.
pub(crate) async fn update<U: HasWorkOSId>(
    organization_id: &str,
    key: i64,
    mut profile: Profile,
) -> laravel::Result<bool> {
    // With a lock, so a change to the account on another server commits first, and the address
    // kept below is the one it has now, not one that change replaced.
    let Some(user) = db::table(U::META.table)
        .filter(col(U::META.key.name()).eq(key))
        .lock_for_update()
        .first::<U>()
        .await?
    else {
        return Ok(false);
    };
    let address = text_column(&user, "email").map(|email| email.to_lowercase());
    let same = address.as_deref() == Some(profile.email.as_str());
    profile.email_verified = (same && email_verified(&user))
        || on_verified_domain(organization_id, &profile.email).await?;
    if let Some(address) = address
        && !same
    {
        let refused = if !profile.email_verified {
            Some(
                "a directory changed the address of an account it linked to one outside its organization's verified domains, so the account keeps its address: verify the email's domain for the organization in WorkOS",
            )
        } else if !accounts_with::<U>(&profile.email).await?.is_empty() {
            Some(
                "a directory changed the address of an account it linked to one another account here has, so the account keeps its address: change the address of one of them",
            )
        } else {
            None
        };
        if let Some(reason) = refused {
            tracing::warn!(user = key, organization = organization_id, "{reason}");
            profile.email = address;
            profile.email_verified = false;
        }
    }
    updated(user, &profile).await?;
    Ok(true)
}

/// Whether a directory of the WorkOS organization made or linked the local user `user_id`.
async fn linked_by(organization_id: &str, user_id: i64) -> laravel::Result<bool> {
    db::table(USERS)
        .filter(col("organization_id").eq(organization_id) & col("user_id").eq(user_id))
        .exists()
        .await
}

/// Whether `email`'s domain is one the WorkOS organization verified, which proves it controls the
/// domain's mailboxes.
async fn on_verified_domain(organization_id: &str, email: &str) -> laravel::Result<bool> {
    let Some((_, domain)) = email.rsplit_once('@') else {
        return Ok(false);
    };
    let organization = WorkOS::current()
        .await?
        .organization(organization_id)
        .await?;
    Ok(organization.domains.iter().any(|verified| {
        verified.domain.eq_ignore_ascii_case(domain)
            && matches!(
                verified.state,
                Some(OrganizationDomainState::Verified | OrganizationDomainState::LegacyVerified)
            )
    }))
}

/// Takes the person out of the directory's organization, and deletes the local user when the
/// provider says to and the directory made them, unless they own or belong to another
/// organization, whose data a directory doesn't control: deleting them would trash the ones they
/// own.
async fn deprovision(
    directory_user_id: &str,
    organization_id: &str,
    user_id: Option<i64>,
) -> laravel::Result<()> {
    let Some(user_id) = user_id else {
        return Ok(());
    };
    #[cfg(feature = "organizations")]
    crate::models::organization::leave(organization_id, user_id).await?;
    #[cfg(not(feature = "organizations"))]
    let _ = organization_id;
    let created: Option<bool> = db::table(USERS)
        .filter(col("id").eq(directory_user_id))
        .value("created_user")
        .await?;
    if created != Some(true)
        || !laravel::resolve::<Provisioning>()
            .await?
            .delete_deprovisioned
    {
        return Ok(());
    }
    let users = laravel::resolve::<Users>().await?;
    #[cfg(feature = "organizations")]
    if (users.in_an_organization)(user_id).await? {
        tracing::warn!(
            directory_user = directory_user_id,
            user = user_id,
            "a deprovisioned user the directory made is kept, as they own or belong to another organization: delete them yourself if that's right"
        );
        return Ok(());
    }
    (users.delete)(user_id).await?;
    db::table(USERS)
        .filter(col("user_id").eq(user_id))
        .update(values! { user_id: None::<i64> })
        .await?;
    Ok(())
}

/// Applies a group membership as of `at`, the event's time, then the person's role.
pub(crate) async fn sync_member(
    group: &DirectoryGroup,
    user: &DirectoryUser,
    member: bool,
    at: Timestamp,
) -> laravel::Result<Option<i64>> {
    let inserted = db::table(GROUPS)
        .insert_or_ignore(values! {
            group_id: &group.id,
            directory_user_id: &user.id,
            directory_id: &group.directory_id,
            group_name: fit(&group.name),
            member: member,
            synced_at: at,
        })
        .await?;
    if inserted == 0 {
        let synced_at: Option<Timestamp> = db::table(GROUPS)
            .filter(col("group_id").eq(&group.id) & col("directory_user_id").eq(&user.id))
            .lock_for_update()
            .value("synced_at")
            .await?;
        if synced_at.is_some_and(|synced_at| synced_at > at) {
            return user_of(&user.id).await;
        }
        db::table(GROUPS)
            .filter(col("group_id").eq(&group.id) & col("directory_user_id").eq(&user.id))
            .update(values! { group_name: fit(&group.name), member: member, synced_at: at })
            .await?;
    }
    // The user's own data comes along: provision them if no user event has yet, and give them
    // the role their groups now have.
    let user_id = sync_user(&Person::of(user, false)).await?;
    #[cfg(feature = "organizations")]
    if let Some(user_id) = user_id
        && active(&user.id).await?
    {
        assign_role(&user.organization_id, user_id).await?;
    }
    Ok(user_id)
}

#[cfg(feature = "organizations")]
async fn active(directory_user_id: &str) -> laravel::Result<bool> {
    let state: Option<String> = db::table(USERS)
        .filter(col("id").eq(directory_user_id))
        .value("state")
        .await?;
    Ok(state.as_deref() == Some("active"))
}

/// A group's new name, which changes its members' roles when a mapping names it.
pub(crate) async fn rename_group(group_id: &str, name: &str) -> laravel::Result<()> {
    let name = fit(name);
    db::table(GROUPS)
        .filter(col("group_id").eq(group_id))
        .update(values! { group_name: name })
        .await?;
    reassign_roles(group_id).await
}

/// A deleted group: nobody is in it any more.
pub(crate) async fn delete_group(group_id: &str, at: Timestamp) -> laravel::Result<()> {
    db::table(GROUPS)
        .filter(col("group_id").eq(group_id) & col("synced_at").le(at))
        .update(values! { member: false, synced_at: at })
        .await?;
    reassign_roles(group_id).await
}

/// A deleted directory: every one of its users is deprovisioned.
pub(crate) async fn delete_directory(directory_id: &str, at: Timestamp) -> laravel::Result<()> {
    let people: Vec<(String, String, Option<i64>)> = db::table(USERS)
        .select(["id", "organization_id", "user_id"])
        .filter(col("directory_id").eq(directory_id) & col("state").ne("deleted"))
        .get()
        .await?;
    for (id, organization_id, user_id) in people {
        db::table(USERS)
            .filter(col("id").eq(&id))
            .update(values! { state: "deleted", synced_at: at })
            .await?;
        deprovision(&id, &organization_id, user_id).await?;
    }
    Ok(())
}

/// The local user of a directory user, if they have one.
pub(crate) async fn user_of(directory_user_id: &str) -> laravel::Result<Option<i64>> {
    Ok(db::table(USERS)
        .filter(col("id").eq(directory_user_id))
        .value::<Option<i64>>("user_id")
        .await?
        .flatten())
}

/// The role a directory of the WorkOS organization gives the local user `user_id` there, with
/// `group_role` mappings: the first mapping that names one of their groups, whatever its case,
/// else `member`, as laravel-scim's mappings do. `None` without mappings, or when no directory of
/// the organization provisions them, and the role is WorkOS's. The directory's rows are read with
/// a lock, so a sign-in waits for a directory event about the person that another server is
/// processing, and then sees what it did.
#[cfg(feature = "organizations")]
pub(crate) async fn role_of(
    organization_id: &str,
    user_id: i64,
) -> laravel::Result<Option<String>> {
    let provisioning = laravel::resolve::<Provisioning>().await?;
    if provisioning.group_roles.is_empty() {
        return Ok(None);
    }
    let people: Vec<String> = db::table(USERS)
        .filter(
            col("organization_id").eq(organization_id)
                & col("user_id").eq(user_id)
                & col("state").eq("active"),
        )
        .lock_for_update()
        .pluck("id")
        .await?;
    if people.is_empty() {
        return Ok(None);
    }
    let groups: Vec<String> = db::table(GROUPS)
        .filter(col("directory_user_id").is_in(people) & col("member").eq(true))
        .pluck("group_name")
        .await?;
    let role = provisioning
        .group_roles
        .iter()
        .find(|(group, _)| groups.iter().any(|name| name.eq_ignore_ascii_case(group)))
        .map_or("member", |(_, role)| role.as_str());
    Ok(Some(role.to_owned()))
}

/// Makes the person a member of the directory's organization: with `group_role` mappings, with
/// the role their groups give; without, as a `member` whose role, once they're one, the directory
/// never changes.
#[cfg(feature = "organizations")]
async fn assign_role(organization_id: &str, user_id: i64) -> laravel::Result<()> {
    use crate::models::organization::join;

    match role_of(organization_id, user_id).await? {
        Some(role) => join(organization_id, user_id, &role, true).await,
        None => join(organization_id, user_id, "member", false).await,
    }
}

/// Applies the roles of a group's active members again, after the group changed.
async fn reassign_roles(group_id: &str) -> laravel::Result<()> {
    #[cfg(feature = "organizations")]
    {
        let people: Vec<(String, Option<i64>)> = db::table(USERS)
            .select([
                format!("{USERS}.organization_id"),
                format!("{USERS}.user_id"),
            ])
            .join(
                GROUPS,
                col(format!("{GROUPS}.directory_user_id")).eq(col(format!("{USERS}.id"))),
            )
            .filter(
                col(format!("{GROUPS}.group_id")).eq(group_id)
                    & col(format!("{USERS}.state")).eq("active"),
            )
            .get()
            .await?;
        for (organization_id, user_id) in people {
            if let Some(user_id) = user_id {
                assign_role(&organization_id, user_id).await?;
            }
        }
    }
    #[cfg(not(feature = "organizations"))]
    let _ = group_id;
    Ok(())
}
