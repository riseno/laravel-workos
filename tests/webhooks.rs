//! The webhook route: verified, stored once by event id, queued, processed once, and turned into
//! Laravel events whose listeners run again on a retry.

mod common;

use common::{FLAKY_EMAIL, User, WEBHOOK_SECRET, cluster, fixture, flaky_runs, times_processed};
use laravel::db::{self, col};
use laravel::event;
use laravel::model::create;
use laravel::queue;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_workos::{
    AuthenticationFactorCreated, AuthenticationFactorDeleted, AuthenticationFactorVerified,
    DirectoryGroupCreated, DirectoryGroupDeleted, DirectoryGroupUpdated, DirectoryUserAddedToGroup,
    DirectoryUserCreated, DirectoryUserDeleted, DirectoryUserRemovedFromGroup,
    DirectoryUserUpdated, FakeDirectory, FakeDirectoryUser, FakeGroup, FakeMembership, FakeSession,
    FakeUser, MembershipCreated, MembershipDeleted, MembershipUpdated, ProcessWebhook,
    SessionCreated, SessionRevoked, UserCreated, UserDeleted, UserUpdated, WebhookReceived,
};
use serde_json::json;

async fn stored(
    cluster: &common::Cluster,
) -> Vec<(String, Option<laravel::time::Timestamp>, Option<String>)> {
    cluster
        .run(async || {
            db::table("workos_webhook_events")
                .select(["id", "processed_at", "last_error"])
                .order_by("id")
                .get()
                .await
                .unwrap()
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delivery_is_stored_once_processed_once_and_dispatched_as_its_event() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let events = cluster
        .run(async || event::fake().only::<UserCreated>())
        .await;

    let created = fixture("user.created");
    let delivery = workos
        .webhook("user.created", created["data"].clone())
        .id("event_01");
    delivery
        .clone()
        .send(cluster.app())
        .await
        .assert_ok()
        .assert_json_path("received", true);
    // WorkOS retries a delivery it didn't see answered; the event isn't processed again.
    delivery.send(cluster.app()).await.assert_ok();

    events.assert_dispatched_times::<UserCreated>(1);
    events.assert_dispatched_where::<UserCreated>(|event| {
        event.event_id == "event_01"
            && event.user.email == "todd@example.com"
            && event.user_id.is_none()
    });
    assert_eq!(
        cluster
            .run(async || times_processed("event_01").await)
            .await,
        1
    );
    let rows = stored(&cluster).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].1.is_some(), "the event is marked processed");

    // A job run again, as a retry would, finds it processed and does nothing.
    cluster
        .app()
        .job(ProcessWebhook {
            id: "event_01".to_owned(),
        })
        .await
        .assert_succeeded();
    assert_eq!(
        cluster
            .run(async || times_processed("event_01").await)
            .await,
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_route_stores_the_event_and_queues_its_processing() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let queue = cluster.run(async || queue::fake()).await;

    workos
        .webhook("user.created", FakeUser::new("user_01"))
        .id("event_01")
        .send(cluster.app())
        .await
        .assert_ok();

    queue.assert_pushed_where::<ProcessWebhook>(|job| job.id == "event_01");
    let rows = stored(&cluster).await;
    assert_eq!((rows.len(), rows[0].1), (1, None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signatures_that_dont_verify_are_refused_and_nothing_is_stored() {
    let cluster = cluster(1).await;
    let user: serde_json::Value = FakeUser::new("user_01").into();
    let body = json!({ "id": "event_01", "event": "user.created", "data": user, "created_at": "2026-12-10T12:00:00Z" })
        .to_string();
    let now = cluster
        .run(async || laravel::now().timestamp().as_millisecond())
        .await;
    let signed = |secret: &str, at: i64| {
        let at = at.to_string();
        format!(
            "t={at}, v1={}",
            workos::compute_webhook_signature(secret, &at, &body)
        )
    };
    let post = |signature: Option<String>| {
        let mut request = cluster
            .app()
            .post("/workos/webhook")
            .header("content-type", "application/json")
            .body(body.clone());
        if let Some(signature) = signature {
            request = request.header("workos-signature", signature);
        }
        request
    };

    post(None).await.assert_status(400);
    post(Some(signed("whsec_someone_else", now)))
        .await
        .assert_status(400)
        .assert_error_where::<laravel_workos::Error>(|error| {
            error
                .to_string()
                .contains("WORKOS_WEBHOOK_SECRET is this endpoint's secret")
        });
    // Older than the tolerance, three minutes: a replay of a delivery someone kept, or a clock
    // that's off. The secret is right, so the message says to look at the time.
    post(Some(signed(WEBHOOK_SECRET, now - 10 * 60 * 1000)))
        .await
        .assert_status(400)
        .assert_error_where::<laravel_workos::Error>(|error| {
            let message = error.to_string();
            matches!(error, laravel_workos::Error::StaleSignature(600))
                && message.contains("clock")
                && message.contains("WORKOS_WEBHOOK_TOLERANCE")
                && !message.contains("WORKOS_WEBHOOK_SECRET")
        });
    post(Some("t=1, v1=abc, v2=def".to_owned()))
        .await
        .assert_status(400);
    assert!(stored(&cluster).await.is_empty());

    // A correct signature over a body that isn't an event is refused too.
    let mut bad = cluster
        .app()
        .post("/workos/webhook")
        .header("content-type", "application/json");
    let at = now.to_string();
    bad = bad
        .header(
            "workos-signature",
            format!(
                "t={at}, v1={}",
                workos::compute_webhook_signature(WEBHOOK_SECRET, &at, "[]")
            ),
        )
        .body("[]");
    bad.await.assert_status(400);

    // The right one passes.
    post(Some(signed(WEBHOOK_SECRET, now))).await.assert_ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_events_update_the_local_user_and_a_deletion_ends_their_sessions() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let events = cluster
        .run(async || event::fake().only::<UserUpdated>().only::<UserDeleted>())
        .await;
    let signed_in = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").email("dana@example.com"),
        )
        .await;
    let dana = cluster
        .run(async || {
            User::first_where(User::workos_id.eq("user_01"))
                .await
                .unwrap()
                .unwrap()
        })
        .await;

    workos
        .webhook(
            "user.updated",
            FakeUser::new("user_01")
                .email("dana@new.example")
                .name("Dana Scully"),
        )
        .send(cluster.app())
        .await
        .assert_ok();
    let updated = cluster
        .run(async || User::query().find(dana.id).await.unwrap().unwrap())
        .await;
    assert_eq!(
        (updated.email.as_str(), updated.name.as_str()),
        ("dana@new.example", "Dana Scully")
    );
    events.assert_dispatched_where::<UserUpdated>(|event| event.user_id == Some(dana.id));

    // An update for someone who never signed in here makes nobody.
    workos
        .webhook("user.updated", FakeUser::new("user_02"))
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(
        cluster
            .run(async || User::query().count().await.unwrap())
            .await,
        1
    );

    workos
        .webhook("user.deleted", FakeUser::new("user_01"))
        .send(cluster.app())
        .await
        .assert_ok();
    events.assert_dispatched_where::<UserDeleted>(|event| event.user_id == Some(dana.id));
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_redirect_to("/login");
    // The local user stays, for the application to delete or keep.
    assert!(
        cluster
            .run(async || User::query().find(dana.id).await.unwrap())
            .await
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_event_is_webhook_received_even_those_without_a_type() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let events = cluster
        .run(async || event::fake().only::<WebhookReceived>())
        .await;

    workos
        .webhook(
            "connection.activated",
            json!({ "object": "connection", "id": "conn_01" }),
        )
        .id("event_02")
        .send(cluster.app())
        .await
        .assert_ok();

    events.assert_dispatched_where::<WebhookReceived>(|received| {
        received.event.id == "event_02" && received.event.event == "connection.activated"
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_keeps_the_event_with_its_error_and_a_retry_processes_it() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").email("a@example.com"),
        )
        .await;
    let taken = cluster
        .run(async || {
            create!(User {
                name: "B",
                email: "b@example.com"
            })
            .await
            .unwrap()
        })
        .await;

    // The new address is another account's, so the update fails, and everything rolls back.
    let delivery = workos
        .webhook(
            "user.updated",
            FakeUser::new("user_01").email("b@example.com"),
        )
        .id("event_03");
    delivery
        .clone()
        .send(cluster.app())
        .await
        .assert_server_error();
    let rows = stored(&cluster).await;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].1.is_none(), "a failed event isn't marked processed");
    assert!(rows[0].2.is_some(), "it keeps the error");
    assert_eq!(
        cluster
            .run(async || times_processed("event_03").await)
            .await,
        0
    );

    // Once the conflict is gone, WorkOS's retry goes through.
    cluster
        .run(async || {
            db::table("users")
                .filter(col("id").eq(taken.id))
                .delete()
                .await
                .unwrap()
        })
        .await;
    delivery.send(cluster.app()).await.assert_ok();
    assert_eq!(
        cluster
            .run(async || times_processed("event_03").await)
            .await,
        1
    );
    let rows = stored(&cluster).await;
    assert!(rows[0].1.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_listener_that_fails_runs_again_on_the_retry() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;

    // The processing commits, then a listener fails: the job fails, and the event is left to
    // process again, with the listener's reason.
    workos
        .webhook("user.created", FakeUser::new("user_01").email(FLAKY_EMAIL))
        .id("event_04")
        .send(cluster.app())
        .await
        .assert_server_error();
    let rows = stored(&cluster).await;
    assert!(rows[0].1.is_none(), "it isn't processed");
    assert!(
        rows[0]
            .2
            .as_deref()
            .is_some_and(|error| error.contains("fails its first run")),
        "{:?}",
        rows[0].2
    );
    assert_eq!(flaky_runs("event_04"), 1);

    // The queue's retry processes it again: the listener runs again and succeeds, and the
    // listeners after it run.
    cluster
        .app()
        .job(ProcessWebhook {
            id: "event_04".to_owned(),
        })
        .await
        .assert_succeeded();
    assert_eq!(flaky_runs("event_04"), 2);
    assert_eq!(
        cluster
            .run(async || times_processed("event_04").await)
            .await,
        1
    );
    assert!(stored(&cluster).await[0].1.is_some(), "it's processed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_payload_the_sdk_cant_read_is_refused_with_the_field_it_needs() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;

    workos
        .webhook(
            "session.revoked",
            json!({ "object": "session", "id": "session_01" }),
        )
        .send(cluster.app())
        .await
        .assert_status(400)
        .assert_error_where::<laravel_workos::Error>(|error| error.to_string().contains("user_id"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fake_signs_deliveries_late_or_with_another_secret_to_test_refusals() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let delivery = workos.webhook("user.created", FakeUser::new("user_01"));

    delivery
        .clone()
        .signed_ago(10.minutes())
        .send(cluster.app())
        .await
        .assert_status(400)
        .assert_error_where::<laravel_workos::Error>(|error| {
            matches!(error, laravel_workos::Error::StaleSignature(600))
        });
    delivery
        .clone()
        .signed_with("whsec_someone_else")
        .send(cluster.app())
        .await
        .assert_status(400)
        .assert_error_where::<laravel_workos::Error>(|error| {
            matches!(error, laravel_workos::Error::InvalidSignature(_))
        });
    assert!(stored(&cluster).await.is_empty());

    // Within the tolerance it goes through.
    delivery
        .signed_ago(1.minutes())
        .send(cluster.app())
        .await
        .assert_ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fake_builds_the_data_of_every_event_the_package_handles() {
    let cluster = cluster(1).await;
    let workos = cluster
        .fake(0)
        .await
        .verified_domain("org_fake", "example.com");
    let events = cluster.run(async || event::fake()).await;
    let send = async |event: &str, data: serde_json::Value| {
        workos
            .webhook(event, data)
            .send(cluster.app())
            .await
            .assert_ok();
    };
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").session("session_01"),
        )
        .await
        .assert_redirect_to("/");

    for event in ["user.created", "user.updated", "user.deleted"] {
        send(event, FakeUser::new("user_01").into()).await;
    }
    let membership = FakeMembership::new("user_01", "org_fake").role("admin");
    send(
        "organization_membership.created",
        membership.clone().pending().into(),
    )
    .await;
    send("organization_membership.updated", membership.clone().into()).await;
    send(
        "organization_membership.deleted",
        membership.inactive().into(),
    )
    .await;
    let eve = FakeDirectoryUser::new("directory_user_eve").name("Eve Adams");
    let admins = FakeGroup::new("directory_group_admins", "Admins");
    send("dsync.user.created", eve.clone().into()).await;
    send("dsync.group.created", admins.clone().into()).await;
    send("dsync.group.user_added", admins.member(eve.clone())).await;
    send("dsync.group.updated", admins.clone().into()).await;
    send("dsync.group.user_removed", admins.member(eve.clone())).await;
    send("dsync.group.deleted", admins.into()).await;
    send("dsync.user.updated", eve.clone().suspended().into()).await;
    send("dsync.user.deleted", eve.into()).await;
    send(
        "dsync.deleted",
        FakeDirectory::new("directory_fake", "org_fake").into(),
    )
    .await;
    send(
        "session.created",
        FakeSession::new("session_02", "user_01").into(),
    )
    .await;
    send(
        "session.revoked",
        FakeSession::new("session_01", "user_01").into(),
    )
    .await;
    for (event, fixture) in [
        (
            "authentication_factor.created",
            include_str!("fixtures/authentication_factor.created.json"),
        ),
        (
            "authentication_factor.deleted",
            include_str!("fixtures/authentication_factor.deleted.json"),
        ),
        (
            "authentication_factor.verified",
            include_str!("fixtures/authentication_factor.verified.json"),
        ),
    ] {
        let mut payload: serde_json::Value = serde_json::from_str(fixture).unwrap();
        payload["data"]["user_id"] = json!("user_01");
        send(event, payload["data"].take()).await;
    }
    #[cfg(feature = "organizations")]
    for event in ["organization.updated", "organization.deleted"] {
        send(
            event,
            laravel_workos::FakeOrganization::new("org_fake", "Fake Inc.").into(),
        )
        .await;
    }

    events.assert_dispatched::<UserCreated>();
    events.assert_dispatched::<UserUpdated>();
    events.assert_dispatched::<UserDeleted>();
    events.assert_dispatched::<MembershipCreated>();
    events.assert_dispatched::<MembershipUpdated>();
    events.assert_dispatched::<MembershipDeleted>();
    events.assert_dispatched_where::<DirectoryUserCreated>(|event| event.user_id.is_some());
    events.assert_dispatched::<DirectoryUserUpdated>();
    events.assert_dispatched::<DirectoryUserDeleted>();
    events.assert_dispatched::<DirectoryGroupCreated>();
    events.assert_dispatched::<DirectoryGroupUpdated>();
    events.assert_dispatched::<DirectoryGroupDeleted>();
    events.assert_dispatched::<DirectoryUserAddedToGroup>();
    events.assert_dispatched::<DirectoryUserRemovedFromGroup>();
    events.assert_dispatched::<SessionCreated>();
    events.assert_dispatched::<SessionRevoked>();
    events.assert_dispatched::<AuthenticationFactorCreated>();
    events.assert_dispatched::<AuthenticationFactorDeleted>();
    events.assert_dispatched_where::<AuthenticationFactorVerified>(|event| {
        event.factor.id == "auth_factor_01FVYZ5QM8N98T9ME5BCB2BBMJ" && event.user_id.is_some()
    });
    events.assert_dispatched_where::<WebhookReceived>(|received| {
        received.event.event == "dsync.deleted"
    });
}
