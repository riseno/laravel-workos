//! Directory Sync: users provisioned and deprovisioned from directory events, idempotently and
//! in any order, made or linked only on their organization's verified domains, updated through
//! that link after, and kept unless the provider says to delete the ones it made.

mod common;

use common::{User, cluster, cluster_with, fixture, provider, with};
use laravel::db::{self, col, values};
use laravel::event;
use laravel::model::create;
use laravel::time::Timestamp;
use laravel_workos::{DirectoryUserCreated, DirectoryUserDeleted};
use serde_json::{Value, json};

fn directory_user(id: &str, email: &str, updated_at: &str) -> Value {
    with(
        fixture("dsync.user.created")["data"].clone(),
        json!({ "id": id, "email": email, "updated_at": updated_at }),
    )
}

/// The fake, with Foo Corp's domains, `foo-corp.com` and `example.com`, verified: Directory Sync
/// provisions only on them.
async fn fake(cluster: &common::Cluster) -> laravel_workos::WorkOSFake {
    cluster
        .fake(0)
        .await
        .verified_domain(&foo_corp(), "foo-corp.com")
        .verified_domain(&foo_corp(), "example.com")
}

/// The WorkOS organization the fixtures' directory belongs to, Foo Corp.
fn foo_corp() -> String {
    fixture("dsync.user.created")["data"]["organization_id"]
        .as_str()
        .expect("the fixture names its organization")
        .to_owned()
}

async fn user_named(cluster: &common::Cluster, email: &str) -> Option<User> {
    let email = email.to_owned();
    cluster
        .run(async || User::first_where(User::email.eq(email)).await.unwrap())
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_provisioned_directory_user_becomes_one_local_user_however_often_its_sent() {
    let cluster = cluster(1).await;
    let workos = fake(&cluster).await;
    let events = cluster
        .run(async || event::fake().only::<DirectoryUserCreated>())
        .await;

    let created = fixture("dsync.user.created");
    workos
        .webhook("dsync.user.created", created["data"].clone())
        .send(cluster.app())
        .await
        .assert_ok();
    let veda = user_named(&cluster, "veda@foo-corp.com")
        .await
        .expect("Veda is provisioned");
    assert_eq!(veda.name, "Veda Torp");
    assert!(
        veda.email_verified_at.is_some(),
        "her directory vouches for her address"
    );
    assert!(
        veda.workos_id.is_none(),
        "she hasn't signed in through AuthKit yet"
    );
    events.assert_dispatched_where::<DirectoryUserCreated>(|event| event.user_id == Some(veda.id));

    // Another delivery of the same data, as a new event, changes nothing.
    workos
        .webhook("dsync.user.created", created["data"].clone())
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(
        cluster
            .run(async || User::query().count().await.unwrap())
            .await,
        1
    );

    // When she signs in, her AuthKit user links to the same account.
    workos
        .sign_in(
            cluster.app(),
            laravel_workos::FakeUser::new("user_veda").email("veda@foo-corp.com"),
        )
        .await
        .assert_redirect_to("/");
    let linked = user_named(&cluster, "veda@foo-corp.com").await.unwrap();
    assert_eq!(
        (linked.id, linked.workos_id.as_deref()),
        (veda.id, Some("user_veda"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_event_with_older_data_changes_nothing() {
    let cluster = cluster(1).await;
    let workos = fake(&cluster).await;

    // The update arrives first, then the creation it follows.
    let newer = with(
        directory_user(
            "directory_user_01",
            "lela@example.com",
            "2021-06-26T10:00:00.000Z",
        ),
        json!({ "first_name": "Lela", "last_name": "Block-Smith" }),
    );
    workos
        .webhook("dsync.user.updated", newer)
        .send(cluster.app())
        .await
        .assert_ok();
    let older = with(
        directory_user(
            "directory_user_01",
            "lela@example.com",
            "2021-06-25T10:00:00.000Z",
        ),
        json!({ "first_name": "Lela", "last_name": "Block" }),
    );
    workos
        .webhook("dsync.user.created", older)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(
        user_named(&cluster, "lela@example.com").await.unwrap().name,
        "Lela Block-Smith"
    );

    // A deletion older than the state stored doesn't deprovision either.
    let stale_delete = directory_user(
        "directory_user_01",
        "lela@example.com",
        "2021-06-25T11:00:00.000Z",
    );
    workos
        .webhook("dsync.user.deleted", stale_delete)
        .send(cluster.app())
        .await
        .assert_ok();
    let state: Option<String> = cluster
        .run(async || {
            db::table("workos_directory_users")
                .filter(col("id").eq("directory_user_01"))
                .value("state")
                .await
                .unwrap()
        })
        .await;
    assert_eq!(state.as_deref(), Some("active"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deprovisioning_keeps_the_local_user_by_default() {
    let cluster = cluster(1).await;
    let workos = fake(&cluster).await;
    let events = cluster
        .run(async || event::fake().only::<DirectoryUserDeleted>())
        .await;
    let created = directory_user(
        "directory_user_01",
        "lela@example.com",
        "2021-06-25T10:00:00.000Z",
    );
    workos
        .webhook("dsync.user.created", created)
        .send(cluster.app())
        .await
        .assert_ok();
    let lela = user_named(&cluster, "lela@example.com").await.unwrap();

    let deleted = with(
        fixture("dsync.user.deleted")["data"].clone(),
        json!({ "id": "directory_user_01", "email": "lela@example.com", "updated_at": "2021-06-26T10:00:00.000Z" }),
    );
    workos
        .webhook("dsync.user.deleted", deleted)
        .send(cluster.app())
        .await
        .assert_ok();
    assert!(user_named(&cluster, "lela@example.com").await.is_some());
    events.assert_dispatched_where::<DirectoryUserDeleted>(|event| event.user_id == Some(lela.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn told_to_it_deletes_the_users_the_directory_made_and_keeps_the_others() {
    let cluster = cluster_with(1, |_| provider().delete_deprovisioned_users()).await;
    let workos = fake(&cluster).await;
    // Taylor had an account, her address verified, before her directory linked it.
    cluster
        .run(async || {
            create!(User {
                name: "Taylor",
                email: "taylor@example.com",
                email_verified_at: Some(laravel::now().timestamp()),
            })
            .await
            .unwrap()
        })
        .await;
    for (id, email) in [
        ("directory_user_01", "lela@example.com"),
        ("directory_user_02", "taylor@example.com"),
    ] {
        let created = directory_user(id, email, "2021-06-25T10:00:00.000Z");
        workos
            .webhook("dsync.user.created", created)
            .send(cluster.app())
            .await
            .assert_ok();
    }

    // Suspended in the directory: an update to a state other than active deprovisions.
    for (id, email) in [
        ("directory_user_01", "lela@example.com"),
        ("directory_user_02", "taylor@example.com"),
    ] {
        let suspended = with(
            directory_user(id, email, "2021-06-26T10:00:00.000Z"),
            json!({ "state": "suspended", "previous_attributes": {} }),
        );
        workos
            .webhook("dsync.user.updated", suspended)
            .send(cluster.app())
            .await
            .assert_ok();
    }
    assert!(
        user_named(&cluster, "lela@example.com").await.is_none(),
        "the directory made Lela"
    );
    assert!(
        user_named(&cluster, "taylor@example.com").await.is_some(),
        "Taylor's account was hers already"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn existing_accounts_are_linked_only_on_the_organizations_verified_domains() {
    let cluster = cluster(1).await;
    let workos = cluster
        .fake(0)
        .await
        .verified_domain(&foo_corp(), "foo-corp.com");
    let events = cluster
        .run(async || event::fake().only::<DirectoryUserCreated>())
        .await;
    // Veda's account is on Foo Corp's verified domain; Dana's, at another company, isn't.
    let (veda, dana) = cluster
        .run(async || {
            let veda = create!(User {
                name: "Veda",
                email: "veda@foo-corp.com",
                email_verified_at: Some(laravel::now().timestamp()),
            });
            let dana = create!(User {
                name: "Dana",
                email: "dana@other.example"
            });
            (veda.await.unwrap(), dana.await.unwrap())
        })
        .await;

    for (id, email) in [
        ("directory_user_01", "veda@foo-corp.com"),
        ("directory_user_02", "dana@other.example"),
        ("directory_user_03", "new@other.example"),
    ] {
        let created = directory_user(id, email, "2021-06-25T10:00:00.000Z");
        workos
            .webhook("dsync.user.created", created)
            .send(cluster.app())
            .await
            .assert_ok();
    }

    events.assert_dispatched_where::<DirectoryUserCreated>(|event| {
        event.directory_user.id == "directory_user_01" && event.user_id == Some(veda.id)
    });
    // Foo Corp's directory lists Dana's address, but can't bring her account into Foo Corp.
    events.assert_dispatched_where::<DirectoryUserCreated>(|event| {
        event.directory_user.id == "directory_user_02" && event.user_id.is_none()
    });
    let untouched = cluster
        .run(async || User::query().find(dana.id).await.unwrap().unwrap())
        .await;
    assert_eq!(
        (untouched.name.as_str(), untouched.email_verified_at),
        ("Dana", None)
    );
    // An address outside the domains that nobody has makes no account either: the person's own
    // sign-up would land in one.
    events.assert_dispatched_where::<DirectoryUserCreated>(|event| {
        event.directory_user.id == "directory_user_03" && event.user_id.is_none()
    });
    assert!(user_named(&cluster, "new@other.example").await.is_none());
    #[cfg(feature = "organizations")]
    {
        use laravel_organization::{HasOrganizations, Organization};
        use laravel_workos::WorkOSOrganization;

        let members = cluster
            .run(async || {
                let foo = Organization::find_by_workos_id(&foo_corp())
                    .await
                    .unwrap()
                    .expect("Foo Corp is linked");
                (
                    veda.is_member_of(&foo).await.unwrap(),
                    dana.is_member_of(&foo).await.unwrap(),
                )
            })
            .await;
        assert_eq!(members, (true, false), "Dana isn't added to Foo Corp");
    }
}

/// Clears the account's `email_verified_at`, as an unverified address change and back does, or
/// the application.
async fn unverify(cluster: &common::Cluster, id: i64) {
    cluster
        .run(async || {
            db::table("users")
                .filter(col("id").eq(id))
                .update(values! { email_verified_at: None::<Timestamp> })
                .await
                .unwrap()
        })
        .await;
}

// The rules on verified domains and addresses are for making a link: once Lela's directory made
// her account, it updates and deprovisions it through that link, whatever its verification is
// now, as laravel-scim does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_directory_updates_the_account_it_linked_through_that_link() {
    let cluster = cluster_with(1, |_| provider().delete_deprovisioned_users()).await;
    let workos = fake(&cluster).await;
    let send = async |event: &str, data: Value| {
        workos
            .webhook(event, data)
            .send(cluster.app())
            .await
            .assert_ok();
    };
    let find = async |id: i64| {
        cluster
            .run(async || User::query().find(id).await.unwrap())
            .await
    };
    send(
        "dsync.user.created",
        directory_user(
            "directory_user_01",
            "lela@example.com",
            "2021-06-25T10:00:00.000Z",
        ),
    )
    .await;
    let lela = user_named(&cluster, "lela@example.com").await.unwrap();

    unverify(&cluster, lela.id).await;
    let renamed = with(
        directory_user(
            "directory_user_01",
            "lela@example.com",
            "2021-06-26T10:00:00.000Z",
        ),
        json!({ "first_name": "Lela", "last_name": "Block-Smith" }),
    );
    send("dsync.user.updated", renamed).await;
    let updated = find(lela.id).await.unwrap();
    assert_eq!(updated.name, "Lela Block-Smith");
    assert!(
        updated.email_verified_at.is_some(),
        "on Foo Corp's verified domain, her directory vouches for her address"
    );

    // An update that keeps a verified address doesn't ask WorkOS about the domain, so it applies
    // during an outage.
    workos.outage();
    let renamed = with(
        directory_user(
            "directory_user_01",
            "lela@example.com",
            "2021-06-26T11:00:00.000Z",
        ),
        json!({ "first_name": "Lela", "last_name": "Block" }),
    );
    send("dsync.user.updated", renamed).await;
    workos.recover();
    assert_eq!(find(lela.id).await.unwrap().name, "Lela Block");

    // A new address changes her account, rather than making another one.
    send(
        "dsync.user.updated",
        directory_user(
            "directory_user_01",
            "lela.block@example.com",
            "2021-06-27T10:00:00.000Z",
        ),
    )
    .await;
    assert_eq!(find(lela.id).await.unwrap().email, "lela.block@example.com");
    assert_eq!(
        cluster
            .run(async || User::query().count().await.unwrap())
            .await,
        1
    );

    // An address another account has isn't applied, or every event about her would fail.
    let taylor = cluster
        .run(async || {
            create!(User {
                name: "Taylor",
                email: "taylor@example.com"
            })
            .await
            .unwrap()
        })
        .await;
    let taken = with(
        directory_user(
            "directory_user_01",
            "taylor@example.com",
            "2021-06-27T11:00:00.000Z",
        ),
        json!({ "first_name": "Lela", "last_name": "Taylor" }),
    );
    send("dsync.user.updated", taken).await;
    let kept = find(lela.id).await.unwrap();
    assert_eq!(
        (kept.email.as_str(), kept.name.as_str()),
        ("lela.block@example.com", "Lela Taylor")
    );
    assert_eq!(find(taylor.id).await.unwrap().name, "Taylor");

    // Deleted from the directory, her verification cleared again: the account it made goes.
    unverify(&cluster, lela.id).await;
    let deleted = with(
        fixture("dsync.user.deleted")["data"].clone(),
        json!({ "id": "directory_user_01", "email": "lela.block@example.com", "updated_at": "2021-06-28T10:00:00.000Z" }),
    );
    send("dsync.user.deleted", deleted).await;
    assert!(
        find(lela.id).await.is_none(),
        "her directory made her account"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_directory_deprovisions_all_its_users() {
    let cluster = cluster_with(1, |_| provider().delete_deprovisioned_users()).await;
    let workos = fake(&cluster).await;
    let directory = fixture("dsync.deleted")["data"].clone();
    for (id, email) in [
        ("directory_user_01", "a@example.com"),
        ("directory_user_02", "b@example.com"),
    ] {
        let created = with(
            directory_user(id, email, "2021-06-25T10:00:00.000Z"),
            json!({ "directory_id": directory["id"] }),
        );
        workos
            .webhook("dsync.user.created", created)
            .send(cluster.app())
            .await
            .assert_ok();
    }
    assert_eq!(
        cluster
            .run(async || User::query().count().await.unwrap())
            .await,
        2
    );

    workos
        .webhook("dsync.deleted", directory)
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(
        cluster
            .run(async || User::query().count().await.unwrap())
            .await,
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_directory_user_without_an_email_is_kept_for_a_retry_with_the_reason() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let nameless = with(
        fixture("dsync.user.created")["data"].clone(),
        json!({ "email": null }),
    );
    workos
        .webhook("dsync.user.created", nameless)
        .send(cluster.app())
        .await
        .assert_server_error();
    let error: Option<Option<String>> = cluster
        .run(async || {
            db::table("workos_webhook_events")
                .value("last_error")
                .await
                .unwrap()
        })
        .await;
    assert!(
        error
            .flatten()
            .is_some_and(|error| error.contains("has no email"))
    );
}
