//! Several servers on one database: a webhook delivered to two of them at once is processed
//! once, and two events about one new person, on two servers at once, make one user.

mod common;

use common::{User, cluster, fixture, times_processed, with};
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
    let fakes = [cluster.fake(0).await, cluster.fake(1).await];
    let added = fixture("dsync.group.user_added")["data"].clone();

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
