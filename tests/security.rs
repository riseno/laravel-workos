//! The security review's attacks, each as a test: what an attacker tries, and what stops them.

mod common;

use common::{User, cluster, cluster_with, configure, fixture, provider, provider_of, with};
use laravel::auth::{Authenticatable, RememberToken};
use laravel::db::{self, col};
use laravel::hash::PasswordHash;
use laravel::model::{create, model, update};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_workos::{FakeUser, HasWorkOSId, Profile};
use serde_json::{Value, json};

/// The tests' users, written by the application itself with `create!` and `update!`, for their
/// model events, as the README's override does.
#[model(table = "users")]
#[derive(Authenticatable)]
pub struct EventfulUser {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<Timestamp>,
    #[serde(skip)]
    pub password: Option<PasswordHash>,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub workos_id: Option<String>,
    pub avatar: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl HasWorkOSId for EventfulUser {
    async fn create_from_workos(profile: &Profile) -> laravel::Result<Self> {
        create!(EventfulUser {
            name: profile.name(),
            email: &profile.email,
            avatar: profile.avatar.clone(),
        })
        .await
    }

    async fn update_from_workos(self, profile: &Profile) -> laravel::Result<Self> {
        let mut user = self;
        update!(user {
            name: profile.name(),
            email: &profile.email,
            avatar: profile.avatar.clone(),
        })
        .await?;
        Ok(user)
    }
}

#[cfg(feature = "organizations")]
impl laravel_organization::HasOrganizations for EventfulUser {}

async fn user_with_email(cluster: &common::Cluster, email: &str) -> Option<User> {
    let email = email.to_owned();
    cluster
        .run(async || User::first_where(User::email.eq(email)).await.unwrap())
        .await
}

async fn fresh(cluster: &common::Cluster, user: &User) -> User {
    let id = user.id;
    cluster
        .run(async || User::query().find(id).await.unwrap().unwrap())
        .await
}

/// The local user the directory user `id` is linked to.
async fn linked_to(cluster: &common::Cluster, id: &str) -> Option<i64> {
    let id = id.to_owned();
    cluster
        .run(async || {
            db::table("workos_directory_users")
                .filter(col("id").eq(id))
                .value::<Option<i64>>("user_id")
                .await
                .unwrap()
                .flatten()
        })
        .await
}

/// A directory user of `organization`'s directory, active, as `dsync.user.created` sends one.
fn directory_user(id: &str, organization: &str, email: &str) -> Value {
    with(
        fixture("dsync.user.created")["data"].clone(),
        json!({ "id": id, "organization_id": organization, "email": email }),
    )
}

/// An account someone registered here with `email`, verified or not.
async fn account(cluster: &common::Cluster, email: &str, verified: bool) -> User {
    let email = email.to_owned();
    cluster
        .run(async || {
            create!(User {
                name: "Account",
                email: email,
                email_verified_at: verified.then(|| laravel::now().timestamp()),
            })
            .await
            .unwrap()
        })
        .await
}

// Login CSRF: a link to `/login?organization=org_evil` would send a guest straight to the IdP of
// an organization the attacker runs, which can sign anyone in as the attacker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_cant_choose_the_sso_a_guest_signs_in_through() {
    let cluster = cluster(1).await;
    let _workos = cluster.fake(0).await;
    for hint in [
        "organization=org_evil",
        "connection=conn_evil",
        "domain=evil.example",
        "email=mallory%40evil.example",
    ] {
        let response = cluster.app().get(format!("/login?{hint}")).await;
        let query = common::query_of(response.header("location").expect("a redirect"));
        assert_eq!(query["provider"], "authkit", "{hint}");
        for chosen in [
            "organization_id",
            "connection_id",
            "domain_hint",
            "login_hint",
        ] {
            assert!(!query.contains_key(chosen), "?{hint} chose {chosen}");
        }
    }
}

// Pre-account takeover: Mallory registers dana@example.com with a password and never verifies
// it. When Dana signs in through WorkOS, she mustn't get the account Mallory can sign in to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workos_sign_in_doesnt_take_an_account_whose_email_nobody_verified() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    let mallorys = account(&cluster, "dana@example.com", false).await;

    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_dana").email("dana@example.com"),
        )
        .await
        .assert_forbidden()
        // A `403`'s page shows the message, which a `409`'s doesn't.
        .assert_see("verify the email address on that account")
        .assert_guest();
    let untouched = fresh(&cluster, &mallorys).await;
    assert_eq!(
        (untouched.workos_id, untouched.email_verified_at),
        (None, None)
    );
}

// An application that writes its users itself, to dispatch model events, can't be made to link an
// account by an address nobody verified: the package chooses the account, the application only
// writes it, and the package keeps the link and the verification right whatever it writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn users_the_application_writes_itself_are_linked_only_as_the_package_decides() {
    let cluster = cluster_with(1, |_| provider_of::<EventfulUser>()).await;
    let workos = cluster.fake(0).await;
    let mallorys = account(&cluster, "dana@example.com", false).await;
    let taylors = account(&cluster, "taylor@example.com", true).await;

    // Mallory registered Dana's address and never verified it.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_dana").email("dana@example.com"),
        )
        .await
        .assert_forbidden()
        .assert_guest();
    // WorkOS hasn't verified this address, which Taylor's account has.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_mallory").unverified_email("taylor@example.com"),
        )
        .await
        .assert_forbidden()
        .assert_guest();
    assert_eq!(fresh(&cluster, &mallorys).await.workos_id, None);
    assert_eq!(fresh(&cluster, &taylors).await.workos_id, None);

    // A new user is linked, and their address verified, though the application wrote neither.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_new").email("new@example.com"),
        )
        .await
        .assert_redirect_to("/");
    let new = user_with_email(&cluster, "new@example.com").await.unwrap();
    assert_eq!(new.workos_id.as_deref(), Some("user_new"));
    assert!(new.email_verified_at.is_some());

    // Their address changes to one WorkOS hasn't verified: it isn't verified here.
    workos
        .webhook(
            "user.updated",
            FakeUser::new("user_new").unverified_email("new@unverified.example"),
        )
        .send(cluster.app())
        .await
        .assert_ok();
    let changed = fresh(&cluster, &new).await;
    assert_eq!(
        (
            changed.email.as_str(),
            changed.email_verified_at,
            changed.workos_id.as_deref()
        ),
        ("new@unverified.example", None, Some("user_new"))
    );
}

// The same through Directory Sync: on a verified domain, the directory may link an account, but
// not one whose own address nobody verified.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_directory_doesnt_take_an_account_whose_email_nobody_verified() {
    let cluster = cluster(1).await;
    let workos = cluster
        .fake(0)
        .await
        .verified_domain("org_acme", "acme.example");
    let mallorys = account(&cluster, "dana@acme.example", false).await;

    workos
        .webhook(
            "dsync.user.created",
            directory_user("directory_user_dana", "org_acme", "dana@acme.example"),
        )
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(linked_to(&cluster, "directory_user_dana").await, None);
    assert_eq!(fresh(&cluster, &mallorys).await.name, "Account");
}

// Org Evil's directory lists ceo@bigcorp.example, an address outside Evil's verified domains that
// nobody here has yet. If that made an account, the CEO's own sign-up would land in it: a member of
// Evil's organization, renamed and deletable by Evil's directory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_directory_makes_no_account_outside_its_organizations_verified_domains() {
    let cluster = cluster_with(1, |_| provider().delete_deprovisioned_users()).await;
    let workos = cluster
        .fake(0)
        .await
        .verified_domain("org_evil", "evil.example");

    for (id, email) in [
        ("directory_user_ceo", "ceo@bigcorp.example"),
        ("directory_user_eve", "eve@evil.example"),
    ] {
        workos
            .webhook("dsync.user.created", directory_user(id, "org_evil", email))
            .send(cluster.app())
            .await
            .assert_ok();
    }
    assert!(
        user_with_email(&cluster, "ceo@bigcorp.example")
            .await
            .is_none()
    );
    assert!(
        user_with_email(&cluster, "eve@evil.example")
            .await
            .is_some(),
        "an address on Evil's verified domain is Evil's to provision"
    );

    // The CEO signs up herself: her account is her own, in no organization of Evil's.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_ceo").email("ceo@bigcorp.example"),
        )
        .await
        .assert_redirect_to("/");
    let ceo = user_with_email(&cluster, "ceo@bigcorp.example")
        .await
        .expect("the CEO signed up");
    #[cfg(feature = "organizations")]
    {
        use laravel_organization::HasOrganizations;
        let organizations = cluster
            .run(async || ceo.organizations().await.unwrap())
            .await;
        assert!(
            organizations.is_empty(),
            "the CEO isn't in Evil's organization"
        );
    }

    // Evil's directory deprovisions the person it listed: the CEO's account stays.
    let deleted = with(
        directory_user("directory_user_ceo", "org_evil", "ceo@bigcorp.example"),
        json!({ "state": "inactive", "updated_at": "2030-01-01T00:00:00.000Z", "previous_attributes": {} }),
    );
    workos
        .webhook("dsync.user.updated", deleted)
        .send(cluster.app())
        .await
        .assert_ok();
    assert!(
        cluster
            .run(async || User::query().find(ceo.id).await.unwrap())
            .await
            .is_some()
    );
}

// Evil's directory gives an account it made ceo@bigcorp.example, outside Evil's verified domains.
// With that address, the account would block the CEO's own sign-up, and in an application with
// password resets, the CEO could reset into it, a member of Evil's organization. The update goes
// through the link, but the account keeps its address.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_directory_cant_move_an_account_it_linked_outside_its_verified_domains() {
    let cluster = cluster(1).await;
    let workos = cluster
        .fake(0)
        .await
        .verified_domain("org_evil", "evil.example");
    workos
        .webhook(
            "dsync.user.created",
            directory_user("directory_user_eve", "org_evil", "eve@evil.example"),
        )
        .send(cluster.app())
        .await
        .assert_ok();
    let eve = user_with_email(&cluster, "eve@evil.example").await.unwrap();

    let moved = with(
        directory_user("directory_user_eve", "org_evil", "ceo@bigcorp.example"),
        json!({ "first_name": "Chief", "last_name": "Executive", "updated_at": "2030-01-01T00:00:00.000Z" }),
    );
    workos
        .webhook("dsync.user.updated", moved)
        .send(cluster.app())
        .await
        .assert_ok();
    let kept = fresh(&cluster, &eve).await;
    assert_eq!(
        (kept.email.as_str(), kept.name.as_str()),
        ("eve@evil.example", "Chief Executive"),
        "the rest of the update applies"
    );
    assert!(kept.email_verified_at.is_some());

    // The CEO signs up herself, into an account of her own.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_ceo").email("ceo@bigcorp.example"),
        )
        .await
        .assert_redirect_to("/");
    let ceo = user_with_email(&cluster, "ceo@bigcorp.example")
        .await
        .expect("the CEO signed up");
    assert_ne!(ceo.id, eve.id);
}

// A directory may delete the users it made, but deleting one who owns another organization would
// make laravel-organization trash it, so a directory would reach another organization's data.
#[cfg(feature = "organizations")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_a_deprovisioned_user_never_reaches_another_organization() {
    use laravel_workos::WorkOSOrganization;

    let cluster = cluster_with(1, |_| provider().delete_deprovisioned_users()).await;
    let workos = cluster
        .fake(0)
        .await
        .verified_domain("org_acme", "acme.example");
    workos
        .webhook(
            "dsync.user.created",
            directory_user("directory_user_dana", "org_acme", "dana@acme.example"),
        )
        .send(cluster.app())
        .await
        .assert_ok();
    // Dana, whom Acme's directory made, signs in to a side project's organization, and owns it.
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_dana")
                .email("dana@acme.example")
                .organization("org_side", "admin"),
        )
        .await
        .assert_redirect_to("/");
    let dana = user_with_email(&cluster, "dana@acme.example")
        .await
        .unwrap();

    let suspended = with(
        directory_user("directory_user_dana", "org_acme", "dana@acme.example"),
        json!({ "state": "suspended", "updated_at": "2030-01-01T00:00:00.000Z", "previous_attributes": {} }),
    );
    workos
        .webhook("dsync.user.updated", suspended)
        .send(cluster.app())
        .await
        .assert_ok();

    let (kept, organizations) = cluster
        .run(async || {
            use laravel_organization::HasOrganizations;
            let organizations: Vec<Option<String>> = {
                let mut ids = Vec::new();
                for organization in dana.organizations().await.unwrap() {
                    ids.push(organization.workos_id().await.unwrap());
                }
                ids
            };
            (
                User::query().find(dana.id).await.unwrap().is_some(),
                organizations,
            )
        })
        .await;
    assert_eq!(
        (kept, organizations),
        (true, vec![Some("org_side".to_owned())]),
        "Dana leaves Acme, and keeps her account and her own organization"
    );
}

// `laravel_workos::fake()` signs its own tokens and knows a public webhook secret, so it must never
// run in production, where a forgotten call would let anyone post webhooks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_fake_refuses_to_run_in_production() {
    let file =
        std::env::temp_dir().join(format!("workos_production_{}.sqlite", std::process::id()));
    let url = format!("sqlite://{}?mode=rwc", file.display());
    let app = configure(&url, 0, provider())
        .with_envs([
            ("APP_ENV", "production"),
            ("WORKOS_API_KEY", "workos-api-key"),
            ("WORKOS_CLIENT_ID", "client_production"),
            ("WORKOS_WEBHOOK_SECRET", "whsec_production"),
        ])
        .create();
    app.command("migrate:fresh --force")
        .await
        .assert_successful();
    let faked = app
        .scope(async || std::panic::catch_unwind(laravel_workos::fake))
        .await;
    let outcome = match faked {
        Err(_) => None,
        Ok(workos) => Some(
            workos
                .webhook("user.created", FakeUser::new("user_01"))
                .send(&app)
                .await
                .status(),
        ),
    };
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", file.display()));
    }
    assert_eq!(
        outcome, None,
        "fake() ran in production, and a webhook it signed got that answer"
    );
}

// WorkOS says a user's address changed to one it hasn't verified: the account mustn't keep the old
// address's verification, which `verified` routes and laravel-organization's auto-join trust.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_address_changed_to_an_unverified_one_isnt_verified_here() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01").email("dana@example.com"),
        )
        .await
        .assert_redirect_to("/");
    workos
        .webhook(
            "user.updated",
            FakeUser::new("user_01").unverified_email("dana@unverified.example"),
        )
        .send(cluster.app())
        .await
        .assert_ok();
    let dana = user_with_email(&cluster, "dana@unverified.example")
        .await
        .expect("the address is WorkOS's");
    assert!(dana.email_verified_at.is_none());
}

// WorkOS doesn't deliver events in order: an old `user.updated`, late or retried, mustn't put back
// an address or a name the user has since changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_user_update_with_older_data_changes_nothing() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;
    workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_01")
                .email("dana@new.example")
                .name("Dana Katherine Scully"),
        )
        .await
        .assert_redirect_to("/");
    let mut stale: Value = FakeUser::new("user_01")
        .email("dana@old.example")
        .name("Dana Scully")
        .into();
    stale["updated_at"] = json!("2020-01-01T00:00:00.000Z");
    workos
        .webhook("user.updated", stale)
        .send(cluster.app())
        .await
        .assert_ok();
    let dana = user_with_email(&cluster, "dana@new.example")
        .await
        .expect("the newer address stays");
    assert_eq!(dana.name, "Dana Katherine Scully");

    // A newer one still applies.
    workos
        .webhook(
            "user.updated",
            FakeUser::new("user_01")
                .email("dana@new.example")
                .name("Dana K. Scully"),
        )
        .send(cluster.app())
        .await
        .assert_ok();
    assert_eq!(fresh(&cluster, &dana).await.name, "Dana K. Scully");
}

// MySQL's default collation ignores accents, so `email = 'victim@bigcörp.example'` finds
// victim@bigcorp.example. Mallory, who owns the mailbox at bigcörp.example, mustn't get the
// victim's account, through AuthKit or through a directory of an organization that verified it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_address_that_differs_by_an_accent_is_someone_else() {
    let cluster = cluster(1).await;
    let workos = cluster
        .fake(0)
        .await
        .verified_domain("org_evil", "bigcörp.example");
    let victim = account(&cluster, "victim@bigcorp.example", true).await;

    let response = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_mallory").email("victim@bigcörp.example"),
        )
        .await;
    assert!(
        fresh(&cluster, &victim).await.workos_id.is_none(),
        "the sign-in answered {} and linked the victim's account",
        response.status()
    );

    workos
        .webhook(
            "dsync.user.created",
            directory_user(
                "directory_user_mallory",
                "org_evil",
                "victim@bigcörp.example",
            ),
        )
        .send(cluster.app())
        .await;
    assert_ne!(
        linked_to(&cluster, "directory_user_mallory").await,
        Some(victim.id),
        "the directory linked the victim's account"
    );
}

// The Admin Portal sets up an organization's SSO and domains, so a link is its admins' only: a
// member who had one could point the organization's SSO at an IdP of theirs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_an_admin_of_the_sessions_organization_gets_an_admin_portal_link() {
    let cluster = cluster(1).await;
    let workos = cluster.fake(0).await;

    cluster
        .app()
        .get("/portal")
        .await
        .assert_redirect_to("/login");
    let member = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_member").organization("org_01", "member"),
        )
        .await;
    cluster
        .app()
        .get("/portal")
        .with_cookies_from(&member)
        .await
        .assert_forbidden();
    let outside = workos
        .sign_in(cluster.app(), FakeUser::new("user_outside"))
        .await;
    cluster
        .app()
        .get("/portal")
        .with_cookies_from(&outside)
        .await
        .assert_forbidden();
    workos.assert_not_sent(|request| request.path == "/portal/generate_link");

    let admin = workos
        .sign_in(
            cluster.app(),
            FakeUser::new("user_admin").organization("org_02", "admin"),
        )
        .await;
    cluster
        .app()
        .get("/portal")
        .with_cookies_from(&admin)
        .await
        .assert_ok();
    workos.assert_sent(|request| {
        request.path == "/portal/generate_link" && request.body["organization"] == "org_02"
    });
}
