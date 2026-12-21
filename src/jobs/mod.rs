//! The queued job that processes each stored webhook, once.

use laravel::db;
use laravel::queue::{Queueable, job};
use serde::de::DeserializeOwned;
use serde_json::Value;
use workos::EventSchema;

use crate::events::{
    AuthenticationFactorCreated, AuthenticationFactorDeleted, AuthenticationFactorVerified,
    DirectoryGroupCreated, DirectoryGroupDeleted, DirectoryGroupUpdated, DirectoryUserAddedToGroup,
    DirectoryUserCreated, DirectoryUserDeleted, DirectoryUserRemovedFromGroup,
    DirectoryUserUpdated, MembershipCreated, MembershipDeleted, MembershipUpdated, SessionCreated,
    SessionRevoked, UserCreated, UserDeleted, UserUpdated, WebhookReceived,
};
use crate::models::directory::{self, Person};
use crate::models::{session, webhook_event};
use crate::service_provider::Users;
use crate::{Error, Profile};

/// Processes the stored webhook `id`: syncs what it changes, then dispatches its event and
/// [`WebhookReceived`]. The webhook route queues it; a test sees it with the queue's fake:
///
/// ```no_run
/// # async fn example(app: laravel::Application) {
/// use laravel::queue;
/// use laravel_workos::{FakeUser, ProcessWebhook};
///
/// let queue = queue::fake();
/// laravel_workos::fake().webhook("user.created", FakeUser::new("user_01")).send(&app).await;
/// queue.assert_pushed::<ProcessWebhook>();
/// # }
/// ```
///
/// The event is marked processed in the transaction that processes it, so however many times it's
/// delivered or queued, and however many workers run, it's processed once: a second worker waits
/// for the first's row lock, then finds it processed. A failure rolls everything back, keeps the
/// error in `last_error`, and the queue tries again. A listener that fails after the commit marks
/// the event unprocessed again, so the retry processes it again and runs its listeners again: they
/// run at least once, and may see an event twice.
#[derive(Debug, Clone, Queueable)]
pub struct ProcessWebhook {
    /// WorkOS's id for the event, `event_...`.
    pub id: String,
}

#[job(
    name = "laravel-workos.process-webhook",
    tries = 5,
    backoff = [10.seconds(), 1.minutes(), 5.minutes(), 30.minutes()],
)]
impl ProcessWebhook {
    async fn handle(self) -> laravel::Result<()> {
        let id = &self.id;
        let outcome = db::transaction_with_attempts(3, async |_| {
            let Some(payload) = webhook_event::claim(id).await? else {
                return Ok(());
            };
            process(envelope(&payload)?).await
        })
        .await;
        if let Err(error) = &outcome {
            let reason = format!("{error:#}");
            tracing::warn!(
                event = id,
                error = reason,
                "a WorkOS webhook couldn't be processed yet"
            );
            webhook_event::failed(id, &reason, error.is::<db::AfterCommitError>()).await?;
        }
        outcome
    }
}

/// A webhook's body as the SDK's event envelope, which wants an `object`. WorkOS sends one; the
/// documented examples of Directory Sync's events, which no live directory has sent here yet,
/// leave it out.
pub(crate) fn envelope(body: &str) -> Result<EventSchema, Error> {
    let mut event: Value =
        serde_json::from_str(body).map_err(|error| Error::InvalidWebhook(error.to_string()))?;
    if let Some(event) = event.as_object_mut() {
        event
            .entry("object")
            .or_insert_with(|| Value::from("event"));
    }
    serde_json::from_value(event).map_err(|error| Error::InvalidWebhook(error.to_string()))
}

/// The event's data as the SDK's type for it; a refusal names the field it's about.
fn data<T: DeserializeOwned>(event: &EventSchema) -> laravel::Result<T> {
    let mut data = Value::Object(event.data.clone().into_iter().collect());
    complete(&event.event, &mut data);
    serde_path_to_error::deserialize(data).map_err(|error| {
        let field = match error.path().to_string() {
            path if path == "." => String::new(),
            path => format!("`{path}`: "),
        };
        Error::InvalidWebhook(format!(
            "`{}` has data the SDK doesn't read: {field}{}",
            event.event,
            error.inner()
        ))
        .into()
    })
}

/// Fills in what WorkOS's documented examples of Directory Sync's events leave out but the SDK's
/// generated types require, with values that mean nothing was said: a directory user without
/// `object` or `raw_attributes`, a group without `object`. The staging run found every other event
/// complete as WorkOS sends it (`tests/live.rs`), but had no directory to send these.
fn complete(event: &str, data: &mut Value) {
    fn fill(object: &mut Value, defaults: &[(&str, Value)]) {
        if let Some(object) = object.as_object_mut() {
            for (key, value) in defaults {
                object.entry(*key).or_insert_with(|| value.clone());
            }
        }
    }
    let empty = || Value::Object(serde_json::Map::new());
    let directory_user = [
        ("object", Value::from("directory_user")),
        ("raw_attributes", empty()),
        ("custom_attributes", empty()),
    ];
    let group = [("object", Value::from("directory_group"))];
    match event {
        "dsync.group.user_added" | "dsync.group.user_removed" => {
            fill(&mut data["user"], &directory_user);
            fill(&mut data["group"], &group);
        }
        event if event.starts_with("dsync.user.") => fill(data, &directory_user),
        event if event.starts_with("dsync.group.") => fill(data, &group),
        _ => {}
    }
}

async fn local_user(workos_user_id: &str) -> laravel::Result<Option<i64>> {
    let users = laravel::resolve::<Users>().await?;
    (users.find_by_workos_id)(workos_user_id.to_owned()).await
}

/// Applies a WorkOS membership's state, with `organizations`; the person's local user.
async fn membership_changed(
    organization_id: &str,
    workos_user_id: &str,
    role: &str,
    active: bool,
    updated_at: &str,
) -> laravel::Result<Option<i64>> {
    #[cfg(feature = "organizations")]
    crate::models::organization::sync_membership(
        organization_id,
        workos_user_id,
        role,
        active,
        directory::timestamp(updated_at),
    )
    .await?;
    #[cfg(not(feature = "organizations"))]
    let _ = (organization_id, role, active, updated_at);
    local_user(workos_user_id).await
}

async fn process(event: EventSchema) -> laravel::Result<()> {
    let event_id = event.id.clone();
    match event.event.as_str() {
        "user.created" => {
            let user: workos::User = data(&event)?;
            let user_id = local_user(&user.id).await?;
            UserCreated {
                event_id,
                user,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "user.updated" => {
            let user: workos::User = data(&event)?;
            let mut user_id = local_user(&user.id).await?;
            if user_id.is_some()
                && crate::models::user::newest(&user.id, directory::timestamp(&user.updated_at))
                    .await?
            {
                let users = laravel::resolve::<Users>().await?;
                user_id = Some((users.sync)(Profile::from_user(&user)).await?);
            }
            UserUpdated {
                event_id,
                user,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "user.deleted" => {
            let user: workos::User = data(&event)?;
            session::end_all_of(&user.id).await?;
            let user_id = local_user(&user.id).await?;
            UserDeleted {
                event_id,
                user,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "organization_membership.created" => {
            let membership: workos::OrganizationMembershipCreatedData = data(&event)?;
            let user_id = membership_changed(
                &membership.organization_id,
                &membership.user_id,
                &membership.role.slug,
                membership.status.as_ref() == "active",
                &membership.updated_at,
            )
            .await?;
            MembershipCreated {
                event_id,
                membership,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "organization_membership.updated" => {
            let membership: workos::OrganizationMembershipUpdatedData = data(&event)?;
            let user_id = membership_changed(
                &membership.organization_id,
                &membership.user_id,
                &membership.role.slug,
                membership.status.as_ref() == "active",
                &membership.updated_at,
            )
            .await?;
            MembershipUpdated {
                event_id,
                membership,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "organization_membership.deleted" => {
            let membership: workos::OrganizationMembershipDeletedData = data(&event)?;
            let user_id = membership_changed(
                &membership.organization_id,
                &membership.user_id,
                &membership.role.slug,
                false,
                &membership.updated_at,
            )
            .await?;
            MembershipDeleted {
                event_id,
                membership,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "dsync.user.created" => {
            let directory_user: workos::DirectoryUser = data(&event)?;
            let user_id = directory::sync_user(&Person::of(&directory_user, false)).await?;
            DirectoryUserCreated {
                event_id,
                directory_user,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "dsync.user.updated" => {
            let directory_user: workos::DsyncUserUpdatedData = data(&event)?;
            let user_id = directory::sync_user(&Person::of_updated(&directory_user)).await?;
            DirectoryUserUpdated {
                event_id,
                directory_user,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "dsync.user.deleted" => {
            let directory_user: workos::DirectoryUser = data(&event)?;
            let user_id = directory::sync_user(&Person::of(&directory_user, true)).await?;
            DirectoryUserDeleted {
                event_id,
                directory_user,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "dsync.group.created" => {
            let group: workos::DirectoryGroup = data(&event)?;
            DirectoryGroupCreated { event_id, group }.dispatch().await?;
        }
        "dsync.group.updated" => {
            let group: workos::DsyncGroupUpdatedData = data(&event)?;
            directory::rename_group(&group.id, &group.name).await?;
            DirectoryGroupUpdated { event_id, group }.dispatch().await?;
        }
        "dsync.group.deleted" => {
            let group: workos::DirectoryGroup = data(&event)?;
            directory::delete_group(&group.id, directory::timestamp(&event.created_at)).await?;
            DirectoryGroupDeleted { event_id, group }.dispatch().await?;
        }
        "dsync.group.user_added" | "dsync.group.user_removed" => {
            let added = event.event == "dsync.group.user_added";
            let membership: workos::DsyncGroupUserAddedData = data(&event)?;
            let (directory_user, group) = (membership.user, membership.group);
            let at = directory::timestamp(&event.created_at);
            let user_id = directory::sync_member(&group, &directory_user, added, at).await?;
            if added {
                DirectoryUserAddedToGroup {
                    event_id,
                    directory_user,
                    group,
                    user_id,
                }
                .dispatch()
                .await?;
            } else {
                DirectoryUserRemovedFromGroup {
                    event_id,
                    directory_user,
                    group,
                    user_id,
                }
                .dispatch()
                .await?;
            }
        }
        "dsync.deleted" => {
            let directory: workos::DsyncDeletedData = data(&event)?;
            directory::delete_directory(&directory.id, directory::timestamp(&event.created_at))
                .await?;
        }
        "authentication_factor.created"
        | "authentication_factor.deleted"
        | "authentication_factor.verified" => {
            let factor: workos::AuthenticationFactor = data(&event)?;
            let user_id = match &factor.user_id {
                Some(id) => local_user(id).await?,
                None => None,
            };
            match event.event.as_str() {
                "authentication_factor.created" => {
                    AuthenticationFactorCreated {
                        event_id,
                        factor,
                        user_id,
                    }
                    .dispatch()
                    .await?;
                }
                "authentication_factor.deleted" => {
                    AuthenticationFactorDeleted {
                        event_id,
                        factor,
                        user_id,
                    }
                    .dispatch()
                    .await?;
                }
                _ => {
                    AuthenticationFactorVerified {
                        event_id,
                        factor,
                        user_id,
                    }
                    .dispatch()
                    .await?;
                }
            }
        }
        "session.created" => {
            let session: workos::SessionCreatedData = data(&event)?;
            let user_id = local_user(&session.user_id).await?;
            SessionCreated {
                event_id,
                session,
                user_id,
            }
            .dispatch()
            .await?;
        }
        "session.revoked" => {
            let revoked: workos::SessionRevokedData = data(&event)?;
            session::end(&revoked.id).await?;
            let user_id = local_user(&revoked.user_id).await?;
            SessionRevoked {
                event_id,
                session: revoked,
                user_id,
            }
            .dispatch()
            .await?;
        }
        #[cfg(feature = "organizations")]
        "organization.updated" => {
            if let (Some(id), Some(name)) = (event.data.get("id"), event.data.get("name"))
                && let (Some(id), Some(name)) = (id.as_str(), name.as_str())
            {
                crate::models::organization::renamed(id, name).await?;
            }
        }
        #[cfg(feature = "organizations")]
        "organization.deleted" => {
            if let Some(id) = event.data.get("id").and_then(Value::as_str) {
                crate::models::organization::deleted(id).await?;
            }
        }
        _ => {}
    }
    WebhookReceived { event }.dispatch().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(fixture: &str) -> EventSchema {
        envelope(fixture).expect("a documented event is an event")
    }

    #[test]
    fn every_fixture_reads_as_the_sdks_type() {
        let user = event(include_str!("../../tests/fixtures/user.created.json"));
        assert_eq!(
            data::<workos::User>(&user).unwrap().email,
            "todd@example.com"
        );
        let membership = event(include_str!(
            "../../tests/fixtures/organization_membership.created.json"
        ));
        let membership = data::<workos::OrganizationMembershipCreatedData>(&membership).unwrap();
        assert_eq!(
            (membership.role.slug.as_str(), membership.directory_managed),
            ("member", false)
        );
        for fixture in [
            include_str!("../../tests/fixtures/dsync.user.created.json"),
            include_str!("../../tests/fixtures/dsync.user.deleted.json"),
        ] {
            data::<workos::DirectoryUser>(&event(fixture)).unwrap();
        }
        let updated = event(include_str!("../../tests/fixtures/dsync.user.updated.json"));
        data::<workos::DsyncUserUpdatedData>(&updated).unwrap();
        let added = event(include_str!(
            "../../tests/fixtures/dsync.group.user_added.json"
        ));
        let added = data::<workos::DsyncGroupUserAddedData>(&added).unwrap();
        assert_eq!(added.group.name, "Developers");
        let deleted = event(include_str!("../../tests/fixtures/dsync.deleted.json"));
        data::<workos::DsyncDeletedData>(&deleted).unwrap();
        let created = event(include_str!("../../tests/fixtures/session.created.json"));
        data::<workos::SessionCreatedData>(&created).unwrap();
        for fixture in [
            include_str!("../../tests/fixtures/authentication_factor.created.json"),
            include_str!("../../tests/fixtures/authentication_factor.deleted.json"),
            include_str!("../../tests/fixtures/authentication_factor.verified.json"),
        ] {
            let factor = data::<workos::AuthenticationFactor>(&event(fixture)).unwrap();
            assert_eq!(
                factor.user_id.as_deref(),
                Some("user_01FVYZ5QM8N98T9ME5BCB2BBMJ")
            );
        }
        let revoked = event(include_str!("../../tests/fixtures/session.revoked.json"));
        assert_eq!(
            data::<workos::SessionRevokedData>(&revoked).unwrap().id,
            "session_01HSCBECW0D7AY8CA45AYKA64G"
        );
    }

    #[test]
    fn what_the_payload_says_is_kept() {
        let mut data = serde_json::json!({ "object": "custom", "raw_attributes": { "a": 1 } });
        complete("dsync.user.created", &mut data);
        assert_eq!(data["object"], "custom");
        assert_eq!(data["raw_attributes"]["a"], 1);
        assert_eq!(data["custom_attributes"], serde_json::json!({}));
    }
}
