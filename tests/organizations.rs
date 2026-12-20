//! With the `organizations` feature: WorkOS organizations, memberships, roles and directory
//! groups as laravel-organization's, kept in step by sign-ins and webhooks.

#![cfg(feature = "organizations")]

mod common;

use common::{User, cluster, cluster_with, fixture, provider, with};
use laravel_organization::{HasOrganizations, Organization, Role};
use laravel_workos::{FakeUser, WorkOSOrganization};
use serde_json::{Value, json};

async fn organization(cluster: &common::Cluster, workos_id: &str) -> Organization {
    let id = workos_id.to_owned();
    cluster
        .run(async || {
            Organization::find_by_workos_id(&id)
                .await
                .unwrap()
                .expect("the organization is linked")
        })
        .await
}

async fn user(cluster: &common::Cluster, workos_id: &str) -> User {
    let id = workos_id.to_owned();
    cluster
        .run(async || {
            User::first_where(User::workos_id.eq(id))
                .await
                .unwrap()
                .expect("the user exists")
        })
        .await
}

async fn role_of(
    cluster: &common::Cluster,
    user: &User,
    organization: &Organization,
) -> Option<Role> {
    cluster
        .run(async || user.role_in(organization).await.unwrap())
        .await
}

fn membership(user: &str, role: &str, status: &str, updated_at: &str) -> Value {
    with(
        fixture("organization_membership.created")["data"].clone(),
        json!({
            "user_id": user,
            "organization_id": "org_01",
            "status": status,
            "role": { "slug": role },
            "updated_at": updated_at,
        }),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signing_in_to_a_workos_organization_makes_its_organization_and_membership() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await.organization("org_01", "Acme");

    let dana = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_dana").organization("org_01", "admin"),
        )
        .await;
    dana.assert_redirect_to("/");
    let acme = organization(&cluster, "org_01").await;
    let dana = user(&cluster, "user_dana").await;
    assert_eq!(
        (acme.name.as_str(), acme.owner_id),
        ("Acme", dana.id),
        "its first member owns it"
    );
    assert_eq!(
        cluster
            .run(async || acme.workos_id().await.unwrap())
            .await
            .as_deref(),
        Some("org_01")
    );

    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_fox").organization("org_01", "member"),
        )
        .await
        .assert_redirect_to("/");
    let fox = user(&cluster, "user_fox").await;
    assert_eq!(role_of(&cluster, &fox, &acme).await, Some(Role::Member));

    // Their role at WorkOS changed: the next sign-in brings it.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_fox").organization("org_01", "admin"),
        )
        .await
        .assert_redirect_to("/");
    assert_eq!(role_of(&cluster, &fox, &acme).await, Some(Role::Admin));
    assert_eq!(
        cluster
            .run(async || Organization::query().count().await.unwrap())
            .await,
        1
    );

    // A role laravel-organization doesn't have gives its lowest.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_fox").organization("org_01", "billing-viewer"),
        )
        .await
        .assert_redirect_to("/");
    assert_eq!(role_of(&cluster, &fox, &acme).await, Some(Role::Member));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn membership_webhooks_keep_members_and_roles_and_late_ones_change_nothing() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await.organization("org_01", "Acme");
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_dana").organization("org_01", "admin"),
        )
        .await;
    workos
        .sign_in(cluster.app(), FakeUser::new("user_fox"))
        .await;
    let (acme, fox) = (
        organization(&cluster, "org_01").await,
        user(&cluster, "user_fox").await,
    );
    assert_eq!(role_of(&cluster, &fox, &acme).await, None);

    // Invited: pending isn't a member yet.
    let pending = membership("user_fox", "member", "pending", "2026-12-10T10:00:00.000Z");
    workos
        .webhook("organization_membership.created", pending)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &fox, &acme).await, None);

    let accepted = membership("user_fox", "member", "active", "2026-12-10T10:01:00.000Z");
    workos
        .webhook("organization_membership.updated", accepted)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &fox, &acme).await, Some(Role::Member));

    let promoted = membership("user_fox", "admin", "active", "2026-12-10T10:03:00.000Z");
    workos
        .webhook("organization_membership.updated", promoted)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &fox, &acme).await, Some(Role::Admin));

    // A retry of an older update arrives after the newer one.
    let late = membership("user_fox", "member", "active", "2026-12-10T10:02:00.000Z");
    workos
        .webhook("organization_membership.updated", late)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &fox, &acme).await, Some(Role::Admin));

    let removed = membership("user_fox", "admin", "active", "2026-12-10T10:04:00.000Z");
    workos
        .webhook("organization_membership.deleted", removed)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &fox, &acme).await, None);

    // A membership of someone who hasn't signed in here waits for their first sign-in.
    let stranger = membership(
        "user_stranger",
        "member",
        "active",
        "2026-12-10T10:05:00.000Z",
    );
    workos
        .webhook("organization_membership.created", stranger)
        .send(cluster.app())
        .await
        .assert_ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_who_leaves_hands_over_and_an_empty_organization_is_trashed() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await.organization("org_01", "Acme");
    for (user, role) in [
        ("user_dana", "member"),
        ("user_fox", "member"),
        ("user_ada", "admin"),
    ] {
        workos
            .sign_in(
                cluster.app(),
                FakeUser::new(user).organization("org_01", role),
            )
            .await
            .assert_redirect_to("/");
    }
    let ada = user(&cluster, "user_ada").await;

    // Dana made it, so she owns it; she leaves, and Ada, the admin, takes over. (The events are
    // dated after the sign-ins, whose state they replace.)
    let gone = membership("user_dana", "member", "active", "2030-01-01T11:00:00.000Z");
    workos
        .webhook("organization_membership.deleted", gone)
        .send(cluster.app())
        .await
        .assert_ok();
    let acme = organization(&cluster, "org_01").await;
    assert_eq!(acme.owner_id, ada.id);
    let dana = user(&cluster, "user_dana").await;
    assert_eq!(role_of(&cluster, &dana, &acme).await, None);

    for user in ["user_fox", "user_ada"] {
        let gone = membership(user, "member", "active", "2030-01-01T11:01:00.000Z");
        workos
            .webhook("organization_membership.deleted", gone)
            .send(cluster.app())
            .await
            .assert_ok();
    }
    assert!(
        organization(&cluster, "org_01").await.trashed(),
        "nobody is left"
    );

    // Someone joining, later, brings it back, as its owner.
    cluster.app().travel_to(
        "2031-01-01T00:00:00Z"
            .parse::<laravel::time::Timestamp>()
            .unwrap(),
    );
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_fox").organization("org_01", "member"),
        )
        .await
        .assert_redirect_to("/");
    let acme = organization(&cluster, "org_01").await;
    let fox = user(&cluster, "user_fox").await;
    assert!(!acme.trashed());
    assert_eq!(acme.owner_id, fox.id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_application_can_choose_who_owns_an_organization() {
    // Support owns `org_managed`; elsewhere, an owner who leaves hands over to a member, where the
    // package would choose the admin.
    let cluster = cluster_with(1, |_| {
        provider().choose_owner_using(|organization, members| async move {
            if organization.id == "org_managed" {
                let support = User::first_where(User::email.eq("support@example.com")).await?;
                return Ok(support.map(|user| user.id));
            }
            Ok(members
                .iter()
                .find(|member| member.role == Role::Member)
                .map(|member| member.user_id))
        })
    })
    .await;
    let workos = cluster
        .fake(0)
        .await
        .organization("org_01", "Acme")
        .organization("org_managed", "Managed");
    let support = cluster
        .run(async || {
            laravel::model::create!(User {
                name: "Support",
                email: "support@example.com"
            })
            .await
            .unwrap()
        })
        .await;

    // Made for the first member to sign in, the managed organization is Support's, and she's an
    // admin in it.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_eve").organization("org_managed", "admin"),
        )
        .await
        .assert_redirect_to("/");
    let managed = organization(&cluster, "org_managed").await;
    let eve = user(&cluster, "user_eve").await;
    assert_eq!(managed.owner_id, support.id);
    assert_eq!(role_of(&cluster, &eve, &managed).await, Some(Role::Admin));

    for (user, role) in [
        ("user_dana", "member"),
        ("user_fox", "member"),
        ("user_ada", "admin"),
    ] {
        workos
            .sign_in(
                cluster.app(),
                FakeUser::new(user).organization("org_01", role),
            )
            .await
            .assert_redirect_to("/");
    }
    let gone = membership("user_dana", "member", "active", "2030-01-01T11:00:00.000Z");
    workos
        .webhook("organization_membership.deleted", gone)
        .send(cluster.app())
        .await
        .assert_ok();
    let acme = organization(&cluster, "org_01").await;
    let fox = user(&cluster, "user_fox").await;
    assert_eq!(acme.owner_id, fox.id, "the application chose Fox");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_chosen_without_a_user_fails_with_what_to_return() {
    let cluster = cluster_with(1, |_| {
        provider().choose_owner_using(|_, _| async { Ok(Some(404_i64)) })
    })
    .await;
    let workos = cluster.fake(0).await;

    let response = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_dana").organization("org_01", "admin"),
        )
        .await;
    response.assert_server_error();
    let error = response
        .error()
        .map(ToString::to_string)
        .unwrap_or_default();
    assert!(error.contains("return an existing user's key"), "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn organization_webhooks_rename_and_trash_the_local_one() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await.organization("org_01", "Acme");
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_dana").organization("org_01", "admin"),
        )
        .await;

    let renamed =
        json!({ "object": "organization", "id": "org_01", "name": "Acme Inc.", "domains": [] });
    workos
        .webhook("organization.updated", renamed.clone())
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(organization(&cluster, "org_01").await.name, "Acme Inc.");

    workos
        .webhook("organization.deleted", renamed)
        .send(cluster.app())
        .await
        .assert_ok();
    assert!(organization(&cluster, "org_01").await.trashed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_past_255_characters_is_kept_cut_on_every_database() {
    let cluster = cluster(1).await;
    let long = "é".repeat(300);
    let workos = cluster.fake(0).await.organization("org_01", &long);
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_dana").organization("org_01", "admin"),
        )
        .await;
    assert_eq!(organization(&cluster, "org_01").await.name, "é".repeat(255));

    let renamed =
        json!({ "object": "organization", "id": "org_01", "name": "ü".repeat(300), "domains": [] });
    workos
        .webhook("organization.updated", renamed)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(organization(&cluster, "org_01").await.name, "ü".repeat(255));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directory_groups_give_roles_by_the_providers_mapping() {
    let cluster = cluster(1).await;
    let organization_id =
        fixture("dsync.group.user_added")["data"]["group"]["organization_id"].clone();
    let workos = cluster
        .fake(0)
        .await
        .organization(organization_id.as_str().unwrap(), "Foo Corp")
        .verified_domain(organization_id.as_str().unwrap(), "foo-corp.com")
        .verified_domain(organization_id.as_str().unwrap(), "example.com");
    let added = fixture("dsync.group.user_added")["data"].clone();
    let admins = with(
        added.clone(),
        json!({ "group": with(added["group"].clone(), json!({ "name": "Admins" })) }),
    );

    // Veda, provisioned first, owns the organization; Eric joins it.
    workos
        .webhook(
            "dsync.user.created",
            fixture("dsync.user.created")["data"].clone(),
        )
        .send(cluster.app())
        .await
        .assert_ok();
    workos
        .webhook("dsync.group.user_added", added.clone())
        .send(cluster.app())
        .await
        .assert_ok();
    let foo = cluster
        .run(async || {
            Organization::find_by_workos_id(organization_id.as_str().unwrap())
                .await
                .unwrap()
                .unwrap()
        })
        .await;
    let eric = cluster
        .run(async || {
            User::first_where(User::email.eq("eric@example.com"))
                .await
                .unwrap()
                .unwrap()
        })
        .await;
    // "Developers" maps to nothing, so Eric is a member.
    assert_eq!(role_of(&cluster, &eric, &foo).await, Some(Role::Member));

    // In "Admins", which maps to admin, he's an admin; out of it, a member again.
    let mut later = admins.clone();
    later["group"]["id"] = json!("directory_group_admins");
    workos
        .webhook("dsync.group.user_added", later.clone())
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &eric, &foo).await, Some(Role::Admin));
    workos
        .webhook("dsync.group.user_removed", later.clone())
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &eric, &foo).await, Some(Role::Member));

    // Renaming a group he's in to "Admins" makes him an admin.
    workos
        .webhook("dsync.group.user_added", later)
        .send(cluster.app())
        .await
        .assert_ok();
    let renamed = with(
        added["group"].clone(),
        json!({ "name": "Admins", "previous_attributes": {} }),
    );
    workos
        .webhook("dsync.group.updated", renamed)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &eric, &foo).await, Some(Role::Admin));

    // Deprovisioned, he leaves the organization; his user stays.
    let deleted = with(
        added["user"].clone(),
        json!({ "updated_at": "2030-01-01T00:00:00.000Z" }),
    );
    workos
        .webhook("dsync.user.deleted", deleted)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(role_of(&cluster, &eric, &foo).await, None);
}

/// Foo Corp, whose directory the fixtures describe, with `foo-corp.com` verified.
fn foo_corp() -> String {
    fixture("dsync.user.created")["data"]["organization_id"]
        .as_str()
        .expect("the fixture names its organization")
        .to_owned()
}

/// Foo Corp's directory user `id`, active, as of `updated_at`.
fn directory_person(id: &str, email: &str, updated_at: &str) -> Value {
    with(
        fixture("dsync.user.created")["data"].clone(),
        json!({ "id": id, "email": email, "updated_at": updated_at }),
    )
}

/// `person` added to, or removed from, Foo Corp's directory group `name`.
fn in_group(person: Value, name: &str) -> Value {
    let added = fixture("dsync.group.user_added")["data"].clone();
    let group = with(
        added["group"].clone(),
        json!({ "id": format!("directory_group_{name}"), "name": name }),
    );
    with(added, json!({ "user": person, "group": group }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_group_mappings_the_directory_decides_the_roles_of_the_people_it_provisions() {
    let cluster = cluster(1).await;
    let foo = foo_corp();
    let workos = cluster
        .fake(0)
        .await
        .organization(&foo, "Foo Corp")
        .verified_domain(&foo, "foo-corp.com");
    let send = async |event: &str, data: Value| {
        workos
            .webhook(event, data)
            .send(cluster.app())
            .await
            .assert_ok();
    };
    let sign_in = async |id: &str, email: &str, role: &str| {
        workos
            .sign_in(
                cluster.app(),
                FakeUser::new(id).email(email).organization(&foo, role),
            )
            .await
            .assert_redirect_to("/");
    };
    sign_in("user_dana", "dana@foo-corp.com", "admin").await;

    // Eve signs in first, as a WorkOS admin; then the directory provisions her, in no mapped
    // group, so she's a member, and her sign-ins don't change that.
    sign_in("user_eve", "eve@foo-corp.com", "admin").await;
    let (acme, eve) = (
        organization(&cluster, &foo).await,
        user(&cluster, "user_eve").await,
    );
    assert_eq!(role_of(&cluster, &eve, &acme).await, Some(Role::Admin));
    let eve_in_directory = directory_person(
        "directory_user_eve",
        "eve@foo-corp.com",
        "2030-01-01T00:00:00.000Z",
    );
    send("dsync.user.updated", eve_in_directory.clone()).await;
    assert_eq!(role_of(&cluster, &eve, &acme).await, Some(Role::Member));
    sign_in("user_eve", "eve@foo-corp.com", "admin").await;
    assert_eq!(role_of(&cluster, &eve, &acme).await, Some(Role::Member));
    let promoted = with(
        membership("user_eve", "admin", "active", "2030-01-01T00:01:00.000Z"),
        json!({ "organization_id": foo }),
    );
    send("organization_membership.updated", promoted).await;
    assert_eq!(role_of(&cluster, &eve, &acme).await, Some(Role::Member));
    // Her groups do: in Admins, which maps to admin, she's an admin.
    send(
        "dsync.group.user_added",
        in_group(eve_in_directory, "Admins"),
    )
    .await;
    assert_eq!(role_of(&cluster, &eve, &acme).await, Some(Role::Admin));

    // Ann is provisioned first, into Admins; her sign-in as a WorkOS member keeps her an admin.
    let ann = directory_person(
        "directory_user_ann",
        "ann@foo-corp.com",
        "2030-01-01T00:00:00.000Z",
    );
    send("dsync.user.created", ann.clone()).await;
    send("dsync.group.user_added", in_group(ann, "Admins")).await;
    sign_in("user_ann", "ann@foo-corp.com", "member").await;
    let ann = user(&cluster, "user_ann").await;
    assert_eq!(role_of(&cluster, &ann, &acme).await, Some(Role::Admin));

    // Fox is in no directory: his WorkOS role decides.
    sign_in("user_fox", "fox@foo-corp.com", "admin").await;
    let fox = user(&cluster, "user_fox").await;
    assert_eq!(role_of(&cluster, &fox, &acme).await, Some(Role::Admin));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_group_mappings_directory_sync_never_changes_a_role_after_the_join() {
    let cluster = cluster_with(1, |_| laravel_workos::WorkOSServiceProvider::<User>::new()).await;
    let foo = foo_corp();
    let workos = cluster
        .fake(0)
        .await
        .organization(&foo, "Foo Corp")
        .verified_domain(&foo, "foo-corp.com");
    let send = async |event: &str, data: Value| {
        workos
            .webhook(event, data)
            .send(cluster.app())
            .await
            .assert_ok();
    };
    let sign_in = async |id: &str, email: &str, role: &str| {
        workos
            .sign_in(
                cluster.app(),
                FakeUser::new(id).email(email).organization(&foo, role),
            )
            .await
            .assert_redirect_to("/");
    };
    sign_in("user_dana", "dana@foo-corp.com", "admin").await;

    // Eve is a WorkOS admin; her directory's updates leave her one, whatever her groups.
    sign_in("user_eve", "eve@foo-corp.com", "admin").await;
    let (acme, eve) = (
        organization(&cluster, &foo).await,
        user(&cluster, "user_eve").await,
    );
    let eve_in_directory = directory_person(
        "directory_user_eve",
        "eve@foo-corp.com",
        "2030-01-01T00:00:00.000Z",
    );
    send("dsync.user.updated", eve_in_directory.clone()).await;
    assert_eq!(role_of(&cluster, &eve, &acme).await, Some(Role::Admin));
    send(
        "dsync.group.user_added",
        in_group(eve_in_directory, "Engineering"),
    )
    .await;
    assert_eq!(role_of(&cluster, &eve, &acme).await, Some(Role::Admin));

    // Ann joins through her directory as a member; WorkOS makes her an admin, and the directory's
    // next update keeps that.
    send(
        "dsync.user.created",
        directory_person(
            "directory_user_ann",
            "ann@foo-corp.com",
            "2030-01-01T00:00:00.000Z",
        ),
    )
    .await;
    let ann = cluster
        .run(async || {
            User::first_where(User::email.eq("ann@foo-corp.com"))
                .await
                .unwrap()
                .unwrap()
        })
        .await;
    assert_eq!(role_of(&cluster, &ann, &acme).await, Some(Role::Member));
    sign_in("user_ann", "ann@foo-corp.com", "admin").await;
    assert_eq!(role_of(&cluster, &ann, &acme).await, Some(Role::Admin));
    send(
        "dsync.user.updated",
        directory_person(
            "directory_user_ann",
            "ann@foo-corp.com",
            "2030-01-01T00:01:00.000Z",
        ),
    )
    .await;
    assert_eq!(role_of(&cluster, &ann, &acme).await, Some(Role::Admin));
}
