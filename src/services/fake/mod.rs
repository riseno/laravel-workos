use std::collections::{HashMap, HashSet};
use std::future::IntoFuture;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use laravel::Application;
use laravel::container::Inject;
use laravel::http::{HeaderMap, HeaderValue, StatusCode, header};
use laravel::testing::{MakesHttpRequests, TestResponse};
use laravel::time::ExactDuration;
use laravel_core::clock::system_now;
use serde_json::{Value, json};
use workos::transport::{HttpRequest, HttpResponse, HttpTransport, TransportError};

pub use self::payloads::{
    FakeDirectory, FakeDirectoryUser, FakeGroup, FakeMembership, FakeOrganization, FakeSession,
};
use super::WorkOS;

mod payloads;

/// The client ID the fake uses while `WORKOS_CLIENT_ID` is unset.
pub(crate) const CLIENT_ID: &str = "client_laravel_workos_fake";
/// The webhook secret the fake signs with while `WORKOS_WEBHOOK_SECRET` is unset.
pub(crate) const WEBHOOK_SECRET: &str = "whsec_laravel_workos_fake";
/// Where the fake client sends requests: a host that doesn't exist, so a request can't leave the
/// process even if the fake were bypassed.
const BASE_URL: &str = "https://api.workos.invalid";
/// How long the fake's access tokens last, as AuthKit's do by default.
const ACCESS_TOKEN_SECONDS: u64 = 300;

/// Makes the application's WorkOS answer from memory until the returned handle is dropped, as
/// `mail::fake()` does for mail: sign-ins, refreshes, revocations, organizations and Admin Portal
/// links, with access tokens signed by a key of the fake's own and checked against its JWKS, as
/// WorkOS's are. Nothing reaches the network.
///
/// ```no_run
/// use laravel::testing::prelude::*;
/// use laravel_workos::FakeUser;
///
/// #[laravel::test]
/// async fn the_dashboard_greets_a_workos_user(app: Application) {
///     let workos = laravel_workos::fake();
///
///     let response = workos.sign_in(&app, FakeUser::new("user_01").email("dana@example.com")).await;
///
///     app.get("/dashboard").with_cookies_from(&response).await.assert_ok();
/// }
/// ```
///
/// # Panics
///
/// Outside an application that registers the [`WorkOSServiceProvider`](crate::WorkOSServiceProvider),
/// as a `#[laravel::test]` with the provider is, and with `APP_ENV=production`: the fake signs
/// tokens with a key of its own and webhooks with a secret anyone can read here.
#[must_use = "keep the fake while the test runs, as in `let workos = laravel_workos::fake();`"]
pub fn fake() -> WorkOSFake {
    assert!(
        !laravel::config().app.env.is_production(),
        "laravel_workos::fake() is for tests, and this application runs with APP_ENV=production"
    );
    let workos = laravel_core::container::built::<WorkOS>("laravel_workos::fake()");
    let state = Arc::new(FakeState::new(workos.client_id()));
    workos.fake_with(Arc::clone(&state));
    WorkOSFake { state, workos }
}

/// What [`fake()`] keeps in the application's [`WorkOS`].
pub(crate) struct FakeState {
    pub(crate) client: workos::Client,
    store: Arc<Store>,
}

impl FakeState {
    fn new(client_id: String) -> Self {
        let key = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)
            .expect("the system's random generator makes a P-256 key");
        let store = Arc::new(Store {
            key,
            kid: format!("fake_{}", random_hex(8)),
            client_id: client_id.clone(),
            codes: Mutex::default(),
            grants: Mutex::default(),
            revoked: Mutex::default(),
            all_revoked: AtomicBool::new(false),
            outage: AtomicBool::new(false),
            organizations: Mutex::default(),
            domains: Mutex::default(),
            memberships: Mutex::default(),
            requests: Mutex::default(),
            next: AtomicU64::new(1),
        });
        let client = workos::Client::builder()
            .api_key("sk_test_laravel_workos_fake")
            .client_id(client_id)
            .base_url(BASE_URL)
            .max_retries(0)
            .transport(Arc::new(FakeTransport(Arc::clone(&store))))
            .build();
        Self { client, store }
    }
}

/// The handle [`fake()`] returns: it signs users in, sends webhooks, and asserts on what the
/// application asked WorkOS. Dropping it makes WorkOS real again.
pub struct WorkOSFake {
    state: Arc<FakeState>,
    workos: Inject<WorkOS>,
}

impl WorkOSFake {
    /// Names an organization, as WorkOS has it, for the application's `get_organization` calls,
    /// such as the one that creates a laravel-organization `Organization` for it. One the fake
    /// hasn't been told about is named after its id.
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake().organization("org_01", "Acme");
    /// ```
    pub fn organization(self, id: &str, name: &str) -> Self {
        lock(&self.state.store.organizations).insert(id.to_owned(), name.to_owned());
        self
    }

    /// Gives the organization `id` a verified domain, as its IT admin verifying it in the Admin
    /// Portal would. Directory Sync links a directory's user to an existing account only on one.
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake().organization("org_01", "Acme").verified_domain("org_01", "acme.com");
    /// ```
    pub fn verified_domain(self, id: &str, domain: &str) -> Self {
        lock(&self.state.store.domains).push((id.to_owned(), domain.to_owned()));
        self
    }

    /// Signs `user` in as a browser would: opens `/login`, then follows AuthKit back to the
    /// callback with a code for `user`. Pass the response to `with_cookies_from` to make later
    /// requests as them. The fake keeps `user` as WorkOS has them: their organization's role is
    /// what refreshes carry until a membership webhook sent through the fake changes it.
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// # use laravel::testing::prelude::*;
    /// use laravel_workos::FakeUser;
    ///
    /// let workos = laravel_workos::fake();
    /// let response = workos
    ///     .sign_in(&app, FakeUser::new("user_01").email("dana@example.com").organization("org_01", "admin"))
    ///     .await;
    /// response.assert_redirect_to("/");
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// When `/login` doesn't redirect to AuthKit, as when the provider's routes aren't registered.
    pub fn sign_in<'a>(&'a self, app: &'a Application, user: FakeUser) -> FakeSignIn<'a> {
        FakeSignIn {
            fake: self,
            app,
            user,
            browser: None,
        }
    }

    /// A webhook delivery of `event`, with `data` as the event's object: a [`FakeUser`] for the
    /// `user.*` events, a [`FakeMembership`], [`FakeDirectoryUser`], [`FakeGroup`],
    /// [`FakeDirectory`], [`FakeOrganization`] or [`FakeSession`] for the others, or any JSON.
    /// Await `send` to post it, signed, to the application's `/workos/webhook`.
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// # use laravel::testing::prelude::*;
    /// use laravel_workos::FakeUser;
    ///
    /// let workos = laravel_workos::fake();
    /// workos
    ///     .webhook("user.updated", FakeUser::new("user_01").email("dana@new.example"))
    ///     .send(&app)
    ///     .await
    ///     .assert_ok();
    /// # }
    /// ```
    pub fn webhook(&self, event: &str, data: impl Into<Value>) -> FakeWebhook {
        let mut data = data.into();
        // WorkOS sends a revoked session as ended.
        if event == "session.revoked" && data["status"] == "active" {
            data["status"] = json!("revoked");
            data["ended_at"] = data["updated_at"].clone();
        }
        FakeWebhook {
            id: format!("event_fake_{}", self.state.store.next()),
            event: event.to_owned(),
            data,
            secret: self
                .workos
                .webhook_secret()
                .unwrap_or_else(|_| WEBHOOK_SECRET.to_owned()),
            age: Duration::ZERO,
            store: Arc::clone(&self.state.store),
        }
    }

    /// Ends every session at WorkOS, as signing out elsewhere or an administrator would: the next
    /// refresh fails, and the application signs the user out.
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake();
    /// workos.revoke_sessions();
    /// ```
    pub fn revoke_sessions(&self) {
        self.state.store.all_revoked.store(true, Ordering::SeqCst);
    }

    /// Makes WorkOS unreachable, as in an outage: every request gets a `503`, until
    /// [`recover`](Self::recover). Sessions hold, and a refresh fails without signing anyone out.
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake();
    /// workos.outage();
    /// ```
    pub fn outage(&self) {
        self.state.store.outage.store(true, Ordering::SeqCst);
    }

    /// Ends an [`outage`](Self::outage).
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake();
    /// workos.outage();
    /// workos.recover();
    /// ```
    pub fn recover(&self) {
        self.state.store.outage.store(false, Ordering::SeqCst);
    }

    /// Every request the application sent WorkOS, oldest first.
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake();
    /// assert!(workos.sent().is_empty());
    /// ```
    #[must_use]
    pub fn sent(&self) -> Vec<FakeRequest> {
        lock(&self.state.store.requests).clone()
    }

    /// Panics unless the application sent WorkOS a request that `matches`.
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake();
    /// // ...
    /// workos.assert_sent(|request| request.path == "/portal/generate_link");
    /// ```
    ///
    /// # Panics
    ///
    /// When no request matches, listing those that were sent.
    pub fn assert_sent(&self, matches: impl Fn(&FakeRequest) -> bool) {
        let sent = self.sent();
        assert!(
            sent.iter().any(matches),
            "no request to WorkOS matched; the application sent: {:#?}",
            sent.iter().map(FakeRequest::line).collect::<Vec<_>>()
        );
    }

    /// Panics if the application sent WorkOS a request that `matches`.
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake();
    /// workos.assert_not_sent(|request| request.path.starts_with("/organizations"));
    /// ```
    ///
    /// # Panics
    ///
    /// When a request matches.
    pub fn assert_not_sent(&self, matches: impl Fn(&FakeRequest) -> bool) {
        if let Some(request) = self.sent().iter().find(|request| matches(request)) {
            panic!("the application sent WorkOS {}", request.line());
        }
    }

    /// Panics unless the application revoked a WorkOS session, as signing out does.
    ///
    /// ```no_run
    /// let workos = laravel_workos::fake();
    /// // ... POST /logout
    /// workos.assert_session_revoked();
    /// ```
    ///
    /// # Panics
    ///
    /// When no session was revoked.
    pub fn assert_session_revoked(&self) {
        self.assert_sent(|request| request.path == "/user_management/sessions/revoke");
    }
}

/// A sign-in from [`WorkOSFake::sign_in`]: await it for the callback's response.
#[must_use = "await the sign-in, as in `workos.sign_in(&app, user).await`"]
pub struct FakeSignIn<'a> {
    fake: &'a WorkOSFake,
    app: &'a Application,
    user: FakeUser,
    browser: Option<&'a TestResponse>,
}

impl<'a> FakeSignIn<'a> {
    /// Signs in from the browser that got `response`, as a guest whom a page sent to `/login`:
    /// its session comes along, so the sign-in lands on the page the guest wanted.
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// # use laravel::testing::prelude::*;
    /// use laravel_workos::FakeUser;
    ///
    /// let workos = laravel_workos::fake();
    /// let guest = app.get("/settings").await;
    /// workos
    ///     .sign_in(&app, FakeUser::new("user_01"))
    ///     .with_cookies_from(&guest)
    ///     .await
    ///     .assert_redirect_to("/settings");
    /// # }
    /// ```
    pub fn with_cookies_from(mut self, response: &'a TestResponse) -> Self {
        self.browser = Some(response);
        self
    }

    async fn run(self) -> TestResponse {
        let mut login = self.app.get("/login");
        if let Some(browser) = self.browser {
            login = login.with_cookies_from(browser);
        }
        let login = login.await;
        let location = login.header("location").unwrap_or_else(|| {
            panic!(
                "`/login` didn't redirect to AuthKit: it answered {}",
                login.status()
            )
        });
        let authorize = url::Url::parse(location).unwrap_or_else(|_| {
            panic!("`/login` redirected to `{location}`, which isn't AuthKit's URL")
        });
        let query: HashMap<String, String> = authorize.query_pairs().into_owned().collect();
        let callback =
            url::Url::parse(&query["redirect_uri"]).expect("AuthKit's redirect_uri is a URL");
        let store = &self.fake.state.store;
        if let Some((organization, role)) = &self.user.organization {
            lock(&store.memberships).insert(
                (self.user.id.clone(), organization.clone()),
                Some(role.clone()),
            );
        }
        let code = store.issue_code(self.user, query.get("code_challenge").cloned());
        let path = format!("{}?code={code}&state={}", callback.path(), query["state"]);
        let mut request = self.app.get(path);
        if let Some(browser) = self.browser {
            request = request.with_cookies_from(browser);
        }
        request.with_cookies_from(&login).await
    }
}

impl<'a> IntoFuture for FakeSignIn<'a> {
    type Output = TestResponse;
    type IntoFuture = Pin<Box<dyn Future<Output = TestResponse> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

impl Drop for WorkOSFake {
    fn drop(&mut self) {
        self.workos.unfake(&self.state);
    }
}

/// A user for [`WorkOSFake::sign_in`] and the `user.*` webhooks, as WorkOS describes one. Their
/// email is `{id}@example.com` and verified unless set.
///
/// ```
/// use laravel_workos::FakeUser;
///
/// let dana = FakeUser::new("user_01")
///     .email("dana@example.com")
///     .name("Dana Scully")
///     .organization("org_01", "admin")
///     .permissions(["posts:create"]);
/// let json: serde_json::Value = dana.into();
/// assert_eq!(json["first_name"], "Dana");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeUser {
    id: String,
    email: String,
    email_verified: bool,
    first_name: Option<String>,
    last_name: Option<String>,
    avatar: Option<String>,
    organization: Option<(String, String)>,
    permissions: Vec<String>,
    session: Option<String>,
}

impl FakeUser {
    /// A user with WorkOS's id `id`, such as `user_01`.
    ///
    /// ```
    /// let user = laravel_workos::FakeUser::new("user_01");
    /// ```
    #[must_use]
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            email: format!("{id}@example.com"),
            email_verified: true,
            first_name: None,
            last_name: None,
            avatar: None,
            organization: None,
            permissions: Vec::new(),
            session: None,
        }
    }

    /// Their verified email address.
    ///
    /// ```
    /// let user = laravel_workos::FakeUser::new("user_01").email("dana@example.com");
    /// ```
    #[must_use]
    pub fn email(mut self, email: &str) -> Self {
        email.clone_into(&mut self.email);
        self.email_verified = true;
        self
    }

    /// An email address WorkOS hasn't verified.
    ///
    /// ```
    /// let user = laravel_workos::FakeUser::new("user_01").unverified_email("dana@example.com");
    /// ```
    #[must_use]
    pub fn unverified_email(mut self, email: &str) -> Self {
        email.clone_into(&mut self.email);
        self.email_verified = false;
        self
    }

    /// Their name: the first word is the first name, the rest the last name.
    ///
    /// ```
    /// let user = laravel_workos::FakeUser::new("user_01").name("Dana Scully");
    /// ```
    #[must_use]
    pub fn name(mut self, name: &str) -> Self {
        let (first, last) = name.split_once(' ').unwrap_or((name, ""));
        self.first_name = Some(first.to_owned());
        self.last_name = (!last.is_empty()).then(|| last.to_owned());
        self
    }

    /// Their profile picture's URL.
    ///
    /// ```
    /// let user = laravel_workos::FakeUser::new("user_01").avatar("https://example.com/dana.png");
    /// ```
    #[must_use]
    pub fn avatar(mut self, url: &str) -> Self {
        self.avatar = Some(url.to_owned());
        self
    }

    /// Signs them in to a WorkOS organization, with a role slug there, as AuthKit does for a
    /// member of one.
    ///
    /// ```
    /// let user = laravel_workos::FakeUser::new("user_01").organization("org_01", "admin");
    /// ```
    #[must_use]
    pub fn organization(mut self, id: &str, role: &str) -> Self {
        self.organization = Some((id.to_owned(), role.to_owned()));
        self
    }

    /// The permissions their access token carries.
    ///
    /// ```
    /// let user = laravel_workos::FakeUser::new("user_01").permissions(["posts:create"]);
    /// ```
    #[must_use]
    pub fn permissions<S: Into<String>>(
        mut self,
        permissions: impl IntoIterator<Item = S>,
    ) -> Self {
        self.permissions = permissions.into_iter().map(Into::into).collect();
        self
    }

    /// The WorkOS session id their sign-in gets, instead of a new one.
    ///
    /// ```
    /// let user = laravel_workos::FakeUser::new("user_01").session("session_01");
    /// ```
    #[must_use]
    pub fn session(mut self, id: &str) -> Self {
        self.session = Some(id.to_owned());
        self
    }
}

/// The user as WorkOS's API and webhooks send one.
impl From<FakeUser> for Value {
    fn from(user: FakeUser) -> Self {
        user_json(&user)
    }
}

fn user_json(user: &FakeUser) -> Value {
    json!({
        "object": "user",
        "id": user.id,
        "email": user.email,
        "email_verified": user.email_verified,
        "first_name": user.first_name,
        "last_name": user.last_name,
        "profile_picture_url": user.avatar,
        "created_at": "2026-01-01T00:00:00.000Z",
        "updated_at": iso(system_now()),
    })
}

/// A webhook delivery from [`WorkOSFake::webhook`], signed when it's sent, with the
/// application's `WORKOS_WEBHOOK_SECRET`, or the fake's own while it's unset.
///
/// ```no_run
/// # async fn example(app: laravel::Application) {
/// # use laravel::testing::prelude::*;
/// use laravel_workos::FakeSession;
///
/// let workos = laravel_workos::fake();
/// let delivery = workos.webhook("session.revoked", FakeSession::new("session_01", "user_01")).id("event_01");
/// delivery.clone().send(&app).await.assert_ok();   // WorkOS retries: the same event, again
/// delivery.send(&app).await.assert_ok();
/// # }
/// ```
#[derive(Clone)]
pub struct FakeWebhook {
    id: String,
    event: String,
    data: Value,
    secret: String,
    /// How long before it's sent the delivery is signed.
    age: Duration,
    store: Arc<Store>,
}

impl std::fmt::Debug for FakeWebhook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FakeWebhook")
            .field("id", &self.id)
            .field("event", &self.event)
            .field("data", &self.data)
            .field("age", &self.age)
            .finish_non_exhaustive()
    }
}

impl FakeWebhook {
    /// The event's id, as WorkOS's `event_...`, so a test can deliver one event twice.
    ///
    /// ```no_run
    /// let delivery = laravel_workos::fake().webhook("user.created", laravel_workos::FakeUser::new("user_01")).id("event_01");
    /// ```
    #[must_use]
    pub fn id(mut self, id: &str) -> Self {
        id.clone_into(&mut self.id);
        self
    }

    /// Signs the delivery `age` before it's sent, by the application's clock, as a delivery
    /// someone kept and sent again later would be: older than `WORKOS_WEBHOOK_TOLERANCE`, it's
    /// refused with [`Error::StaleSignature`](crate::Error::StaleSignature).
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// # use laravel::testing::prelude::*;
    /// use laravel::time::ToSpan;
    /// use laravel_workos::FakeUser;
    ///
    /// laravel_workos::fake()
    ///     .webhook("user.created", FakeUser::new("user_01"))
    ///     .signed_ago(10.minutes())
    ///     .send(&app)
    ///     .await
    ///     .assert_bad_request();
    /// # }
    /// ```
    pub fn signed_ago(mut self, age: impl Into<ExactDuration>) -> Self {
        self.age = *age.into();
        self
    }

    /// Signs the delivery with `secret` instead of the application's, as someone who doesn't
    /// know it would: it's refused with [`Error::InvalidSignature`](crate::Error::InvalidSignature).
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// # use laravel::testing::prelude::*;
    /// laravel_workos::fake()
    ///     .webhook("user.created", laravel_workos::FakeUser::new("user_01"))
    ///     .signed_with("whsec_someone_else")
    ///     .send(&app)
    ///     .await
    ///     .assert_bad_request();
    /// # }
    /// ```
    pub fn signed_with(mut self, secret: &str) -> Self {
        secret.clone_into(&mut self.secret);
        self
    }

    /// The delivery's body: the event envelope WorkOS posts.
    ///
    /// ```no_run
    /// let body = laravel_workos::fake().webhook("user.created", laravel_workos::FakeUser::new("user_01")).body();
    /// ```
    #[must_use]
    pub fn body(&self) -> String {
        self.body_at(system_now())
    }

    fn body_at(&self, now: SystemTime) -> String {
        json!({
            "object": "event",
            "id": self.id,
            "event": self.event,
            "data": self.data,
            "created_at": iso(now),
        })
        .to_string()
    }

    /// Posts the delivery to `app`'s `/workos/webhook`, with a `WorkOS-Signature` made now, by
    /// the application's clock. A membership webhook changes what the fake's refreshes carry from
    /// then on, as WorkOS's would: an active membership's role, and for one that isn't, a refused
    /// refresh of a session in its organization.
    ///
    /// ```no_run
    /// # async fn example(app: laravel::Application) {
    /// # use laravel::testing::prelude::*;
    /// laravel_workos::fake()
    ///     .webhook("user.created", laravel_workos::FakeUser::new("user_01"))
    ///     .send(&app)
    ///     .await
    ///     .assert_ok();
    /// # }
    /// ```
    pub async fn send(self, app: &Application) -> TestResponse {
        if self.event.starts_with("organization_membership.") {
            self.store.membership_changed(&self.event, &self.data);
        }
        // By `app`'s clock, which a test may have moved, as the route checks the signature by it.
        let now = app.scope(async || system_now()).await;
        let body = self.body_at(now);
        let timestamp = millis(now.checked_sub(self.age).unwrap_or(UNIX_EPOCH)).to_string();
        let signature = workos::compute_webhook_signature(&self.secret, &timestamp, &body);
        app.post("/workos/webhook")
            .header("content-type", "application/json")
            .header("workos-signature", format!("t={timestamp}, v1={signature}"))
            .body(body)
            .await
    }
}

/// A request the application sent WorkOS, as [`WorkOSFake::sent`] lists it.
///
/// ```no_run
/// let workos = laravel_workos::fake();
/// for request in workos.sent() {
///     println!("{} {} {}", request.method, request.path, request.body);
/// }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct FakeRequest {
    /// `GET`, `POST`, ...
    pub method: String,
    /// The API's path, such as `/user_management/authenticate`.
    pub path: String,
    /// The query string's parameters.
    pub query: HashMap<String, String>,
    /// The JSON body, or `null`.
    pub body: Value,
}

impl FakeRequest {
    fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// A sign-in the fake gave a code or tokens for.
#[derive(Clone)]
struct Grant {
    user: FakeUser,
    session_id: String,
    /// The PKCE challenge the sign-in started with, which the code's exchange must answer.
    challenge: Option<String>,
}

struct Store {
    key: EcdsaKeyPair,
    kid: String,
    client_id: String,
    /// Codes that `sign_in` gave out, each for one exchange.
    codes: Mutex<HashMap<String, Grant>>,
    /// Refresh tokens, each for one refresh.
    grants: Mutex<HashMap<String, Grant>>,
    revoked: Mutex<HashSet<String>>,
    all_revoked: AtomicBool,
    outage: AtomicBool,
    organizations: Mutex<HashMap<String, String>>,
    /// Each verified domain, with its organization's id.
    domains: Mutex<Vec<(String, String)>>,
    /// Each user's role in an organization, by their WorkOS id and its, or `None` once they've
    /// left it, as sign-ins and membership webhooks told the fake.
    memberships: Mutex<HashMap<(String, String), Option<String>>>,
    requests: Mutex<Vec<FakeRequest>>,
    next: AtomicU64,
}

impl Store {
    fn next(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// A membership webhook's change, as WorkOS has it from then on.
    fn membership_changed(&self, event: &str, data: &Value) {
        let (Some(user), Some(organization)) =
            (data["user_id"].as_str(), data["organization_id"].as_str())
        else {
            return;
        };
        let role = data["role"]["slug"]
            .as_str()
            .filter(|_| data["status"] == "active" && event != "organization_membership.deleted");
        lock(&self.memberships).insert(
            (user.to_owned(), organization.to_owned()),
            role.map(str::to_owned),
        );
    }

    fn issue_code(&self, user: FakeUser, challenge: Option<String>) -> String {
        let session_id = user
            .session
            .clone()
            .unwrap_or_else(|| format!("session_fake_{}", self.next()));
        let code = format!("code_fake_{}", random_hex(16));
        lock(&self.codes).insert(
            code.clone(),
            Grant {
                user,
                session_id,
                challenge,
            },
        );
        code
    }

    /// A signed access token and a new refresh token for `grant`, as AuthKit's authenticate
    /// endpoint answers.
    fn authenticate(&self, grant: Grant) -> Value {
        let now = millis(system_now()) / 1000;
        let mut claims = json!({
            "iss": format!("{BASE_URL}/user_management/{}", self.client_id),
            "sub": grant.user.id,
            "sid": grant.session_id,
            "jti": format!("fake_{}", random_hex(8)),
            "client_id": self.client_id,
            "iat": now,
            "auth_time": now,
            "exp": now + ACCESS_TOKEN_SECONDS,
            "permissions": grant.user.permissions,
        });
        if let Some((organization, role)) = &grant.user.organization {
            claims["org_id"] = json!(organization);
            claims["role"] = json!(role);
            claims["roles"] = json!([role]);
        }
        let refresh_token = format!("refresh_fake_{}", random_hex(16));
        let answer = json!({
            "user": user_json(&grant.user),
            "organization_id": grant.user.organization.as_ref().map(|(id, _)| id),
            "access_token": self.sign(&claims),
            "refresh_token": refresh_token,
        });
        lock(&self.grants).insert(refresh_token, grant);
        answer
    }

    /// A compact ES256 JWT of `claims`, signed with the fake's key.
    fn sign(&self, claims: &Value) -> String {
        let header = json!({ "alg": "ES256", "kid": self.kid, "typ": "JWT" });
        let input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = self
            .key
            .sign(&SystemRandom::new(), input.as_bytes())
            .expect("the fake's key signs");
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
    }

    /// The JWKS that verifies the fake's tokens: its public key, as an EC JWK.
    fn jwks(&self) -> Value {
        // An uncompressed P-256 point: 0x04, then x and y, 32 bytes each.
        let point = self.key.public_key().as_ref();
        json!({ "keys": [{
            "kty": "EC",
            "crv": "P-256",
            "x": URL_SAFE_NO_PAD.encode(&point[1..33]),
            "y": URL_SAFE_NO_PAD.encode(&point[33..65]),
            "kid": self.kid,
            "alg": "ES256",
            "use": "sig",
        }]})
    }

    fn answer(&self, method: &str, path: &str, body: &Value) -> (StatusCode, Value) {
        if self.outage.load(Ordering::SeqCst) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({ "message": "WorkOS is unavailable: laravel_workos::fake() has an outage" }),
            );
        }
        match (method, path) {
            ("GET", path) if path == format!("/sso/jwks/{}", self.client_id) => {
                (StatusCode::OK, self.jwks())
            }
            ("POST", "/user_management/authenticate") => self.exchange(body),
            ("POST", "/user_management/sessions/revoke") => {
                if let Some(session) = body["session_id"].as_str() {
                    lock(&self.revoked).insert(session.to_owned());
                }
                (StatusCode::OK, json!({}))
            }
            ("POST", "/portal/generate_link") => (
                StatusCode::CREATED,
                json!({ "link": format!("https://setup.workos.com/portal/launch?secret=fake_{}", random_hex(8)) }),
            ),
            ("GET", path) if path.starts_with("/organizations/") => {
                let id = &path["/organizations/".len()..];
                let name = lock(&self.organizations)
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| id.to_owned());
                let domains: Vec<Value> = lock(&self.domains)
                    .iter()
                    .filter(|(organization, _)| organization == id)
                    .map(|(_, domain)| {
                        json!({
                            "object": "organization_domain",
                            "id": format!("org_domain_{domain}"),
                            "organization_id": id,
                            "domain": domain,
                            "state": "verified",
                            "verification_strategy": "manual",
                            "created_at": "2026-01-01T00:00:00.000Z",
                            "updated_at": "2026-01-01T00:00:00.000Z",
                        })
                    })
                    .collect();
                (
                    StatusCode::OK,
                    json!({
                        "object": "organization",
                        "id": id,
                        "name": name,
                        "domains": domains,
                        "metadata": {},
                        "created_at": "2026-01-01T00:00:00.000Z",
                        "updated_at": "2026-01-01T00:00:00.000Z",
                    }),
                )
            }
            _ => (
                StatusCode::NOT_FOUND,
                json!({ "message": format!("laravel_workos::fake() has no answer for {method} {path}") }),
            ),
        }
    }

    fn exchange(&self, body: &Value) -> (StatusCode, Value) {
        let refused_as = |error: &str, description: &str| {
            (
                StatusCode::BAD_REQUEST,
                json!({ "error": error, "error_description": description }),
            )
        };
        let refused = |description: &str| refused_as("invalid_grant", description);
        let grant = match body["grant_type"].as_str() {
            Some("authorization_code") => {
                let code = body["code"].as_str().unwrap_or_default();
                let Some(grant) = lock(&self.codes).remove(code) else {
                    return refused("The code is invalid or was used already.");
                };
                // As WorkOS does, the exchange proves it started the sign-in.
                let verifier = body["code_verifier"].as_str().unwrap_or_default();
                if grant.challenge.as_ref().is_some_and(|challenge| {
                    *challenge != workos::generate_code_challenge(verifier)
                }) {
                    return refused(
                        "The code verifier doesn't match the sign-in's code challenge.",
                    );
                }
                grant
            }
            Some("refresh_token") => {
                let token = body["refresh_token"].as_str().unwrap_or_default();
                let Some(mut grant) = lock(&self.grants).remove(token) else {
                    return refused("The refresh token is invalid or was used already.");
                };
                if self.all_revoked.load(Ordering::SeqCst)
                    || lock(&self.revoked).contains(&grant.session_id)
                {
                    return refused("The session has ended.");
                }
                // A refresh into another organization switches the session's organization.
                if let (Some(organization), Some((_, role))) = (
                    body["organization_id"].as_str(),
                    grant.user.organization.clone(),
                ) {
                    grant.user.organization = Some((organization.to_owned(), role));
                }
                // The role WorkOS has now, which a membership webhook may have changed.
                if let Some((organization, role)) = &mut grant.user.organization {
                    match lock(&self.memberships)
                        .get(&(grant.user.id.clone(), organization.clone()))
                    {
                        Some(Some(now)) => now.clone_into(role),
                        Some(None) => {
                            return refused_as(
                                "organization_membership_not_found",
                                "User is not a member of the organization.",
                            );
                        }
                        None => {}
                    }
                }
                grant
            }
            _ => return refused("The fake signs in with codes and refresh tokens only."),
        };
        (StatusCode::OK, self.authenticate(grant))
    }
}

struct FakeTransport(Arc<Store>);

#[async_trait]
impl HttpTransport for FakeTransport {
    async fn execute(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let url = url::Url::parse(&request.url).map_err(TransportError::other)?;
        let body: Value = request
            .body
            .as_deref()
            .and_then(|body| serde_json::from_slice(body).ok())
            .unwrap_or(Value::Null);
        let method = request.method.as_str().to_owned();
        let (status, answer) = self.0.answer(&method, url.path(), &body);
        lock(&self.0.requests).push(FakeRequest {
            method,
            path: url.path().to_owned(),
            query: url.query_pairs().into_owned().collect(),
            body,
        });
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        Ok(HttpResponse {
            status,
            headers,
            body: Bytes::from(answer.to_string()),
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0; bytes];
    aws_lc_rs::rand::fill(&mut buffer).expect("the system's random generator works");
    hex::encode(buffer)
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

fn iso(time: SystemTime) -> String {
    laravel::time::Timestamp::try_from(time).map_or_else(
        |_| "2026-01-01T00:00:00Z".to_owned(),
        |time| time.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fake's answer to a code exchange for `user_01`, an admin of `org_01`.
    fn signed_in(state: &FakeState) -> Value {
        let code = state.store.issue_code(
            FakeUser::new("user_01").organization("org_01", "admin"),
            None,
        );
        state
            .store
            .exchange(&json!({ "grant_type": "authorization_code", "code": code }))
            .1
    }

    // As WorkOS refused it in the staging run.
    #[test]
    fn a_refresh_after_the_membership_ended_is_refused_as_workos_refuses_it() {
        let state = FakeState::new("client_test".to_owned());
        let answer = signed_in(&state);
        state.store.membership_changed(
            "organization_membership.deleted",
            &json!({ "user_id": "user_01", "organization_id": "org_01", "status": "inactive" }),
        );
        let (status, refusal) = state.store.exchange(&json!({
            "grant_type": "refresh_token",
            "refresh_token": answer["refresh_token"],
        }));
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(refusal["error"], "organization_membership_not_found");
    }

    // The claims a real access token carried in the staging run, `tests/live.rs`.
    #[test]
    fn its_tokens_carry_the_claims_workos_signs() {
        let state = FakeState::new("client_test".to_owned());
        let answer = signed_in(&state);
        let token = answer["access_token"].as_str().unwrap();
        let claims = crate::http::claims(token).unwrap();
        let mut names: Vec<&str> = claims
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "auth_time",
                "client_id",
                "exp",
                "iat",
                "iss",
                "jti",
                "org_id",
                "permissions",
                "role",
                "roles",
                "sid",
                "sub"
            ]
        );
        assert_eq!(
            (claims["iss"].as_str(), claims["client_id"].as_str()),
            (
                Some("https://api.workos.invalid/user_management/client_test"),
                Some("client_test")
            )
        );
        assert_eq!(claims["roles"], json!(["admin"]));
    }

    #[tokio::test]
    async fn its_tokens_verify_against_its_jwks_through_the_sdk() {
        let state = FakeState::new("client_test".to_owned());
        let user = FakeUser::new("user_01").organization("org_01", "admin");
        let pkce = workos::generate_pkce_pair().unwrap();
        let code = state.store.issue_code(user, Some(pkce.code_challenge));
        let wrong = state.store.exchange(
            &json!({ "grant_type": "authorization_code", "code": code, "code_verifier": "wrong" }),
        );
        assert_eq!(wrong.0, StatusCode::BAD_REQUEST);
        let code = state.store.issue_code(
            FakeUser::new("user_01").organization("org_01", "admin"),
            None,
        );
        let answer = state
            .store
            .exchange(&json!({ "grant_type": "authorization_code", "code": code }))
            .1;
        let password = "ab".repeat(32);
        let sealed = workos::seal_session(
            &workos::SessionData {
                access_token: answer["access_token"].as_str().unwrap().into(),
                refresh_token: answer["refresh_token"].as_str().unwrap().into(),
                user: serde_json::from_value(answer["user"].clone()).ok(),
                impersonator: None,
            },
            &password,
        )
        .unwrap();
        let session = state.client.session(sealed, password).authenticate().await;
        assert!(session.authenticated, "{}", session.reason);
        assert_eq!(
            (session.organization_id.as_str(), session.role.as_str()),
            ("org_01", "admin")
        );

        // A code works once, and so does a refresh token.
        let again = state
            .store
            .exchange(&json!({ "grant_type": "authorization_code", "code": code }));
        assert_eq!(again.0, StatusCode::BAD_REQUEST);
    }
}
