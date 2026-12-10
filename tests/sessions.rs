//! The session middleware: each request's access token is checked against WorkOS's JWKS, an
//! expired one is refreshed, and a session that ended at WorkOS, or here, signs the browser out.

mod common;

use common::{User, cluster, fixture, with};
use laravel::db::{self, col, values};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_workos::FakeUser;
use serde_json::json;

async fn tokens(cluster: &common::Cluster, id: &str) -> Option<String> {
    let id = id.to_owned();
    cluster
        .run(async || {
            db::table("workos_sessions")
                .filter(col("id").eq(id))
                .value("tokens")
                .await
                .unwrap()
        })
        .await
}

fn refreshes(workos: &laravel_workos::WorkOSFake) -> usize {
    workos
        .sent()
        .iter()
        .filter(|request| request.body["grant_type"] == "refresh_token")
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_access_token_is_refreshed_once_and_the_new_tokens_kept() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let user = FakeUser::new("user_01")
        .session("session_01")
        .organization("org_01", "admin");
    let signed_in = workos.sign_in(cluster.app(), user).await;
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_ok();
    assert_eq!(refreshes(&workos), 0);
    let before = tokens(&cluster, "session_01")
        .await
        .expect("the session is stored");

    // Past the access token's five minutes, the next request refreshes it, in its organization.
    cluster.app().travel(10.minutes());
    let response = cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await;
    response.assert_ok();
    assert_eq!(response.json()["role"], "admin");
    assert_eq!(refreshes(&workos), 1);
    workos.assert_sent(|request| request.body["organization_id"] == "org_01");
    let after = tokens(&cluster, "session_01").await.unwrap();
    assert_ne!(before, after);

    // The refreshed token lasts: the next request doesn't refresh again.
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_ok();
    assert_eq!(refreshes(&workos), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_ended_at_workos_signs_the_browser_out_at_its_next_refresh() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let signed_in = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").session("session_01"),
        )
        .await;

    workos.revoke_sessions();
    // Until the access token expires, the session holds, as AuthKit's tokens are checked offline.
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_ok();
    cluster.app().travel(10.minutes());
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_redirect_to("/login");
    assert!(tokens(&cluster, "session_01").await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outage_at_workos_fails_the_refresh_without_signing_anyone_out() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let signed_in = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").session("session_01"),
        )
        .await;

    workos.outage();
    cluster.app().travel(10.minutes());
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_status(502);
    assert!(
        tokens(&cluster, "session_01").await.is_some(),
        "the session is kept"
    );

    workos.recover();
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_ok();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_session_webhook_signs_the_browser_out_at_once() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let signed_in = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").session("session_01"),
        )
        .await;

    let revoked = with(
        fixture("session.revoked")["data"].clone(),
        json!({ "id": "session_01", "user_id": "user_01" }),
    );
    workos
        .webhook("session.revoked", revoked)
        .send(cluster.app())
        .await
        .assert_ok();

    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_redirect_to("/login");
    cluster
        .app()
        .get("/me")
        .with_cookies_from(&signed_in)
        .header("accept", "application/json")
        .await
        .assert_unauthorized();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tokens_another_environment_signed_or_that_were_tampered_with_sign_the_browser_out() {
    // Two servers of one application, each faking WorkOS with a key of its own: a token one's
    // fake signed isn't one the other's JWKS publishes, as a token of another environment isn't.
    let cluster = cluster(2).await;
    let (ours, theirs) = (cluster.fake(0).await, cluster.fake(1).await);
    let signed_in = ours
        .sign_in(
            &cluster.apps[0],
            FakeUser::new("user_01").session("session_01"),
        )
        .await;
    theirs
        .sign_in(
            &cluster.apps[1],
            FakeUser::new("user_02").session("session_02"),
        )
        .await;
    cluster.apps[0]
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_ok();

    let foreign = tokens(&cluster, "session_02").await.unwrap();
    cluster
        .run(async || {
            db::table("workos_sessions")
                .filter(col("id").eq("session_01"))
                .update(values! { tokens: foreign })
                .await
                .unwrap();
        })
        .await;
    cluster.apps[0]
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_redirect_to("/login");
    assert!(tokens(&cluster, "session_01").await.is_none());

    // Tokens that don't unseal end the session too.
    let signed_in = ours
        .sign_in(
            &cluster.apps[0],
            FakeUser::new("user_01").session("session_03"),
        )
        .await;
    cluster
        .run(async || {
            db::table("workos_sessions")
                .filter(col("id").eq("session_03"))
                .update(values! { tokens: "not sealed" })
                .await
                .unwrap();
        })
        .await;
    cluster.apps[0]
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_redirect_to("/login");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workos_session_is_for_workos_sign_ins_only() {
    let cluster = cluster(1).await;
    let _workos = cluster.fake(0).await;
    let user = cluster
        .run(async || {
            create!(User {
                name: "Taylor",
                email: "taylor@example.com"
            })
            .await
            .unwrap()
        })
        .await;

    // A guest, and a user signed in another way, get what `Authenticated` gives a guest.
    cluster
        .app()
        .get("/me")
        .header("accept", "application/json")
        .await
        .assert_unauthorized();
    cluster.app().get("/me").await.assert_redirect_to("/login");
    cluster
        .app()
        .get("/me")
        .acting_as(&user)
        .header("accept", "application/json")
        .await
        .assert_unauthorized();
}
