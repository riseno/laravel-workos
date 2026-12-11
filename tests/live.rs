//! The staging run's checks against a real WorkOS environment, ignored unless asked for. They need
//! a staging environment's `WORKOS_API_KEY` and `WORKOS_CLIENT_ID`, with password sign-in on, and
//! `WORKOS_TEST_ORGANIZATION`, an organization that verified `example.com` and requires its SSO
//! there, as the sample "Test Organization" does. Password sign-ins can't use `example.com` then,
//! so they use `live.example.com`, which no organization claims:
//!
//! ```shell
//! set -a; . ./.env.staging; set +a
//! cargo test --all-features --test live -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Each test makes WorkOS users whose addresses start with its own prefix, and deletes them when it
//! ends, and at its start any that a failed run left. What WorkOS answered is printed with the key,
//! the client ID and the organization's ID replaced by their names; tokens are never printed. A
//! request to WorkOS that times out fails its test: run it again.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{COOKIE_PASSWORD, Cluster, User, WEBHOOK_SECRET, cluster_with_env, provider};
use laravel::Application;
use laravel::db::{self, col, values};
use laravel::http::{Method, client};
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::testing::{TestRequest, TestResponse};
use laravel::time::ToSpan;
use laravel_workos::{WorkOS, workos};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use workos::user_management::{AuthenticateWithPasswordParams, AuthenticateWithRefreshTokenParams};

const API: &str = "https://api.workos.com";

/// A test's view of the WorkOS environment: its settings, and the prefix of its users' addresses.
struct Live {
    api_key: String,
    client_id: String,
    organization: String,
    prefix: String,
    started: String,
}

impl Live {
    /// The environment the shell names, or `None` while `WORKOS_API_KEY` is unset. Deletes the
    /// users a failed run of the test left.
    fn new(test: &str) -> Option<Self> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let Some(api_key) = var("WORKOS_API_KEY") else {
            eprintln!("WORKOS_API_KEY isn't set, so there's nothing to check: see tests/live.rs");
            return None;
        };
        let live = Self {
            api_key,
            client_id: var("WORKOS_CLIENT_ID").expect("WORKOS_CLIENT_ID is set"),
            organization: var("WORKOS_TEST_ORGANIZATION").expect("WORKOS_TEST_ORGANIZATION is set"),
            prefix: format!("lw-live-{test}-"),
            started: laravel::time::Timestamp::try_from(SystemTime::now() - Duration::from_secs(5))
                .expect("now is a timestamp")
                .strftime("%Y-%m-%dT%H:%M:%S.000Z")
                .to_string(),
        };
        live.sweep();
        Some(live)
    }

    /// `text` with the environment's identifiers replaced by their names.
    fn redact(&self, text: &str) -> String {
        text.replace(&self.api_key, "<WORKOS_API_KEY>")
            .replace(&self.client_id, "<WORKOS_CLIENT_ID>")
            .replace(&self.organization, "<WORKOS_TEST_ORGANIZATION>")
    }

    fn note(&self, what: &str, value: impl std::fmt::Display) {
        eprintln!("[live] {what}: {}", self.redact(&value.to_string()));
    }

    /// A new address of the test's on `domain`.
    fn address(&self, name: &str, domain: &str) -> String {
        format!("{}{name}-{}@{domain}", self.prefix, unique())
    }

    /// Calls WorkOS's API with the key, from `cluster`'s application: the status and the JSON.
    async fn api(
        &self,
        cluster: &Cluster,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let (url, key) = (format!("{API}{path}"), self.api_key.clone());
        cluster
            .run(async move || {
                let mut request = client::request(method, url).token(key);
                if let Some(body) = body {
                    request = request.json(body);
                }
                let response = request.await.expect("WorkOS answers");
                (
                    response.status().as_u16(),
                    response.json().unwrap_or(Value::Null),
                )
            })
            .await
    }

    /// A WorkOS user with a password, created through the API, which must answer with what the
    /// SDK's `User` reads.
    async fn person(&self, cluster: &Cluster, name: &str, verified: bool) -> Person {
        let email = self.address(name, "live.example.com");
        let password = format!("Lw-{}-{}!", unique(), unique());
        let (status, user) = self
            .api(
                cluster,
                Method::POST,
                "/user_management/users",
                Some(json!({
                    "email": email,
                    "password": password,
                    "email_verified": verified,
                    "first_name": "Live",
                    "last_name": name,
                })),
            )
            .await;
        assert_eq!(status, 201, "{}", self.redact(&user.to_string()));
        let user: workos::User = reads(&user).expect("the API's user reads as the SDK's");
        Person {
            id: user.id,
            email,
            password,
        }
    }

    /// Makes `person` a member of the organization with `role`: the membership's id.
    async fn join(&self, cluster: &Cluster, person: &Person, role: &str) -> String {
        let (status, membership) = self
            .api(
                cluster,
                Method::POST,
                "/user_management/organization_memberships",
                Some(json!({
                    "user_id": person.id,
                    "organization_id": self.organization,
                    "role_slug": role,
                })),
            )
            .await;
        assert_eq!(status, 201, "{}", self.redact(&membership.to_string()));
        membership["id"].as_str().expect("an id").to_owned()
    }

    /// Signs `person` in with their password through the package's client, as the callback's code
    /// exchange does: the SDK's answer, or WorkOS's refusal.
    async fn sign_in(
        &self,
        cluster: &Cluster,
        person: &Person,
    ) -> Result<workos::AuthenticateResponse, String> {
        let params = AuthenticateWithPasswordParams::new(&person.email, person.password.as_str());
        cluster
            .run(async move || {
                WorkOS::current()
                    .await
                    .unwrap()
                    .client()
                    .unwrap()
                    .user_management()
                    .authenticate_with_password(params)
                    .await
                    .map_err(|error| laravel_workos::Error::from_sdk("sign in", &error).to_string())
            })
            .await
            .map_err(|error| self.redact(&error))
    }

    /// Trades `refresh_token` through the package's client: the new tokens, or WorkOS's status and
    /// code.
    async fn refresh(
        &self,
        cluster: &Cluster,
        refresh_token: &str,
    ) -> Result<workos::AuthenticateResponse, (u16, Option<String>)> {
        let params = AuthenticateWithRefreshTokenParams::new(refresh_token);
        cluster
            .run(async move || {
                WorkOS::current()
                    .await
                    .unwrap()
                    .client()
                    .unwrap()
                    .user_management()
                    .authenticate_with_refresh_token(params)
                    .await
                    .map_err(|error| {
                        let api = error.api().expect("WorkOS answered");
                        (api.status, api.code.clone())
                    })
            })
            .await
    }

    /// The events of `kinds` since the test started, oldest first, once `until` holds for them, as
    /// the Events API shows an event a moment after it happens; after a minute, what it shows.
    async fn events(
        &self,
        cluster: &Cluster,
        kinds: &[&str],
        until: impl Fn(&[Value]) -> bool,
    ) -> Vec<Value> {
        let path = format!(
            "/events?events={}&range_start={}&limit=100",
            kinds.join(","),
            self.started
        );
        let mut events = Vec::new();
        for _ in 0..30 {
            let (status, list) = self.api(cluster, Method::GET, &path, None).await;
            assert_eq!(status, 200, "{}", self.redact(&list.to_string()));
            events = list["data"].as_array().cloned().unwrap_or_default();
            if until(&events) {
                return events;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        eprintln!("[live] the Events API didn't show every event of {kinds:?} within a minute");
        events
    }

    /// Deletes the test's users and organizations, in a thread and runtime of its own, so `Drop`
    /// can.
    fn sweep(&self) {
        let (key, prefix) = (self.api_key.clone(), self.prefix.clone());
        let swept = std::thread::spawn(move || {
            let app = Application::configure()
                .for_testing(env!("CARGO_MANIFEST_DIR"))
                .create();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(app.scope(async move || {
                let mut deleted = 0;
                // ponytail: one page of 100 each, plenty for a staging environment's test data.
                for (list, field) in [
                    ("user_management/users", "email"),
                    ("organizations", "name"),
                ] {
                    let page: Value = client::get(format!("{API}/{list}"))
                        .query(json!({ "limit": 100 }))
                        .token(&key)
                        .await?
                        .json()?;
                    for item in page["data"].as_array().into_iter().flatten() {
                        if item[field]
                            .as_str()
                            .is_some_and(|value| value.to_lowercase().starts_with(&prefix))
                        {
                            let id = item["id"].as_str().unwrap_or_default();
                            client::delete(format!("{API}/{list}/{id}"))
                                .token(&key)
                                .ensure_successful()
                                .await?;
                            deleted += 1;
                        }
                    }
                }
                Ok::<_, laravel::Error>(deleted)
            }))
        })
        .join();
        match swept {
            Ok(Ok(0)) => {}
            Ok(Ok(deleted)) => eprintln!(
                "[live] deleted {deleted} WorkOS users and organizations of {}",
                self.prefix
            ),
            Ok(Err(error)) => eprintln!(
                "[live] couldn't delete the WorkOS users of {}: {}",
                self.prefix,
                self.redact(&format!("{error:#}"))
            ),
            Err(_) => eprintln!(
                "[live] deleting the WorkOS users of {} panicked",
                self.prefix
            ),
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.sweep();
    }
}

/// A WorkOS user of a test's.
struct Person {
    id: String,
    email: String,
    password: String,
}

fn unique() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    format!("{:x}{}", nanos, NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Whether `value` reads as `T`, else the field it doesn't, as the package's error names it.
fn reads<T: DeserializeOwned>(value: &Value) -> Result<T, String> {
    serde_path_to_error::deserialize(value.clone())
        .map_err(|error| format!("`{}`: {}", error.path(), error.inner()))
}

/// An access token's claims.
fn claims(token: &str) -> Value {
    let payload = token.split('.').nth(1).expect("a JWT has a payload");
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).expect("base64url")).expect("JSON")
}

/// The tokens of a sign-in, sealed as the package keeps them.
fn sealed(signed_in: &workos::AuthenticateResponse, access_token: Option<&str>) -> String {
    workos::seal_session(
        &workos::SessionData {
            access_token: access_token.map_or_else(|| signed_in.access_token.clone(), Into::into),
            refresh_token: signed_in.refresh_token.clone(),
            user: Some(signed_in.user.clone()),
            impersonator: signed_in.impersonator.clone(),
        },
        COOKIE_PASSWORD,
    )
    .expect("the tokens seal")
}

/// Keeps a sign-in's tokens for `local` as the callback does: the WorkOS session's id.
async fn keep(cluster: &Cluster, local: &User, signed_in: &workos::AuthenticateResponse) -> String {
    let claims = claims(signed_in.access_token.expose());
    let id = claims["sid"].as_str().expect("a session id").to_owned();
    let (user, organization) = (
        signed_in.user.id.clone(),
        claims["org_id"].as_str().map(str::to_owned),
    );
    let (session, tokens) = (id.clone(), sealed(signed_in, None));
    cluster
        .run(async || {
            let now = laravel::now().timestamp();
            db::table("workos_sessions")
                .upsert(
                    values! {
                        id: session,
                        user_id: local.id,
                        workos_user_id: user,
                        organization_id: organization,
                        tokens: tokens,
                        created_at: now,
                        updated_at: now,
                    },
                    ["id"],
                    ["tokens", "organization_id", "updated_at"],
                )
                .await
                .unwrap()
        })
        .await;
    id
}

async fn tokens_of(cluster: &Cluster, id: &str) -> Option<String> {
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

/// The local user of a WorkOS user, as their first sign-in would have made them.
async fn local_user(cluster: &Cluster, person: &Person) -> User {
    let (email, id) = (person.email.clone(), person.id.clone());
    cluster
        .run(async || {
            create!(User {
                name: "Live",
                email: email,
                email_verified_at: Some(laravel::now().timestamp()),
                workos_id: Some(id),
            })
            .await
            .unwrap()
        })
        .await
}

/// A request as `local`, in the browser session that holds the WorkOS session `id`.
fn as_signed_in(cluster: &Cluster, path: &str, local: &User, id: &str) -> TestRequest {
    cluster
        .app()
        .get(path)
        .acting_as(local)
        .with_session(json!({ "workos_session": id }))
}

/// A real event delivered to the application's webhook route, signed as WorkOS signs one, with
/// the tests' secret: the route's status.
async fn deliver(cluster: &Cluster, event: &Value) -> TestResponse {
    let body = event.to_string();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .to_string();
    let signature = workos::compute_webhook_signature(WEBHOOK_SECRET, &timestamp, &body);
    cluster
        .app()
        .post("/workos/webhook")
        .header("content-type", "application/json")
        .header("workos-signature", format!("t={timestamp}, v1={signature}"))
        .body(body)
        .await
}

/// Where a browser that opens `url` goes, hop by hop: each status, host and path, without the
/// query, until a page that isn't a redirect, or one back to the application.
async fn follow(cluster: &Cluster, url: &str) -> Vec<String> {
    let mut url = url.to_owned();
    cluster
        .run(async move || {
            let mut hops = Vec::new();
            for _ in 0..5 {
                let response = client::get(&url)
                    .configure_transport(|transport| {
                        transport.redirect(client::reqwest::redirect::Policy::none())
                    })
                    .await
                    .unwrap();
                let parsed = url::Url::parse(&url).unwrap();
                let host = parsed.host_str().unwrap_or_default();
                let host = if host.ends_with(".authkit.app") {
                    "<authkit>"
                } else {
                    host
                };
                hops.push(format!(
                    "{} {host}{}",
                    response.status().as_u16(),
                    parsed.path()
                ));
                match response.header("location") {
                    Some(next) if next.starts_with("http://localhost:8000") => {
                        hops.push(format!("to {next}"));
                        break;
                    }
                    Some(next) if response.redirect() => {
                        url = parsed.join(next).unwrap().to_string()
                    }
                    _ => break,
                }
            }
            hops
        })
        .await
}

async fn application() -> Cluster {
    // The URL the dashboard's sign-out redirects list, which the logout URL returns to.
    cluster_with_env(1, |_| provider(), &[("APP_URL", "http://localhost:8000")]).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a WorkOS staging environment: see the top of tests/live.rs"]
async fn real_tokens_verify_refresh_and_end_with_their_session() {
    let Some(live) = Live::new("tokens") else {
        return;
    };
    let cluster = application().await;
    let dana = live.person(&cluster, "dana", true).await;
    let membership = live.join(&cluster, &dana, "admin").await;
    let local = local_user(&cluster, &dana).await;

    // The token's claims, as WorkOS signs them.
    let signed_in = live.sign_in(&cluster, &dana).await.expect("Dana signs in");
    let token = claims(signed_in.access_token.expose());
    let names: Vec<&String> = token.as_object().unwrap().keys().collect();
    live.note("access token claims", format!("{names:?}"));
    for claim in [
        "iss",
        "aud",
        "client_id",
        "sub",
        "sid",
        "org_id",
        "role",
        "roles",
        "permissions",
        "jti",
        "iat",
        "exp",
    ] {
        live.note(&format!("claim {claim}"), &token[claim]);
    }
    live.note(
        "token lifetime in seconds",
        token["exp"].as_i64().unwrap() - token["iat"].as_i64().unwrap(),
    );
    assert_eq!(token["sub"], dana.id.as_str());
    // Compared without printing the organization's ID, which a failed `assert_eq!` would.
    assert!(
        token["org_id"] == live.organization.as_str(),
        "the token is in the organization"
    );
    assert_eq!(token["role"], "admin");
    live.note(
        "sign-in answer's organization_id",
        format!("{:?}", signed_in.organization_id),
    );

    // The package's check takes the real token, against the environment's real JWKS.
    let session = keep(&cluster, &local, &signed_in).await;
    let response = as_signed_in(&cluster, "/dashboard", &local, &session).await;
    response.assert_ok();
    assert_eq!(response.json()["workos_user"], dana.id.as_str());
    assert!(
        response.json()["organization"] == live.organization.as_str(),
        "the session is in the organization"
    );
    assert_eq!(response.json()["role"], "admin");

    // A token whose claims someone changed doesn't verify, and ends the session here.
    let mut forged = token.clone();
    forged["role"] = json!("owner");
    let parts: Vec<&str> = signed_in.access_token.expose().split('.').collect();
    let forged = format!(
        "{}.{}.{}",
        parts[0],
        URL_SAFE_NO_PAD.encode(forged.to_string()),
        parts[2]
    );
    let tampered = sealed(&signed_in, Some(&forged));
    let id = session.clone();
    cluster
        .run(async || {
            db::table("workos_sessions")
                .filter(col("id").eq(id))
                .update(values! { tokens: tampered })
                .await
                .unwrap()
        })
        .await;
    as_signed_in(&cluster, "/dashboard", &local, &session)
        .await
        .assert_forbidden();
    assert!(
        tokens_of(&cluster, &session).await.is_none(),
        "the session ended"
    );

    // Kept again, the real tokens refresh once the access token has expired by the app's clock.
    keep(&cluster, &local, &signed_in).await;
    let before = tokens_of(&cluster, &session).await;
    cluster.app().travel(10.minutes());
    let response = as_signed_in(&cluster, "/dashboard", &local, &session).await;
    response.assert_ok();
    assert_eq!(response.json()["role"], "admin");
    let after = tokens_of(&cluster, &session).await;
    assert_ne!(before, after, "the refresh kept new tokens");
    let refreshed = workos::unseal_session(&after.unwrap(), COOKIE_PASSWORD).unwrap();
    let refreshed_claims = claims(refreshed.access_token.expose());
    live.note(
        "after a refresh: same sid, org_id, role",
        format!(
            "{} {} {}",
            refreshed_claims["sid"] == token["sid"],
            refreshed_claims["org_id"] == token["org_id"],
            refreshed_claims["role"]
        ),
    );
    live.note(
        "the refresh token rotated",
        refreshed.refresh_token.expose() != signed_in.refresh_token.expose(),
    );
    // The used refresh token again, at once: AuthKit's replay grace.
    match live
        .refresh(&cluster, signed_in.refresh_token.expose())
        .await
    {
        Ok(again) => live.note(
            "the used refresh token again, within seconds",
            format!(
                "accepted, same tokens: {}",
                again.refresh_token.expose() == refreshed.refresh_token.expose()
            ),
        ),
        Err(refusal) => live.note(
            "the used refresh token again, within seconds",
            format!("{refusal:?}"),
        ),
    }

    // A role changed at WorkOS counts from the next refresh.
    let (status, _) = live
        .api(
            &cluster,
            Method::PUT,
            &format!("/user_management/organization_memberships/{membership}"),
            Some(json!({ "role_slug": "member" })),
        )
        .await;
    assert_eq!(status, 200);
    cluster.app().travel(10.minutes());
    let response = as_signed_in(&cluster, "/dashboard", &local, &session).await;
    live.note(
        "after the role changed to member, the refresh's role",
        format!("{} {}", response.status(), response.json()["role"]),
    );

    // The membership deleted at WorkOS: what the session's next refresh does.
    let refresh_token = workos::unseal_session(
        &tokens_of(&cluster, &session).await.unwrap(),
        COOKIE_PASSWORD,
    )
    .unwrap()
    .refresh_token;
    let (status, _) = live
        .api(
            &cluster,
            Method::DELETE,
            &format!("/user_management/organization_memberships/{membership}"),
            None,
        )
        .await;
    assert_eq!(status, 200);
    match live.refresh(&cluster, refresh_token.expose()).await {
        Ok(answer) => live.note(
            "a refresh after the membership was deleted",
            format!(
                "accepted, org_id {} role {}",
                claims(answer.access_token.expose())["org_id"],
                claims(answer.access_token.expose())["role"]
            ),
        ),
        Err(refusal) => live.note(
            "a refresh after the membership was deleted",
            format!("{refusal:?}"),
        ),
    }
    cluster.app().travel(10.minutes());
    let response = as_signed_in(&cluster, "/dashboard", &local, &session).await;
    live.note(
        "the app after the membership was deleted",
        format!(
            "{} {:?}",
            response.status(),
            tokens_of(&cluster, &session).await.is_some()
        ),
    );

    // Revoked through the API, a session's refresh token is refused, and the session ends here at
    // its next refresh. Its access token still verifies until it expires.
    cluster.app().travel_back();
    live.join(&cluster, &dana, "admin").await;
    let second = live
        .sign_in(&cluster, &dana)
        .await
        .expect("Dana signs in again");
    let revoked_session = keep(&cluster, &local, &second).await;
    let (status, body) = live
        .api(
            &cluster,
            Method::POST,
            "/user_management/sessions/revoke",
            Some(json!({ "session_id": revoked_session })),
        )
        .await;
    live.note("revoking a session", format!("{status} {body}"));
    let Err(refusal) = live.refresh(&cluster, second.refresh_token.expose()).await else {
        panic!("a revoked session's refresh token is refused");
    };
    live.note("a revoked session's refresh token", format!("{refusal:?}"));
    assert!(
        (400..500).contains(&refusal.0) && refusal.0 != 429,
        "a refusal, which ends the session"
    );
    let offline = cluster
        .run(async || {
            let client = WorkOS::current().await.unwrap().client().unwrap();
            client
                .session(sealed(&second, None), COOKIE_PASSWORD)
                .authenticate()
                .await
                .authenticated
        })
        .await;
    live.note(
        "a revoked session's access token still verifies offline",
        offline,
    );
    as_signed_in(&cluster, "/dashboard", &local, &revoked_session)
        .await
        .assert_ok();
    cluster.app().travel(10.minutes());
    as_signed_in(&cluster, "/dashboard", &local, &revoked_session)
        .await
        .assert_forbidden();
    assert!(tokens_of(&cluster, &revoked_session).await.is_none());

    // Signing out revokes the session through the API, then sends the browser to the logout URL.
    cluster.app().travel_back();
    let third = live
        .sign_in(&cluster, &dana)
        .await
        .expect("Dana signs in a third time");
    let signed_out = keep(&cluster, &local, &third).await;
    let response = cluster
        .app()
        .post("/logout")
        .acting_as(&local)
        .with_session(json!({ "workos_session": signed_out }))
        .await;
    response.assert_redirect();
    let logout_url = response
        .header("location")
        .expect("a logout URL")
        .to_owned();
    let (_, sessions) = live
        .api(
            &cluster,
            Method::GET,
            &format!("/user_management/users/{}/sessions", dana.id),
            None,
        )
        .await;
    let status_of = |id: &str| {
        sessions["data"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|session| session["id"] == id)
            .map(|session| session["status"].clone())
    };
    live.note(
        "WorkOS's sessions after the sign-out (signed out, revoked, refreshed)",
        format!(
            "{:?} {:?} {:?}",
            status_of(&signed_out),
            status_of(&revoked_session),
            status_of(&session)
        ),
    );
    let refusal = live
        .refresh(&cluster, third.refresh_token.expose())
        .await
        .err();
    live.note(
        "the signed-out session's refresh token",
        format!("{refusal:?}"),
    );
    assert!(refusal.is_some(), "signing out revoked the session");
    // The browser follows it, through AuthKit's own logout, back to the application.
    let hops = follow(&cluster, &logout_url).await;
    live.note(
        "the logout URL after the API revoked its session",
        hops.join(" → "),
    );
    assert_eq!(
        hops.last().map(String::as_str),
        Some("to http://localhost:8000/")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a WorkOS staging environment: see the top of tests/live.rs"]
async fn what_workos_says_about_addresses_and_their_verification() {
    let Some(live) = Live::new("addresses") else {
        return;
    };
    let cluster = application().await;

    // An address WorkOS hasn't verified: what a password sign-in gets.
    let unverified = live.person(&cluster, "una", false).await;
    let (status, answer) = live
        .api(
            &cluster,
            Method::POST,
            "/user_management/authenticate",
            Some(json!({
                "client_id": live.client_id,
                "client_secret": live.api_key,
                "grant_type": "password",
                "email": unverified.email,
                "password": unverified.password,
            })),
        )
        .await;
    let shown: serde_json::Map<String, Value> = answer
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !key.contains("token"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    live.note(
        "a password sign-in with an unverified address",
        format!("{status} {}", Value::Object(shown)),
    );

    // Addresses with capitals, and with characters outside ASCII.
    for (name, email) in [
        (
            "capitals",
            format!(
                "{}Capitals-{}@Live.Example.COM",
                live.prefix.to_uppercase(),
                unique()
            ),
        ),
        (
            "non-ASCII local part",
            live.address("zoë", "live.example.com"),
        ),
        (
            "non-ASCII domain",
            format!("{}{}@bücher.example.com", live.prefix, unique()),
        ),
    ] {
        let (status, user) = live
            .api(
                &cluster,
                Method::POST,
                "/user_management/users",
                Some(json!({ "email": email, "email_verified": true })),
            )
            .await;
        live.note(
            &format!("creating a user with {name} ({email})"),
            format!(
                "{status} email {} email_verified {} {}",
                user["email"],
                user["email_verified"],
                if status == 201 {
                    Value::Null
                } else {
                    user.clone()
                }
            ),
        );
        if status == 201 {
            let read: workos::User = reads(&user).expect("the SDK reads the user");
            let profile_email = read.email.to_lowercase();
            live.note(&format!("the package's address for {name}"), profile_email);
            live.api(
                &cluster,
                Method::DELETE,
                &format!("/user_management/users/{}", read.id),
                None,
            )
            .await;
        }
    }
}

#[cfg(feature = "organizations")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a WorkOS staging environment: see the top of tests/live.rs"]
async fn the_organization_and_its_memberships_reach_the_app_with_their_roles() {
    use laravel_organization::{HasOrganizations as _, Organization, Role};
    use laravel_workos::WorkOSOrganization as _;

    let Some(live) = Live::new("orgs") else {
        return;
    };
    let cluster = application().await;
    let olive = live.person(&cluster, "olive", true).await;
    let max = live.person(&cluster, "max", true).await;
    let (olive_local, max_local) = (
        local_user(&cluster, &olive).await,
        local_user(&cluster, &max).await,
    );
    let ours = |events: &[Value], kind: &str, person: &Person| {
        events
            .iter()
            .filter(|event| {
                event["event"] == kind && event["data"]["user_id"] == person.id.as_str()
            })
            .cloned()
            .collect::<Vec<_>>()
    };

    // Memberships made through the API reach the app as the Events API has them, delivered to its
    // webhook route: the organization is made, named as WorkOS names it, owned by its first member.
    live.join(&cluster, &olive, "admin").await;
    let max_membership = live.join(&cluster, &max, "member").await;
    let events = live
        .events(&cluster, &["organization_membership.created"], |events| {
            !ours(events, "organization_membership.created", &max).is_empty()
                && !ours(events, "organization_membership.created", &olive).is_empty()
        })
        .await;
    for event in [
        ours(&events, "organization_membership.created", &olive),
        ours(&events, "organization_membership.created", &max),
    ]
    .concat()
    {
        deliver(&cluster, &event).await.assert_ok();
    }
    let organization_id = live.organization.clone();
    let max_for_role = max_local.clone();
    let (organization, max_role) = cluster
        .run(async || {
            let organization = Organization::find_by_workos_id(&organization_id)
                .await
                .unwrap()
                .expect("the WorkOS organization is linked");
            let role = max_for_role.role_in(&organization).await.unwrap();
            (organization, role)
        })
        .await;
    live.note(
        "the local organization",
        format!(
            "{:?} owned by the first member: {}",
            organization.name,
            organization.owner_id == olive_local.id
        ),
    );
    assert_eq!(organization.name, "Test Organization");
    assert_eq!(organization.owner_id, olive_local.id);
    assert_eq!(max_role, Some(Role::Member));

    // A member's session gets no Admin Portal link; an admin's does.
    let max_signed_in = live.sign_in(&cluster, &max).await.expect("Max signs in");
    let max_session = keep(&cluster, &max_local, &max_signed_in).await;
    as_signed_in(&cluster, "/portal", &max_local, &max_session)
        .await
        .assert_forbidden();
    let olive_signed_in = live
        .sign_in(&cluster, &olive)
        .await
        .expect("Olive signs in");
    let olive_session = keep(&cluster, &olive_local, &olive_signed_in).await;
    let response = as_signed_in(&cluster, "/portal", &olive_local, &olive_session).await;
    response.assert_ok();
    let link = response.text();
    let hops = follow(&cluster, &link).await;
    live.note("an admin's Admin Portal link", hops.join(" → "));
    // The portal answers its own path once the browser has the cookie `init` sets, which this
    // client doesn't keep: the browser check opens it.
    assert!(
        hops[0].starts_with("303 setup.workos.com/init"),
        "the link opens the portal"
    );
    assert!(hops[1].ends_with("/sso"), "at its SSO setup");

    // Max made an admin at WorkOS, then out of the organization: each reaches the app.
    let (status, _) = live
        .api(
            &cluster,
            Method::PUT,
            &format!("/user_management/organization_memberships/{max_membership}"),
            Some(json!({ "role_slug": "admin" })),
        )
        .await;
    assert_eq!(status, 200);
    let updated = live
        .events(&cluster, &["organization_membership.updated"], |events| {
            !ours(events, "organization_membership.updated", &max).is_empty()
        })
        .await;
    for event in ours(&updated, "organization_membership.updated", &max) {
        deliver(&cluster, &event).await.assert_ok();
    }
    let (max_for_role, organization_for_role) = (max_local.clone(), organization.clone());
    let role = cluster
        .run(async || max_for_role.role_in(&organization_for_role).await.unwrap())
        .await;
    assert_eq!(role, Some(Role::Admin));
    let (status, _) = live
        .api(
            &cluster,
            Method::DELETE,
            &format!("/user_management/organization_memberships/{max_membership}"),
            None,
        )
        .await;
    assert_eq!(status, 200);
    let deleted = live
        .events(&cluster, &["organization_membership.deleted"], |events| {
            !ours(events, "organization_membership.deleted", &max).is_empty()
        })
        .await;
    for event in ours(&deleted, "organization_membership.deleted", &max) {
        deliver(&cluster, &event).await.assert_ok();
    }
    let (max_for_role, organization_for_role) = (max_local.clone(), organization.clone());
    let role = cluster
        .run(async || max_for_role.role_in(&organization_for_role).await.unwrap())
        .await;
    assert_eq!(role, None, "Max left the organization");
}

/// The SDK's type for an event's data, as the package reads each: whether it reads without the
/// package's completion, else the field it needs.
fn data_reads(event: &Value) -> Result<(), String> {
    let data = &event["data"];
    match event["event"].as_str().unwrap_or_default() {
        "user.created" | "user.updated" | "user.deleted" => reads::<workos::User>(data).map(drop),
        "organization_membership.created" => {
            reads::<workos::OrganizationMembershipCreatedData>(data).map(drop)
        }
        "organization_membership.updated" => {
            reads::<workos::OrganizationMembershipUpdatedData>(data).map(drop)
        }
        "organization_membership.deleted" => {
            reads::<workos::OrganizationMembershipDeletedData>(data).map(drop)
        }
        "session.created" => reads::<workos::SessionCreatedData>(data).map(drop),
        "session.revoked" => reads::<workos::SessionRevokedData>(data).map(drop),
        "organization.created" | "organization.updated" | "organization.deleted" => {
            reads::<workos::Organization>(data).map(drop)
        }
        other => Err(format!("the package reads no `{other}` data")),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs a WorkOS staging environment: see the top of tests/live.rs"]
async fn real_events_read_as_the_sdks_types_and_are_processed_once() {
    let Some(live) = Live::new("events") else {
        return;
    };
    let cluster = application().await;

    // One of each event this environment can send about a person and an organization: users,
    // memberships, sessions, and an organization of the test's own.
    let erin = live.person(&cluster, "erin", true).await;
    let (status, _) = live
        .api(
            &cluster,
            Method::PUT,
            &format!("/user_management/users/{}", erin.id),
            Some(json!({ "first_name": "Erin" })),
        )
        .await;
    assert_eq!(status, 200);
    let membership = live.join(&cluster, &erin, "member").await;
    live.api(
        &cluster,
        Method::PUT,
        &format!("/user_management/organization_memberships/{membership}"),
        Some(json!({ "role_slug": "admin" })),
    )
    .await;
    let signed_in = live.sign_in(&cluster, &erin).await.expect("Erin signs in");
    let session = claims(signed_in.access_token.expose())["sid"].clone();
    live.api(
        &cluster,
        Method::POST,
        "/user_management/sessions/revoke",
        Some(json!({ "session_id": session })),
    )
    .await;
    live.api(
        &cluster,
        Method::DELETE,
        &format!("/user_management/organization_memberships/{membership}"),
        None,
    )
    .await;
    let (status, organization) = live
        .api(
            &cluster,
            Method::POST,
            "/organizations",
            Some(json!({ "name": format!("{}acme-{}", live.prefix, unique()) })),
        )
        .await;
    assert_eq!(status, 201, "{}", live.redact(&organization.to_string()));
    let acme = organization["id"].as_str().unwrap().to_owned();
    live.api(
        &cluster,
        Method::PUT,
        &format!("/organizations/{acme}"),
        Some(json!({ "name": format!("{}acme-renamed-{}", live.prefix, unique()) })),
    )
    .await;
    live.api(
        &cluster,
        Method::DELETE,
        &format!("/organizations/{acme}"),
        None,
    )
    .await;
    live.api(
        &cluster,
        Method::DELETE,
        &format!("/user_management/users/{}", erin.id),
        None,
    )
    .await;

    let kinds = [
        "user.created",
        "user.updated",
        "user.deleted",
        "organization_membership.created",
        "organization_membership.updated",
        "organization_membership.deleted",
        "session.created",
        "session.revoked",
        "organization.created",
        "organization.updated",
        "organization.deleted",
    ];
    let about = |event: &Value| {
        let data = &event["data"];
        data["id"] == erin.id.as_str()
            || data["user_id"] == erin.id.as_str()
            || data["id"] == acme.as_str()
    };
    let events: Vec<Value> = live
        .events(&cluster, &kinds, |events| {
            kinds.iter().all(|kind| {
                events
                    .iter()
                    .any(|event| event["event"] == *kind && about(event))
            })
        })
        .await
        .into_iter()
        .filter(|event| about(event))
        .collect();

    // Each as WorkOS sends it, read by the SDK's types without the package's completion.
    let mut refused = Vec::new();
    for kind in kinds {
        let Some(event) = events.iter().find(|event| event["event"] == kind) else {
            live.note(kind, "the Events API showed none");
            continue;
        };
        let envelope = reads::<workos::EventSchema>(event).err();
        let data = data_reads(event).err();
        let fields: Vec<&String> = event["data"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, _)| key)
            .collect();
        live.note(
            kind,
            format!(
                "envelope {:?}, data {:?}, data's fields {fields:?}",
                envelope, data
            ),
        );
        if envelope.is_some() || data.is_some() {
            refused.push(kind);
        }
    }
    if let Some(updated) = events.iter().find(|event| event["event"] == "user.updated") {
        live.note("user.updated's updated_at", &updated["data"]["updated_at"]);
    }

    // Delivered to the webhook route, each is stored once, processed and dispatched.
    for event in &events {
        deliver(&cluster, event).await.assert_ok();
        deliver(&cluster, event).await.assert_ok();
    }
    let rows: Vec<(String, Option<laravel::time::Timestamp>, Option<String>)> = cluster
        .run(async || {
            db::table("workos_webhook_events")
                .select(["event", "processed_at", "last_error"])
                .get()
                .await
                .unwrap()
        })
        .await;
    assert_eq!(rows.len(), events.len(), "each event is stored once");
    for (event, processed_at, last_error) in &rows {
        assert!(
            processed_at.is_some(),
            "{event} is processed: {last_error:?}"
        );
    }
    for event in &events {
        let id = event["id"].as_str().unwrap().to_owned();
        assert_eq!(
            cluster
                .run(async || common::times_processed(&id).await)
                .await,
            1
        );
    }
    assert!(
        refused.is_empty(),
        "the SDK refuses real payloads of {refused:?}"
    );
}
