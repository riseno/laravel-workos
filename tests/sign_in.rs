//! AuthKit sign-in: the redirect with its state and PKCE, the callback that checks them and makes
//! the local user, sign-out that revokes the WorkOS session, and the pages AuthKit hosts.

mod common;

use common::{User, cluster, cluster_with_env, provider, query_of};
use laravel::db::{self, col};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel_workos::FakeUser;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn login_sends_the_browser_to_authkit_with_a_state_and_a_pkce_challenge() {
    let cluster = cluster(1).await;
    let _workos = cluster.fake(0).await;

    let response = cluster.app().get("/login").await;
    response
        .assert_redirect()
        .assert_session_present("workos_sign_in");
    let location = response.header("location").expect("a redirect").to_owned();
    let query = query_of(&location);
    assert!(
        location.contains("/user_management/authorize?"),
        "{location}"
    );
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["provider"], "authkit");
    assert_eq!(query["redirect_uri"], "http://localhost/authenticate");
    assert_eq!(query["code_challenge_method"], "S256");
    assert!(query["state"].len() >= 32);
    assert!(!query.contains_key("screen_hint"));

    // A handler of the application's chooses SSO, from a form: the work email's domain.
    let sso = query_of(
        cluster
            .app()
            .post("/sso")
            .form(serde_json::json!({ "email": "dana@acme.com" }))
            .await
            .header("location")
            .unwrap(),
    );
    assert_eq!(
        (sso["login_hint"].as_str(), sso["domain_hint"].as_str()),
        ("dana@acme.com", "acme.com")
    );

    // Sign-up is AuthKit's page too.
    let register = query_of(
        cluster
            .app()
            .get("/register")
            .await
            .header("location")
            .unwrap(),
    );
    assert_eq!(register["screen_hint"], "sign-up");

    // An Inertia visit can't follow a redirect to another site.
    cluster
        .app()
        .get("/login")
        .header("x-inertia", "true")
        .await
        .assert_status(409)
        .assert_header_present("x-inertia-location");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn guests_are_sent_to_authkit_and_come_back_signed_in_as_their_local_user() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;

    // `Authenticate` sends a guest to the package's login page, remembering where they were.
    let guest = cluster.app().get("/dashboard").await;
    guest.assert_redirect_to("/login");

    let dana = FakeUser::new("user_01")
        .email("Dana@Example.com")
        .name("Dana Scully")
        .avatar("https://example.com/dana.png")
        .permissions(["posts:create"]);
    // The fake checks, as WorkOS does, that the exchange's verifier answers the challenge the
    // sign-in sent AuthKit.
    let response = workos.sign_in(cluster.app(), dana.clone()).await;
    response.assert_redirect_to("/").assert_authenticated();

    let user = cluster
        .run(async || {
            User::first_where(User::workos_id.eq("user_01"))
                .await
                .unwrap()
                .unwrap()
        })
        .await;
    assert_eq!(
        (
            user.email.as_str(),
            user.name.as_str(),
            user.avatar.as_deref()
        ),
        (
            "dana@example.com",
            "Dana Scully",
            Some("https://example.com/dana.png")
        )
    );
    assert!(user.email_verified_at.is_some());
    assert!(user.password.is_none());

    workos.assert_sent(|request| {
        request.path == "/user_management/authenticate"
            && request.body["grant_type"] == "authorization_code"
            && request.body["ip_address"].is_string()
    });

    let dashboard = cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&response)
        .await;
    dashboard.assert_ok();
    let json = dashboard.json();
    assert_eq!(json["email"], "dana@example.com");
    assert_eq!(json["workos_user"], "user_01");
    assert_eq!(json["can_create_posts"], true);
    let session = json["session"].as_str().unwrap().to_owned();
    let stored: Option<i64> = cluster
        .run(async || {
            db::table("workos_sessions")
                .filter(col("id").eq(&session))
                .value("user_id")
                .await
                .unwrap()
        })
        .await;
    assert_eq!(stored, Some(user.id));

    // A second sign-in finds the same user, and updates them from WorkOS.
    let again = workos
        .sign_in(cluster.app(), dana.name("Dana Katherine Scully"))
        .await;
    again.assert_redirect_to("/");
    let users = cluster
        .run(async || User::query().count().await.unwrap())
        .await;
    assert_eq!(users, 1);
    let renamed = cluster
        .run(async || User::query().find(user.id).await.unwrap().unwrap())
        .await;
    assert_eq!(renamed.name, "Dana Katherine Scully");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_callback_this_browser_didnt_start_or_already_used_is_refused() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;

    // No sign-in started in this session.
    cluster
        .app()
        .get("/authenticate?code=code_fake_x&state=forged")
        .await
        .assert_forbidden()
        .assert_guest();

    // A state that isn't this sign-in's.
    let login = cluster.app().get("/login").await;
    cluster
        .app()
        .get("/authenticate?code=code_fake_x&state=forged")
        .with_cookies_from(&login)
        .await
        .assert_forbidden();

    // A sign-in's state works once: after the callback, the session has no sign-in waiting.
    let signed_in = workos
        .sign_in(cluster.app(), FakeUser::new("user_01"))
        .await;
    signed_in.assert_redirect_to("/");
    cluster
        .app()
        .get("/authenticate?code=code_fake_again&state=anything")
        .with_cookies_from(&signed_in)
        .await
        .assert_forbidden();
    workos.assert_not_sent(|request| request.body["code"] == "code_fake_again");

    // A user who cancels on AuthKit's page is sent back with an error.
    let login = cluster.app().get("/login").await;
    let state = query_of(login.header("location").unwrap())["state"].clone();
    let cancelled = cluster
        .app()
        .get(format!(
            "/authenticate?error=access_denied&error_description=The+user+cancelled&state={state}"
        ))
        .with_cookies_from(&login)
        .await;
    cancelled
        .assert_forbidden()
        .assert_see("The user cancelled")
        .assert_guest();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_existing_account_is_linked_by_a_verified_email_and_never_taken_over() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let (taylor, linked) = cluster
        .run(async || {
            let taylor = create!(User {
                name: "Taylor",
                email: "taylor@example.com",
                email_verified_at: Some(laravel::now().timestamp()),
            })
            .await
            .unwrap();
            let linked = create!(User {
                name: "Linked",
                email: "linked@example.com",
                workos_id: Some("user_linked".to_owned()),
            })
            .await
            .unwrap();
            (taylor, linked)
        })
        .await;

    // A verified address links the account that has it, its own address verified too.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_taylor").email("taylor@example.com"),
        )
        .await
        .assert_redirect_to("/")
        .assert_authenticated_as(&taylor);
    let taylor = cluster
        .run(async || User::query().find(taylor.id).await.unwrap().unwrap())
        .await;
    assert_eq!(taylor.workos_id.as_deref(), Some("user_taylor"));

    // An unverified one doesn't, and neither does an account linked to another WorkOS user.
    let unverified = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_mallory").unverified_email("taylor@example.com"),
        )
        .await;
    unverified.assert_forbidden().assert_guest();
    let other = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_eve").email("linked@example.com"),
        )
        .await;
    other.assert_forbidden().assert_guest();
    let linked = cluster
        .run(async || User::query().find(linked.id).await.unwrap().unwrap())
        .await;
    assert_eq!(linked.workos_id.as_deref(), Some("user_linked"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sign_in_the_callback_refuses_ends_its_workos_session() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    cluster
        .run(async || {
            create!(User {
                name: "Taylor",
                email: "taylor@example.com",
            })
            .await
            .unwrap()
        })
        .await;

    // AuthKit keeps its own session for whoever WorkOS signed in: left alone, every later `/login`
    // came straight back as them and was refused again, so nobody could sign in from that browser.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_taylor")
                .email("taylor@example.com")
                .session("session_01"),
        )
        .await
        .assert_forbidden()
        .assert_guest();
    workos.assert_sent(|request| {
        request.path == "/user_management/sessions/revoke"
            && request.body["session_id"] == "session_01"
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signing_out_revokes_the_workos_session_and_ends_authkits() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let signed_in = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").session("session_01"),
        )
        .await;

    let response = cluster
        .app()
        .post("/logout")
        .with_cookies_from(&signed_in)
        .from("/dashboard")
        .await;
    response.assert_redirect().assert_guest();
    let location = response.header("location").unwrap().to_owned();
    assert!(
        location.contains("/user_management/sessions/logout"),
        "{location}"
    );
    let query = query_of(&location);
    assert_eq!(
        (query["session_id"].as_str(), query["return_to"].as_str()),
        ("session_01", "http://localhost")
    );
    workos.assert_session_revoked();
    workos.assert_sent(|request| request.body["session_id"] == "session_01");
    let left = cluster
        .run(async || db::table("workos_sessions").count().await.unwrap())
        .await;
    assert_eq!(left, 0);

    // The old cookie no longer signs anyone in.
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_redirect_to("/login");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_callback_is_wherever_workos_redirect_url_says() {
    let cluster = cluster_with_env(
        1,
        |_| provider(),
        &[("WORKOS_REDIRECT_URL", "/auth/callback")],
    )
    .await;
    let workos = cluster.fake(0).await;

    let login = cluster.app().get("/login").await;
    assert_eq!(
        query_of(login.header("location").unwrap())["redirect_uri"],
        "http://localhost/auth/callback"
    );
    workos
        .sign_in(cluster.app(), FakeUser::new("user_01"))
        .await
        .assert_redirect_to("/")
        .assert_authenticated();
    cluster.app().get("/authenticate").await.assert_not_found();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_guest_signs_in_from_their_own_browser_and_lands_on_the_page_they_wanted() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;

    let guest = cluster.app().get("/dashboard").await;
    guest.assert_redirect_to("/login");
    let signed_in = workos
        .sign_in(cluster.app(), FakeUser::new("user_01"))
        .with_cookies_from(&guest)
        .await;
    signed_in.assert_redirect_to("/dashboard");
    cluster
        .app()
        .get("/dashboard")
        .with_cookies_from(&signed_in)
        .await
        .assert_ok();
}
