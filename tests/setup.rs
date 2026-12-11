//! Setting the package up: what stops an application from booting, what a missing key says, the
//! Admin Portal, and `workos:prune`.

mod common;

use common::{cluster, cluster_with, cluster_with_env, configure, provider};
use laravel::db::{self, values};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use laravel_workos::{Error, FakeUser};

async fn boot_error(
    envs: &[(&str, &str)],
    provider: laravel_workos::WorkOSServiceProvider<common::User>,
) -> String {
    configure("sqlite::memory:", 0, provider)
        .with_envs(envs.iter().copied())
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_that_cant_work_stop_the_application_from_booting() {
    let error = boot_error(&[("WORKOS_COOKIE_PASSWORD", "too-short")], provider()).await;
    assert!(error.contains("64 hexadecimal characters"), "{error}");

    let error = boot_error(&[("APP_ENV", "production")], provider()).await;
    assert!(error.contains("set WORKOS_API_KEY"), "{error}");

    // AuthKit would send users back to a path no route answers.
    let error = boot_error(&[("WORKOS_REDIRECT_URL", "authenticate")], provider()).await;
    assert!(error.contains("WORKOS_REDIRECT_URL"), "{error}");

    // Production would answer every delivery with a 500, which WorkOS retries for days.
    let production = [
        ("APP_ENV", "production"),
        ("WORKOS_API_KEY", "workos-api-key"),
        ("WORKOS_CLIENT_ID", "client_production"),
        ("WORKOS_WEBHOOK_SECRET", ""),
    ];
    let error = boot_error(&production, provider()).await;
    assert!(
        error.contains("WORKOS_WEBHOOK_SECRET")
            && error.contains("Webhooks page")
            && error.contains("without_webhooks()"),
        "{error}"
    );

    #[cfg(feature = "organizations")]
    {
        let error = boot_error(&[], provider().group_role("Finance", "billing")).await;
        assert!(
            error.contains("group_role(\"Finance\", \"billing\")"),
            "{error}"
        );
        assert!(error.contains("admin, member"), "{error}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_its_keys_a_sign_in_says_which_to_set() {
    let cluster = cluster(1).await;
    cluster
        .app()
        .get("/login")
        .await
        .assert_server_error()
        .assert_error_where::<Error>(|error| error.to_string().contains("set WORKOS_API_KEY"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_a_webhook_secret_a_delivery_says_where_to_find_one() {
    let cluster = cluster_with_env(1, |_| provider(), &[("WORKOS_WEBHOOK_SECRET", "")]).await;
    cluster
        .app()
        .post("/workos/webhook")
        .header("workos-signature", "t=1, v1=abc")
        .body("{}")
        .await
        .assert_server_error()
        .assert_error_where::<Error>(|error| {
            let message = error.to_string();
            message.contains("Webhooks page") && !message.contains("API Keys page")
        });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_application_without_webhooks_has_no_route_for_them_and_boots_without_their_secret() {
    configure("sqlite::memory:", 0, provider().without_webhooks())
        .with_envs([
            ("APP_ENV", "production"),
            ("WORKOS_API_KEY", "workos-api-key"),
            ("WORKOS_CLIENT_ID", "client_production"),
            ("WORKOS_WEBHOOK_SECRET", ""),
        ])
        .create()
        .boot()
        .await
        .expect("production boots without a webhook secret");

    let cluster = cluster_with(1, |_| provider().without_webhooks()).await;
    let workos = cluster.fake(0).await;
    workos
        .webhook("user.created", FakeUser::new("user_01"))
        .send(cluster.app())
        .await
        .assert_not_found();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admin_portal_link_is_one_line() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    // An admin of `org_01`, as `WorkOSSession` gives a handler one.
    let admin = laravel_workos::WorkOSSession {
        session_id: "session_01".to_owned(),
        user: serde_json::from_value(FakeUser::new("user_01").into()).unwrap(),
        organization_id: Some("org_01".to_owned()),
        role: Some("admin".to_owned()),
        permissions: Vec::new(),
        impersonator: None,
    };
    let url = cluster
        .run(async || {
            laravel_workos::admin_portal(&admin)
                .directory_sync()
                .return_url("/settings")
                .success_url("https://example.com/done")
                .await
                .unwrap()
        })
        .await;
    assert!(
        url.starts_with("https://setup.workos.com/portal/launch?secret="),
        "{url}"
    );
    workos.assert_sent(|request| {
        request.path == "/portal/generate_link"
            && request.body["organization"] == "org_01"
            && request.body["intent"] == "dsync"
            && request.body["return_url"] == "http://localhost/settings"
            && request.body["success_url"] == "https://example.com/done"
    });
    for (link, intent) in [
        (laravel_workos::admin_portal(&admin).sso(), "sso"),
        (
            laravel_workos::admin_portal(&admin).domain_verification(),
            "domain_verification",
        ),
        (
            laravel_workos::admin_portal(&admin).audit_logs(),
            "audit_logs",
        ),
        (
            laravel_workos::admin_portal(&admin).log_streams(),
            "log_streams",
        ),
        (
            laravel_workos::admin_portal(&admin).certificate_renewal(),
            "certificate_renewal",
        ),
    ] {
        cluster.run(async || link.await.unwrap()).await;
        workos.assert_sent(|request| request.body["intent"] == intent);
    }

    // A member of the organization gets no link, and says why.
    let member = laravel_workos::WorkOSSession {
        role: Some("member".to_owned()),
        ..admin
    };
    let error = cluster
        .run(async || {
            laravel_workos::admin_portal(&member)
                .sso()
                .await
                .unwrap_err()
        })
        .await;
    assert!(error.is::<Error>(), "{error}");
    assert!(error.to_string().contains("Only an admin"), "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prune_deletes_old_processed_webhooks_and_unused_sessions_only() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    workos
        .webhook("user.created", FakeUser::new("user_01"))
        .id("event_old")
        .send(cluster.app())
        .await
        .assert_ok();
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").session("session_old"),
        )
        .await;
    cluster
        .run(async || {
            // One waiting to be processed, which is kept however old.
            db::table("workos_webhook_events")
                .insert(values! { id: "event_waiting", event: "user.created", payload: "{}", received_at: laravel::now().timestamp() })
                .await
                .unwrap();
        })
        .await;

    cluster.app().travel(40.days());
    workos
        .webhook("user.created", FakeUser::new("user_02"))
        .id("event_new")
        .send(cluster.app())
        .await
        .assert_ok();
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_02").session("session_new"),
        )
        .await;
    cluster
        .app()
        .command("workos:prune")
        .await
        .assert_successful()
        .assert_error_output_contains("Pruned 1 processed webhooks and 1 unused WorkOS sessions.");

    let (events, sessions): (Vec<String>, Vec<String>) = cluster
        .run(async || {
            (
                db::table("workos_webhook_events")
                    .order_by("id")
                    .pluck("id")
                    .await
                    .unwrap(),
                db::table("workos_sessions").pluck("id").await.unwrap(),
            )
        })
        .await;
    assert_eq!(events, ["event_new", "event_waiting"]);
    assert_eq!(sessions, ["session_new"]);
}

/// A user model whose `password` every create must set, which a WorkOS user can't.
#[laravel::model::model(table = "users")]
#[derive(laravel::auth::Authenticatable)]
pub struct StrictUser {
    pub id: i64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: laravel::hash::PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<laravel::auth::RememberToken>,
    pub workos_id: Option<String>,
}

impl laravel_workos::HasWorkOSId for StrictUser {}

#[cfg(feature = "organizations")]
impl laravel_organization::HasOrganizations for StrictUser {}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_user_model_workos_users_cant_fill_says_what_to_change() {
    use laravel_workos::{HasWorkOSId, Profile};

    let cluster = cluster(1).await;
    let profile = Profile {
        id: Some("user_01".to_owned()),
        email: "dana@example.com".to_owned(),
        email_verified: true,
        first_name: Some("Dana".to_owned()),
        last_name: None,
        avatar: None,
    };
    let error = cluster
        .run(async || {
            StrictUser::create_from_workos(&profile)
                .await
                .unwrap_err()
                .to_string()
        })
        .await;
    assert!(
        error.contains("`StrictUser` needs `password` on every create")
            && error.contains("make the field an `Option`"),
        "{error}"
    );
}
