//! Several servers on one database: a webhook delivered to two of them at once is processed
//! once, a listener that fails while two of them have its event runs again until it succeeds, two
//! events about one new person, on two servers at once, make one user, and two sign-ins into one
//! new organization make one, owned by the application's choice.

mod common;

use common::{FLAKY_EMAIL, User, cluster, fixture, flaky_runs, times_processed, with};
use laravel::db;
use laravel_workos::FakeUser;
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_webhook_delivered_to_two_servers_at_once_is_processed_once() {
    let cluster = cluster(2).await;
    let fakes = [cluster.fake(0).await, cluster.fake(1).await];
    let (first, second) = (&cluster.apps[0], &cluster.apps[1]);

    // Twenty events, each delivered twice to each server at the same moment, as WorkOS retries a
    // delivery it didn't see answered while the first is still being processed.
    for round in 0..20 {
        let id = format!("event_{round:02}");
        let delivery = fakes[0]
            .webhook("user.created", FakeUser::new(&format!("user_{round:02}")))
            .id(&id);
        let (a, b, c, d) = tokio::join!(
            delivery.clone().send(first),
            delivery.clone().send(second),
            delivery.clone().send(first),
            delivery.clone().send(second),
        );
        for response in [a, b, c, d] {
            response.assert_ok();
        }
        assert_eq!(
            cluster.run(async || times_processed(&id).await).await,
            1,
            "{id}"
        );
    }
    let (events, processed) = cluster
        .run(async || {
            let events = db::table("workos_webhook_events").count().await.unwrap();
            let processed = db::table("processed_events").count().await.unwrap();
            (events, processed)
        })
        .await;
    assert_eq!((events, processed), (20, 20));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_events_about_one_new_person_on_two_servers_make_one_user() {
    let cluster = cluster(2).await;
    let added = fixture("dsync.group.user_added")["data"].clone();
    let organization = added["user"]["organization_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let fakes = [
        cluster
            .fake(0)
            .await
            .verified_domain(&organization, "example.com"),
        cluster
            .fake(1)
            .await
            .verified_domain(&organization, "example.com"),
    ];

    for round in 0..10 {
        let email = format!("person{round}@example.com");
        let person = with(
            added["user"].clone(),
            json!({ "id": format!("directory_user_{round}"), "email": email }),
        );
        let created = fakes[0].webhook("dsync.user.created", person.clone());
        let grouped = fakes[1].webhook(
            "dsync.group.user_added",
            with(added.clone(), json!({ "user": person })),
        );
        let (a, b) = tokio::join!(
            created.clone().send(&cluster.apps[0]),
            grouped.clone().send(&cluster.apps[1])
        );
        // A delivery that lost a race fails and WorkOS sends it again; the retry finds the user.
        if !a.status().is_success() {
            created.send(&cluster.apps[0]).await.assert_ok();
        }
        if !b.status().is_success() {
            grouped.send(&cluster.apps[1]).await.assert_ok();
        }
        let users = cluster
            .run(async || {
                User::query()
                    .filter(User::email.eq(&email))
                    .count()
                    .await
                    .unwrap()
            })
            .await;
        assert_eq!(users, 1, "{email}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_listener_that_fails_while_two_servers_have_its_event_runs_again_once() {
    let cluster = cluster(2).await;
    let fakes = [cluster.fake(0).await, cluster.fake(1).await];

    for round in 0..10 {
        let id = format!("event_flaky_{round:02}");
        let delivery = fakes[0]
            .webhook(
                "user.created",
                FakeUser::new(&format!("user_{round:02}")).email(FLAKY_EMAIL),
            )
            .id(&id);
        let (a, b) = tokio::join!(
            delivery.clone().send(&cluster.apps[0]),
            delivery.clone().send(&cluster.apps[1]),
        );
        // The delivery whose listener failed fails, and WorkOS sends it again.
        for (server, response) in [a, b].into_iter().enumerate() {
            if !response.status().is_success() {
                delivery
                    .clone()
                    .send(&cluster.apps[server])
                    .await
                    .assert_ok();
            }
        }
        assert_eq!(flaky_runs(&id), 2, "{id}: it failed once, then succeeded");
        assert_eq!(
            cluster.run(async || times_processed(&id).await).await,
            1,
            "{id}: the listeners after it ran once"
        );
    }
}

#[cfg(feature = "organizations")]
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_sign_ins_into_one_new_organization_on_two_servers_make_one_owned_as_chosen() {
    use laravel_organization::{Organization, Tenant};
    use laravel_workos::WorkOSOrganization;

    let cluster = common::cluster_with(2, |_| {
        common::provider().choose_owner_using(|_, _| async move {
            let support = User::first_where(User::email.eq("support@example.com")).await?;
            Ok(support.map(|user| user.id))
        })
    })
    .await;
    let fakes = [cluster.fake(0).await, cluster.fake(1).await];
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

    for round in 0..10_u64 {
        let organization = format!("org_{round:02}");
        let people = [
            FakeUser::new(&format!("user_a{round}")).organization(&organization, "admin"),
            FakeUser::new(&format!("user_b{round}")).organization(&organization, "member"),
        ];
        let (a, b) = tokio::join!(
            fakes[0].sign_in(&cluster.apps[0], people[0].clone()),
            fakes[1].sign_in(&cluster.apps[1], people[1].clone()),
        );
        // On SQLite too, whose one writer the other sign-in waits for.
        a.assert_redirect_to("/");
        b.assert_redirect_to("/");
        let (organizations, owner, members) = cluster
            .run(async || {
                let made = Organization::find_by_workos_id(&organization)
                    .await
                    .unwrap()
                    .expect("the organization is linked");
                (
                    Organization::query().count().await.unwrap(),
                    made.owner_id,
                    made.members().await.unwrap().len(),
                )
            })
            .await;
        assert_eq!(
            (organizations, owner, members),
            (round + 1, support.id, 3),
            "{organization}: one organization, Support's, with both members"
        );
    }
}

// A person signs in as a WorkOS admin on one server while their directory provisions them, in no
// mapped group, on another: whichever commits first, the directory's role is the one that stays.
#[cfg(feature = "organizations")]
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_in_and_a_directory_event_about_one_person_on_two_servers_leave_the_directorys_role()
{
    use laravel_organization::{HasOrganizations, Organization, Role};
    use laravel_workos::WorkOSOrganization;

    let cluster = cluster(2).await;
    let foo = fixture("dsync.user.created")["data"]["organization_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let fakes = [
        cluster.fake(0).await.verified_domain(&foo, "foo-corp.com"),
        cluster.fake(1).await.verified_domain(&foo, "foo-corp.com"),
    ];
    fakes[0]
        .sign_in(
            &cluster.apps[0],
            FakeUser::new("user_owner").organization(&foo, "admin"),
        )
        .await
        .assert_redirect_to("/");

    for round in 0..10_u64 {
        let email = format!("person{round}@foo-corp.com");
        let person = FakeUser::new(&format!("user_person{round}")).email(&email);
        fakes[0]
            .sign_in(
                &cluster.apps[0],
                person.clone().organization(&foo, "member"),
            )
            .await
            .assert_redirect_to("/");
        let provisioned = fakes[1].webhook(
            "dsync.user.created",
            with(
                fixture("dsync.user.created")["data"].clone(),
                json!({ "id": format!("directory_user_{round}"), "email": email }),
            ),
        );
        // The sign-in starts a little later each round, so in some rounds it waits for the
        // directory event's transaction, and in others the event waits for the sign-in's.
        let (signed_in, delivered) = tokio::join!(
            async {
                tokio::time::sleep(std::time::Duration::from_millis(round * 3)).await;
                fakes[0]
                    .sign_in(&cluster.apps[0], person.clone().organization(&foo, "admin"))
                    .await
            },
            provisioned.clone().send(&cluster.apps[1]),
        );
        signed_in.assert_redirect_to("/");
        if !delivered.status().is_success() {
            provisioned.send(&cluster.apps[1]).await.assert_ok();
        }
        let role = cluster
            .run(async || {
                let organization = Organization::find_by_workos_id(&foo)
                    .await
                    .unwrap()
                    .unwrap();
                User::first_where(User::email.eq(&email))
                    .await
                    .unwrap()
                    .unwrap()
                    .role_in(&organization)
                    .await
                    .unwrap()
            })
            .await;
        assert_eq!(role, Some(Role::Member), "{email}");
    }
}
