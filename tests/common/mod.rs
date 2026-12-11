//! The tests' application: a user model with `HasWorkOSId`, a dashboard behind `Authenticate`,
//! a listener that records each webhook it sees, and one that fails its first run for
//! [`FLAKY_EMAIL`]. Several instances share one database the way separate servers do: each
//! `Application` has its own pool, container, sessions and clock, and the database is the only
//! thing they share. Every test gets a database of its own, migrated for real: SQLite in a file,
//! or one on the server `TEST_DATABASE_URL` names, as CI's PostgreSQL and MySQL jobs do, created
//! for the test and dropped afterwards. No test reaches the network: `laravel_workos::fake()`
//! answers for WorkOS.

#![allow(dead_code, reason = "each test file uses some of these")]

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use laravel::auth::{Authenticatable, Authenticate, Authenticated, RememberToken, UserProvider};
use laravel::db::{self, values};
use laravel::event::Event;
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::http::Json;
use laravel::http::Redirect;
use laravel::model::{self, model};
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::Valid;
use laravel_workos::{
    HasWorkOSId, SignIn, UserCreated, WebhookReceived, WorkOSFake, WorkOSServiceProvider,
    WorkOSSession,
};
use serde_json::{Value, json};

laravel::db::migrations!(fn migrations = "tests/migrations");

/// The secret the tests' webhooks are signed with.
pub const WEBHOOK_SECRET: &str = "whsec_test_secret";

/// A `UserCreated` for this address reaches a listener that fails its first run for each event,
/// as one whose mail server is down would; [`flaky_runs`] counts its runs.
pub const FLAKY_EMAIL: &str = "flaky@example.com";
static FLAKY_RUNS: Mutex<BTreeMap<String, u32>> = Mutex::new(BTreeMap::new());

/// How many times the flaky listener ran for the event `id`, on any instance.
pub fn flaky_runs(id: &str) -> u32 {
    FLAKY_RUNS.lock().unwrap().get(id).copied().unwrap_or(0)
}

/// The key every instance seals sessions with, as servers of one application share one.
pub const COOKIE_PASSWORD: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[model]
#[derive(Authenticatable)]
pub struct User {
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

impl HasWorkOSId for User {}

#[cfg(feature = "organizations")]
impl laravel_organization::HasOrganizations for User {}

/// `GET /dashboard`: the signed-in user and their WorkOS session.
pub async fn dashboard(user: Authenticated<User>, workos: WorkOSSession) -> Json<Value> {
    Json(json!({
        "email": user.email,
        "workos_user": workos.user.id,
        "session": workos.session_id,
        "organization": workos.organization_id,
        "role": workos.role,
        "can_create_posts": workos.can("posts:create"),
    }))
}

/// `GET /me`: the signed-in user's WorkOS session, for a JSON client.
pub async fn me(workos: WorkOSSession) -> Json<Value> {
    Json(json!({ "session": workos.session_id }))
}

/// `GET /portal`: an Admin Portal link for the signed-in user's organization.
pub async fn portal(workos: WorkOSSession) -> laravel::Result<String> {
    laravel_workos::admin_portal(&workos).sso().await
}

#[laravel::input]
#[validate(anyone)]
pub struct WorkEmail {
    #[validate(required, email)]
    email: String,
}

/// `POST /sso`: SSO by the work email a form gives, as the README's handler.
pub async fn sso(sign_in: SignIn, form: Valid<WorkEmail>) -> laravel::Result<Redirect> {
    sign_in.email(&form.email).redirect()
}

/// Several instances of one application on one database.
pub struct Cluster {
    pub apps: Vec<Application>,
    database: Database,
}

enum Database {
    File(String),
    /// The server's URL and the database's name.
    Server(String, String),
}

impl Cluster {
    pub fn app(&self) -> &Application {
        &self.apps[0]
    }

    /// Runs `work` on instance `i`, as a request to that server would.
    pub async fn on<T>(&self, i: usize, work: impl AsyncFnOnce() -> T) -> T {
        self.apps[i % self.apps.len()].scope(work).await
    }

    /// The fake WorkOS of instance `i`.
    pub async fn fake(&self, i: usize) -> WorkOSFake {
        self.on(i, async || laravel_workos::fake()).await
    }

    /// Runs `work` on the first instance.
    pub async fn run<T>(&self, work: impl AsyncFnOnce() -> T) -> T {
        self.on(0, work).await
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        match &self.database {
            Database::File(file) => {
                for suffix in ["", "-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{file}{suffix}"));
                }
            }
            // On a runtime of its own, as `Drop` can't await, connected to the server's own
            // database, as a database can't be dropped from inside it.
            Database::Server(server, name) => {
                let (server, name) = (server.clone(), name.clone());
                let dropped = std::thread::spawn(move || {
                    let (maintenance, sql) = if server.starts_with("postgres") {
                        (
                            "postgres",
                            format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"),
                        )
                    } else {
                        ("mysql", format!("DROP DATABASE IF EXISTS `{name}`"))
                    };
                    let app = Application::configure()
                        .for_testing(env!("CARGO_MANIFEST_DIR"))
                        .with_env("DATABASE_URL", format!("{server}/{maintenance}"))
                        .create();
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("a runtime to drop the database");
                    runtime.block_on(app.scope(async || {
                        db::default_connection()?
                            .query(db::AssertSqlSafe(sql))
                            .statement()
                            .await
                    }))
                });
                if let Ok(Err(error)) = dropped.join() {
                    eprintln!("couldn't drop the test database: {error}");
                }
            }
        }
    }
}

static DATABASES: AtomicU64 = AtomicU64::new(0);

/// A new database's URL: a file for SQLite, or a database on `TEST_DATABASE_URL`'s server.
fn new_database() -> (String, Database) {
    let name = format!(
        "workos_{}_{}",
        std::process::id(),
        DATABASES.fetch_add(1, Ordering::Relaxed)
    );
    match std::env::var("TEST_DATABASE_URL") {
        Ok(url) => {
            let (server, _) = url
                .rsplit_once('/')
                .expect("TEST_DATABASE_URL names a database");
            (
                format!("{server}/{name}"),
                Database::Server(server.to_owned(), name),
            )
        }
        Err(_) => {
            let file = std::env::temp_dir().join(format!("{name}.sqlite"));
            let file = file.to_string_lossy().into_owned();
            (
                format!("sqlite://{file}?mode=rwc&journal_mode=wal&busy_timeout=20000"),
                Database::File(file),
            )
        }
    }
}

/// The provider as the tests register it: with `organizations`, directory groups `Admins` and
/// `Engineering` give `admin` and `member`.
pub fn provider() -> WorkOSServiceProvider<User> {
    provider_of::<User>()
}

/// The tests' provider for another user model.
pub fn provider_of<U: HasWorkOSId>() -> WorkOSServiceProvider<U> {
    let provider = WorkOSServiceProvider::<U>::new();
    #[cfg(feature = "organizations")]
    let provider = provider
        .group_role("Admins", "admin")
        .group_role("Engineering", "member");
    provider
}

/// Instance `server`'s configuration, on `url`, with `provider`.
pub fn configure<U: HasWorkOSId>(
    url: &str,
    server: usize,
    provider: WorkOSServiceProvider<U>,
) -> ApplicationBuilder
where
    model::Users<U>: UserProvider,
{
    let provider = std::sync::Mutex::new(Some(provider));
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", url),
            ("DB_MAX_CONNECTIONS", "4"),
            ("CACHE_STORE", "database"),
            ("WORKOS_WEBHOOK_SECRET", WEBHOOK_SECRET),
            ("WORKOS_COOKIE_PASSWORD", COOKIE_PASSWORD),
        ])
        .with_migrations(migrations())
        .with_providers(move |providers| {
            #[cfg(feature = "organizations")]
            providers.add(laravel_organization::OrganizationServiceProvider::<U>::new());
            let provider = provider
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(provider_of::<U>);
            providers.add(provider);
        })
        .with_auth(|auth, _| {
            auth.session::<model::Users<U>>().discover("laravel_workos");
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/dashboard", dashboard).middleware(Authenticate);
                route.get("/me", me);
                route.get("/portal", portal);
                route.post("/sso", sso);
            });
        })
        .with_events(move |events, _| {
            events.listen(move |event: Event<WebhookReceived>| async move {
                db::table("processed_events")
                    .insert(values! {
                        event_id: &event.event.id,
                        event: &event.event.event,
                        server: i64::try_from(server).unwrap_or_default(),
                    })
                    .await?;
                Ok::<_, laravel::Error>(())
            });
            events.listen(|event: Event<UserCreated>| async move {
                if event.user.email != FLAKY_EMAIL {
                    return Ok(());
                }
                let runs = {
                    let mut runs = FLAKY_RUNS.lock().unwrap();
                    let runs = runs.entry(event.event_id.clone()).or_default();
                    *runs += 1;
                    *runs
                };
                if runs == 1 {
                    return Err(laravel::Error::msg(
                        "the flaky listener fails its first run",
                    ));
                }
                Ok(())
            });
        })
}

/// `n` instances on a new, migrated database, with the tests' provider.
pub async fn cluster(n: usize) -> Cluster {
    cluster_with(n, |_| provider()).await
}

/// `n` instances on a new, migrated database, each with the provider `provider(i)` gives, for
/// `User` or another user model.
pub async fn cluster_with<U: HasWorkOSId>(
    n: usize,
    provider: impl Fn(usize) -> WorkOSServiceProvider<U>,
) -> Cluster
where
    model::Users<U>: UserProvider,
{
    cluster_with_env(n, provider, &[]).await
}

/// `n` instances as [`cluster_with`] makes them, with environment variables of their own.
pub async fn cluster_with_env<U: HasWorkOSId>(
    n: usize,
    provider: impl Fn(usize) -> WorkOSServiceProvider<U>,
    env: &[(&str, &str)],
) -> Cluster
where
    model::Users<U>: UserProvider,
{
    let (url, database) = new_database();
    let apps: Vec<Application> = (0..n)
        .map(|i| {
            configure(&url, i, provider(i))
                .with_envs(env.iter().copied())
                .create()
        })
        .collect();
    apps[0]
        .command("migrate:fresh --force")
        .await
        .assert_successful();
    Cluster { apps, database }
}

/// The rows the listener wrote for the event `id`.
pub async fn times_processed(id: &str) -> u64 {
    db::table("processed_events")
        .filter(db::col("event_id").eq(id))
        .count()
        .await
        .expect("the processed events can be counted")
}

/// A WorkOS fixture, as `tests/fixtures/{name}.json` has it.
pub fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("no fixture at {path}"));
    serde_json::from_str(&text).expect("a fixture is JSON")
}

/// A fixture with some fields replaced, as `with(fixture("x"), json!({"id": ..}))`.
pub fn with(mut value: Value, changes: Value) -> Value {
    if let (Some(object), Some(changes)) = (value.as_object_mut(), changes.as_object()) {
        for (key, change) in changes {
            object.insert(key.clone(), change.clone());
        }
    }
    value
}

/// The query of a URL, as a map.
pub fn query_of(url: &str) -> std::collections::HashMap<String, String> {
    url::Url::parse(url)
        .expect("a URL")
        .query_pairs()
        .into_owned()
        .collect()
}
