# laravel-workos

[WorkOS](https://workos.com) for [Laravel Rust](https://laravel.com/rust): AuthKit sign-in with
sessions checked against WorkOS's keys and refreshed for you, SSO, Directory Sync, webhooks that
are verified, stored once and retried across servers, the Admin Portal, and a fake for your
tests. With the `organizations` feature, WorkOS's organizations, memberships and roles are
[laravel-organization](https://github.com/riseno/laravel-organization)'s.

## At a glance

```rust,no_run
# use laravel::event::{Event, listener}; use laravel::http::Redirect; use laravel_workos::prelude::*;
# #[laravel::model::model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
# #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
// Setup: WORKOS_API_KEY, WORKOS_CLIENT_ID and WORKOS_WEBHOOK_SECRET, then in src/app.rs:
//   providers.add(WorkOSServiceProvider::<User>::new());
//   auth.session::<model::Users<User>>().discover("laravel_workos");  // /login is the login page
impl HasWorkOSId for User {}                    // the users table's `workos_id` links them

// GET /login goes to AuthKit, which comes back to /authenticate; GET /register, POST /logout.
// /login?organization=org_01H.. (or ?email=dana@acme.com) goes straight to that SSO.
pub async fn sso(sign_in: SignIn) -> laravel::Result<Redirect> {
    sign_in.email("dana@acme.com").redirect()   // or .organization(..), .connection(..)
}

// Each request checks the access token against WorkOS's JWKS, refreshes it, or signs them out.
pub async fn dashboard(workos: WorkOSSession) -> String {
    format!("{} in {:?} as {:?}", workos.user.email, workos.organization_id, workos.role)
}

// POST /workos/webhook: verified, stored once by event id, processed on the queue.
#[listener]
pub async fn joined(event: Event<laravel_workos::MembershipCreated>) { /* .. */ }

pub async fn portal() -> laravel::Result<String> {
    admin_portal("org_01HXYZ").sso().await      // an Admin Portal link, in one line
}
// organizations feature: WorkOS organizations are laravel-organization's, roles by name, and
// .group_role("IT Admins", "admin") maps directory groups to roles.
// Tests: laravel_workos::fake() signs users in, sends webhooks and records what you asked WorkOS.
```
[`docs/api.md`](docs/api.md) lists every public type, route, setting, event and error.

## Contents

- **Start:** [Installation](#installation) · [Setup](#setup)
- **Users:** [Signing in](#signing-in) · [The signed-in user](#the-signed-in-user) · [Signing out](#signing-out)
- **Enterprise:** [SSO](#sso) · [Organizations](#organizations) · [Directory Sync](#directory-sync) · [The Admin Portal](#the-admin-portal)
- **Events:** [Webhooks](#webhooks) · [Calling WorkOS yourself](#calling-workos-yourself)
- **Reference:** [Testing](#testing) · [Across servers](#across-servers) · [Security](#security) · [Configuration](#configuration) · [Limits](#limits)

## Installation

Requires Rust 1.99 or newer and `laravel-rust` 0.3.0, on SQLite, PostgreSQL or MySQL. It isn't on
crates.io yet:

```toml
[dependencies]
laravel-workos = { git = "https://github.com/riseno/laravel-workos" }
# laravel-workos = { git = "https://github.com/riseno/laravel-workos", features = ["organizations"] }
```

## Setup

Register the provider with your user type, and mark the package's login page:

```rust,no_run
# #[laravel::model::model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
# impl laravel_workos::HasWorkOSId for User {}
# #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
// src/app.rs
use laravel::model;
use laravel_workos::WorkOSServiceProvider;

laravel::Application::configure()
    .with_providers(|providers| {
        providers.add(WorkOSServiceProvider::<User>::new());
    })
    .with_auth(|auth, _| {
        auth.session::<model::Users<User>>().discover("laravel_workos");
    });
```

Your `User` gets one trait, and the users table the columns of Laravel's WorkOS starter kit: a
`workos_id`, an `avatar`, and a `password` that may be empty, since AuthKit keeps passwords:

```rust,no_run
// src/models/user.rs
#[laravel::model::model]
#[derive(laravel::auth::Authenticatable)]
pub struct User {
    pub id: u64,
    pub name: String,
    pub email: String,
    pub email_verified_at: Option<laravel::time::Timestamp>,
    #[serde(skip)]
    pub password: Option<laravel::hash::PasswordHash>,
    #[serde(skip)]
    pub remember_token: Option<laravel::auth::RememberToken>,
    pub workos_id: Option<String>,
    pub avatar: Option<String>,
    pub created_at: laravel::time::Timestamp,
    pub updated_at: laravel::time::Timestamp,
}

impl laravel_workos::HasWorkOSId for User {}
# #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
```

```rust,no_run
// database/migrations/2026_12_10_000000_add_workos_to_users_table.rs
pub async fn migrate(tx: &mut laravel::db::Transaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .alter("users", |table| {
            table.string("password").nullable().change();
            table.string("workos_id").nullable().unique();
            table.text("avatar").nullable();
        })
        .await
}
```

Then the keys, from the WorkOS dashboard's API Keys and Webhooks pages, and `laravel migrate` for
the package's tables:

```ini
WORKOS_API_KEY=sk_test_...
WORKOS_CLIENT_ID=client_...
WORKOS_WEBHOOK_SECRET=...
```

On the dashboard, add `https://your-app.example/authenticate` as a redirect, your home page as
the logout redirect, and `https://your-app.example/workos/webhook` as a webhook endpoint.

## Signing in

```html
<a href="/login">Sign in</a>  <a href="/register">Create an account</a>
```

- `GET /login` sends the browser to AuthKit with a fresh state and PKCE challenge, kept in the
  session. AuthKit signs the user in by password, a social provider, a magic link or SSO.
  `Authenticate` sends guests there, since the package marks it as the login page, and an
  Inertia `<Link>` works too.
- `GET /authenticate` is where AuthKit comes back. It checks the state, exchanges the code with
  the PKCE verifier, checks the access token against your environment's JWKS, finds or creates the
  local user, logs them in and sends them to the page they wanted.
- `GET /register` opens AuthKit's sign-up screen. Password resets and email verification are
  AuthKit's pages too: its sign-in page links to the reset, and it verifies an email before it
  sends the user back.
- The local user is found by `workos_id`, else by an email WorkOS verified, which links an
  account that had a password before; then `name`, `email`, `avatar` and `email_verified_at` are
  kept up to date. Override `HasWorkOSId::sync_from_workos` to do it your way, with `create!` and
  `update!` when your listeners need model events.

## The signed-in user

```rust,no_run
use laravel::auth::Authenticated;
use laravel_workos::WorkOSSession;
# #[laravel::model::model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub name: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }

pub async fn dashboard(user: Authenticated<User>, workos: WorkOSSession) -> laravel::Result<String> {
    laravel::abort_unless(workos.can("reports:view"), 403)?;
    Ok(format!("{} ({}) in {:?} as {:?}", user.name, workos.user.id, workos.organization_id, workos.role))
}
```

- `ValidateSessionWithWorkOS`, which the provider adds to the `web` group, checks each request's
  access token against WorkOS's JWKS, refreshes it once it has expired, and signs the browser out
  when its session ended at WorkOS. `Authenticate` then sends them to sign in again. WorkOS
  being unreachable is a `502` for that request, never a sign-out.
- `WorkOSSession` is the WorkOS user, organization, role, permissions and impersonator of that
  token. A guest, or a user signed in some other way, gets the login page or a `401`, as
  `Authenticated` gives them.
- With `organizations`, `workos.organization().await?` is the laravel-organization
  `Organization` of the session's WorkOS organization.

## Signing out

```html
<form method="POST" action="/logout">{{ csrf_field() }}<button>Sign out</button></form>
```

`POST /logout` revokes the WorkOS session through the API, logs the user out, and redirects to
WorkOS's logout URL, which ends AuthKit's own session and comes back to your home page. A
`session.revoked` webhook signs a browser out at its next request, wherever it signed out.

## SSO

```rust,no_run
use laravel_workos::SignIn;

#[laravel::input]
#[validate(anyone)]
pub struct WorkEmail {
    #[validate(required, email)]
    email: String,
}

pub async fn sso(sign_in: SignIn, form: laravel::validation::Valid<WorkEmail>) -> laravel::Result<laravel::http::Redirect> {
    sign_in.email(&form.email).redirect()
}
```

SSO goes through AuthKit, so the same callback signs everyone in. `/login?organization=org_...`,
`?connection=conn_...`, `?domain=acme.com` or `?email=dana@acme.com` choose the connection, and so
do `SignIn`'s methods in a handler of yours. An organization that requires SSO for its domain gets
it from AuthKit's own page too, by the email typed there.

## Organizations

```toml
laravel-workos = { git = "https://github.com/riseno/laravel-workos", features = ["organizations"] }
```

```rust,no_run
# #[cfg(feature = "organizations")]
# async fn example() -> laravel::Result<()> {
use laravel_organization::Organization;
use laravel_workos::WorkOSOrganization;

let acme = Organization::find_by_workos_id("org_01HXYZ").await?.expect("linked");
assert_eq!(acme.workos_id().await?.as_deref(), Some("org_01HXYZ"));
# Ok(()) }
```

- Register laravel-organization's provider too, and implement both traits for `User`.
- A WorkOS organization becomes a laravel-organization `Organization` the first time one of its
  members is known: a sign-in into it, a membership webhook, a provisioned directory user. That
  member owns it, as every organization there has an owner; its name comes from WorkOS.
- WorkOS's memberships are members, and a role slug is the configured role of that name
  (`admin` is `Role::Admin`); an unknown slug gets the lowest role, with a warning that says how to
  add it. Sign-ins and the `organization_membership.*` webhooks keep them in step, and an event
  older than what's applied is ignored.
- An owner whose WorkOS membership ends hands the organization to the member with the highest
  role; with nobody left it's trashed, and someone joining later brings it back as its owner.
  `organization.updated` renames it, and `organization.deleted` trashes it.

To choose the owner yourself, give the provider `choose_owner_using`. It's asked each time an
organization needs an owner: when it's made or brought back, with `members` the person joining, and
when its owner leaves, with the ones who stay. Return a user's key, a member or not, or `None` for
the package's choice:

```rust,no_run
# #[laravel::model::model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
# impl laravel_workos::HasWorkOSId for User {}
# #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
# #[cfg(feature = "organizations")] {
// The user WorkOS's metadata names owns the organization, else the package's choice.
let provider = laravel_workos::WorkOSServiceProvider::<User>::new()
    .choose_owner_using(|organization, _members| async move {
        let Some(email) = organization.metadata.get("owner") else {
            return Ok(None);
        };
        Ok(User::first_where(User::email.eq(email)).await?.map(|user| user.id))
    });
# }
```

## Directory Sync

```rust,no_run
# #[laravel::model::model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: i64, pub email: String, #[serde(skip)] pub password: Option<laravel::hash::PasswordHash>, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
# impl laravel_workos::HasWorkOSId for User {}
# #[cfg(feature = "organizations")] impl laravel_organization::HasOrganizations for User {}
# #[cfg(feature = "organizations")] {
let provider = laravel_workos::WorkOSServiceProvider::<User>::new()
    .group_role("IT Admins", "admin")          // with `organizations`: the first group of theirs
    .group_role("Engineering", "member")       // that a mapping names gives their role
    .delete_deprovisioned_users();             // off by default
# }
```

- `dsync.user.created` and `dsync.user.updated` provision the local user, by email, and with
  `organizations` their membership of the directory's organization, with the role of their first
  mapped group, else `member`. `dsync.group.user_added`, `user_removed`, `updated` and `deleted`
  keep their groups, and so their role, in step.
- An account that has their email already is linked only when the email is on one of the
  organization's verified domains, or the organization's directory linked it before. Otherwise one
  customer's directory could bring another company's user into its organization: the account is
  left alone, with a warning, and the event's `user_id` is `None`. Verify the domain on the WorkOS
  dashboard, or have the customer do it with `admin_portal(..).domain_verification()`. An address
  nobody has is a new account, the directory's. AuthKit sign-ins still link by the email WorkOS
  verified.
- A user who is suspended, inactive or deleted, or whose directory is deleted, is deprovisioned:
  they leave the organization, and the local user stays. With `delete_deprovisioned_users()`, a
  user the directory made is deleted; one who had an account before is kept.
- Each change is an upsert keyed by WorkOS's ids that keeps the newest data by its `updated_at`,
  so a repeated, retried or late event changes nothing.

## The Admin Portal

```rust,no_run
use laravel::http::Redirect;

pub async fn setup_sso() -> laravel::Result<Redirect> {
    let url = laravel_workos::admin_portal("org_01HXYZ").sso().return_url("/settings").await?;
    Ok(Redirect::to(url))
}
```

`.sso()`, `.directory_sync()`, `.domain_verification()`, `.audit_logs()`, `.log_streams()` or
`.certificate_renewal()`, with `.return_url(..)` and `.success_url(..)`. With `organizations`,
`admin_portal(&acme)` takes the laravel-organization `Organization`. A link works for five
minutes, so make it when the admin clicks.

## Webhooks

```rust,no_run
use laravel::event::{Event, listener};

#[listener(queued)]
pub async fn welcome(event: Event<laravel_workos::UserCreated>) -> laravel::Result<()> {
    tracing::info!(email = event.user.email, local = ?event.user_id, "a WorkOS user signed up");
    Ok(())
}
```

- `POST /workos/webhook` checks the `WorkOS-Signature` against `WORKOS_WEBHOOK_SECRET` and a
  180-second tolerance, stores the event under its id, queues `ProcessWebhook`, and answers `200`;
  a bad signature gets a `400`, and a database that can't store it a `500`, so WorkOS retries.
- `ProcessWebhook` marks the event processed in the transaction that processes it: the package's
  own syncing, then the event's Laravel event and `WebhookReceived`, whose listeners run once it
  commits. A failure rolls back, keeps the error in `workos_webhook_events.last_error`, and the
  queue tries again.
- The events: `UserCreated`, `UserUpdated`, `UserDeleted`, `MembershipCreated`,
  `MembershipUpdated`, `MembershipDeleted`, `DirectoryUserCreated`, `DirectoryUserUpdated`,
  `DirectoryUserDeleted`, `DirectoryGroupCreated`, `DirectoryGroupUpdated`, `DirectoryGroupDeleted`,
  `DirectoryUserAddedToGroup`, `DirectoryUserRemovedFromGroup`, `SessionCreated`, `SessionRevoked`,
  each with the event id, the SDK's typed data and the local `user_id`; and `WebhookReceived`,
  every event as the SDK's `EventSchema`, for the ones without a type.
- Listeners run at least once, as with Laravel's webhook packages: when one fails, the job fails,
  and its retry processes the event again and runs its listeners again. Every event carries
  WorkOS's `event_id` (`WebhookReceived` its `event.id`), the same on every retry, so a listener
  that must act once can remember it.
- `workos:prune`, daily, deletes processed events after `WORKOS_PRUNE_AFTER_DAYS` (30).

## Calling WorkOS yourself

```rust,no_run
use laravel::container::Inject;
use laravel_workos::{Error, WorkOS};

pub async fn organization_name(workos: Inject<WorkOS>) -> laravel::Result<String> {
    let organization = workos
        .client()?
        .organizations()
        .get_organization("org_01HXYZ")
        .await
        .map_err(|error| Error::from_sdk("read the organization", &error))?;
    Ok(organization.name)
}
```

`WorkOS::client()` is WorkOS's own SDK, the [`workos`](https://docs.rs/workos) crate, re-exported
as `laravel_workos::workos`, configured from the environment. It sends through Laravel's HTTP
client, so its requests log as Laravel's do, without keys, and answer to `client::fake()`.

## Testing

```rust,no_run
use laravel::testing::prelude::*;
use laravel_workos::FakeUser;

#[laravel::test]
async fn members_see_their_organization(app: Application) {
    let workos = laravel_workos::fake();

    let response = workos
        .sign_in(&app, FakeUser::new("user_01").email("dana@acme.com").organization("org_01", "admin"))
        .await;
    app.get("/dashboard").with_cookies_from(&response).await.assert_ok();

    workos.webhook("user.updated", FakeUser::new("user_01").name("Dana Scully")).send(&app).await.assert_ok();

    app.post("/logout").with_cookies_from(&response).await;
    workos.assert_session_revoked();
}
```

- `laravel_workos::fake()` makes the application's WorkOS answer from memory until the handle is
  dropped: sign-ins, refreshes, revocations, organizations (`.organization("org_01", "Acme")`
  names one, `.verified_domain("org_01", "acme.com")` verifies a domain of it) and portal links.
  Its access tokens are signed by a key of its own and checked against its JWKS, so the real
  verification runs, and its code exchange checks PKCE as WorkOS does. Nothing reaches the
  network.
- `sign_in` drives `/login` and `/authenticate` as a browser would. `webhook(..).send(&app)` posts
  a signed delivery; `.id("event_01")` delivers one event twice.
- Access tokens expire by the application's clock: `app.travel(10.minutes())` makes the next
  request refresh, `workos.revoke_sessions()` makes that refresh fail, and `workos.outage()`
  makes WorkOS unreachable.
- `sent()`, `assert_sent(|request| ..)` and `assert_not_sent` check what the application asked
  WorkOS.

## Across servers

- Sign-in state lives in the framework session, and the WorkOS tokens in `workos_sessions`, never
  in one server's memory. A refresh rewrites that row, not the framework session, so a concurrent
  request that saves the session can't put an old refresh token back; two servers refreshing at
  once get the same new tokens from AuthKit's 30-second replay grace.
- A webhook is stored once by its id, and marked processed in its processing's transaction, so
  however many deliveries and workers, it's processed once: `tests/multi_server.rs` delivers each
  of 20 events twice to each of two servers at once. A listener that fails marks it unprocessed
  again, and the next try, on whichever server, processes it.
- A new organization is made once: its link's insert waits for another server's to commit, then
  finds it. The tests sign two people into each of ten new organizations on two servers at once.

## Security

- Sign-in checks the state, in constant time, and PKCE; a state works once.
- Access tokens are checked against your environment's JWKS on every request, by WorkOS's SDK.
- Webhook signatures are checked with a 180-second tolerance, and a header with an unknown scheme
  is refused.
- The API key, the webhook secret and the cookie password show as `[redacted]` in `Debug`; tokens
  are sealed at rest and never logged; errors from WorkOS carry its message and request id, never
  the request.
- A WorkOS user is linked to an existing account only by a verified email, and never to an account
  linked to another WorkOS user. A directory's user is linked to one only on its organization's
  verified domains.
- Signing out revokes the WorkOS session.

## Configuration

| Variable | Default | |
| --- | --- | --- |
| `WORKOS_API_KEY` | | The secret key, `sk_...`; the application doesn't boot in production without it |
| `WORKOS_CLIENT_ID` | | The client ID, `client_...` |
| `WORKOS_WEBHOOK_SECRET` | | The webhook endpoint's secret |
| `WORKOS_REDIRECT_URL` | `/authenticate` on `APP_URL` | Where AuthKit sends users back |
| `WORKOS_COOKIE_PASSWORD` | derived from `APP_KEY` | 64 hexadecimal characters that seal the tokens |
| `WORKOS_WEBHOOK_TOLERANCE` | `180` | Seconds a webhook signature stays valid |
| `WORKOS_PRUNE_AFTER_DAYS` | `30` | Days `workos:prune` keeps processed webhooks |

## Limits

- Pass 1, not on crates.io; tested against the fake and WorkOS's documented payloads, not a live
  environment yet.
- SSO goes through AuthKit; the standalone SSO API's flow isn't wrapped.
- Rotating `APP_KEY` signs WorkOS users out, unless `WORKOS_COOKIE_PASSWORD` is set.
- The default `sync_from_workos` writes the users table directly, so it dispatches no model events.
- Listeners run after the processing commits, from memory: a worker killed in between loses their
  run, as with any work after a commit.
- SQLite has one writer: a sign-in that loses to other writes three times in a row fails with a
  `500`, and the person signs in again. PostgreSQL and MySQL wait instead.

## License

MIT
