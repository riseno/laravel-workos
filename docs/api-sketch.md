# laravel-workos: the API, drafted before the code

The design of pass 1, written before any of it existed. **It is the pre-code design, not the API as
shipped:** the security review, the dogfood test and the staging run changed it, and "Changed while
building" at the end says where. Where the two differ, the shipped API is in [`api.md`](api.md) and
the [README](../README.md), whose examples are compiled. This page keeps the reasoning behind each
choice: everything a developer touches is here, with the reason for it.

## The shape of it

WorkOS for a Laravel Rust app is four jobs: sign people in through AuthKit and keep their session
valid, keep local data in step with WorkOS (users, organizations, directories), take WorkOS's
webhooks safely, and let tests do all of it without WorkOS. The package is the Laravel glue around
WorkOS's own Rust SDK, the `workos` crate, which does the protocol: AuthKit URLs and PKCE, the code
exchange, sealed sessions checked against the environment's JWKS, refresh, sign-out URLs, webhook
signatures and the Admin Portal.

Concepts a developer meets, and nothing else:

| Concept | What it is | Laravel counterpart |
| --- | --- | --- |
| `WorkOSServiceProvider::<User>` | Registers everything: config, routes, middleware, migrations, the job, the command | `WorkOSServiceProvider` (workos-php-laravel) |
| `HasWorkOSId` | The local user's link to the WorkOS user, by a `workos_id` column | the starter kit's `workos_id` column |
| The routes | `/login`, `/register`, `/authenticate`, `/logout`, `/workos/webhook` | the starter kit's `routes/auth.php` |
| `ValidateSessionWithWorkOS` | Keeps the WorkOS session valid, refreshing it | `ValidateSessionWithWorkOS` |
| `WorkOSSession` | The signed-in WorkOS user, organization, role, permissions | `Authenticated<User>` for WorkOS |
| Events | `UserCreated`, `MembershipUpdated`, `DirectoryUserDeleted`, ... and `WebhookReceived` | Cashier's `WebhookReceived` |
| `admin_portal(org)` | A portal link in one line | `WorkOS::portal()->generateLink(..)` |
| `fake()` | WorkOS for tests: sign in, send webhooks, assert calls | `Mail::fake()` |

## Setup

```rust
// src/app.rs
use laravel_workos::WorkOSServiceProvider;

Application::configure()
    .with_providers(|providers| {
        providers.add(WorkOSServiceProvider::<User>::new());
    })
    .with_auth(|auth, _| {
        // The package marks its `/login` route as the login page, for `Authenticate`.
        auth.session::<model::Users<User>>().discover("laravel_workos");
    })
```

```rust
// src/models/user.rs
impl laravel_workos::HasWorkOSId for User {}
```

```ini
WORKOS_API_KEY=sk_test_...
WORKOS_CLIENT_ID=client_...
WORKOS_WEBHOOK_SECRET=...      # the webhook endpoint's secret, for /workos/webhook
# optional
WORKOS_REDIRECT_URL=           # default: APP_URL + /authenticate
WORKOS_COOKIE_PASSWORD=        # 64 hex characters; default: derived from APP_KEY
WORKOS_WEBHOOK_TOLERANCE=180   # seconds a signature stays valid
WORKOS_PRUNE_AFTER_DAYS=30     # processed webhooks kept this long
```

The users table gains `workos_id` (nullable, unique) and `avatar` (nullable), and its `password`
becomes nullable, as Laravel's WorkOS starter kit has it. The package's own tables come with
`migrate`.

Why a provider generic over `User`: the callback logs the user in with `Auth<User>`, and Directory
Sync creates users, so the package needs the type, as laravel-organization's provider does. Why
`discover("laravel_workos")`: a package can't mark the login page itself; only the app's
`with_auth` can, and that one call makes `Authenticate` send guests to AuthKit.

## Signing in

```rust
// Links: the routes are the package's handlers.
route!(laravel_workos::login)?                 // GET /login -> AuthKit
route!(laravel_workos::register)?              // GET /register -> AuthKit's sign-up screen
// <form method="POST" action="/logout">       // POST /logout

// SSO for an organization that requires it, by organization, connection or email domain:
//   /login?organization=org_01H...   /login?connection=conn_01H...   /login?email=dana@acme.com
pub async fn sso(sign_in: SignIn, Valid(form): Valid<WorkEmail>) -> laravel::Result<Redirect> {
    sign_in.email(&form.email).redirect()                            // login hint + domain hint
}
```

- `GET /login` makes a PKCE pair and a state, keeps them in the session, and redirects to AuthKit
  (an Inertia visit gets a `409` with `X-Inertia-Location`, as social login does).
- `GET /authenticate` checks the state, exchanges the code with the verifier, finds or creates the
  local user (`HasWorkOSId::sync_from_workos`), logs them in, stores the WorkOS session, syncs the
  organization (with `organizations`), and redirects to the intended page, else `/`.
- `POST /logout` revokes the WorkOS session through the API, logs the user out, and redirects to
  WorkOS's logout URL, which ends AuthKit's own session and comes back to the app.
- Sign-up, password reset and email verification are AuthKit's hosted pages: `/register` opens
  sign-up, AuthKit's sign-in page links to password reset, and AuthKit verifies emails before it
  sends the user back.

`SignIn` is an extractor, as Laravel's `AuthKitLoginRequest` is a request: `.organization(id)`,
`.connection(id)`, `.domain(domain)`, `.email(address)`, `.sign_up()`, then `.redirect()`. It reads
the same hints from the query string, so the routes are one line of it. SSO goes through
AuthKit (its `organization_id`, `connection_id` and `domain_hint` parameters), so one callback
serves passwords, social providers, magic links and SSO.

## The session

```rust
// The provider appends ValidateSessionWithWorkOS to the `web` group, so nothing to add.
pub async fn dashboard(user: Authenticated<User>, workos: WorkOSSession) -> String {
    format!("{} in {:?} as {:?}", user.name, workos.organization_id, workos.role)
}

workos.user                          // workos::User, as WorkOS has it
workos.organization_id               // Option<String>, the session's organization
workos.role                          // Option<String>, the role slug there
workos.permissions                   // Vec<String>
workos.can("posts:create")           // bool
workos.organization().await?         // Option<laravel_organization::Organization>, with `organizations`
```

- The WorkOS session lives in a `workos_sessions` row (the tokens, sealed with the cookie
  password); the framework session holds only its id. A refresh rewrites the row, never the
  framework session, so a concurrent request that saves the framework session can't put an old
  refresh token back. AuthKit's 30-second replay grace makes two servers refreshing at once get
  the same tokens.
- Each request with a WorkOS session checks the access token against the JWKS (the SDK's
  `SessionManager::authenticate`); an expired one is refreshed; a revoked or invalid one logs the
  user out, so `Authenticate` sends them to sign in again.
- `WorkOSSession` answers like `Authenticated`: a guest, or a user without a WorkOS session, gets
  the login redirect or a `401`.

## The local user

```rust
pub trait HasWorkOSId: Authenticatable + Model {
    fn workos_id(&self) -> Option<String>;                               // the `workos_id` column
    async fn find_by_workos_id(id: &str) -> laravel::Result<Option<Self>>;
    async fn sync_from_workos(profile: &Profile) -> laravel::Result<Self>; // override to customize
}
```

`sync_from_workos` finds the user by `workos_id`, else by email when WorkOS says it's verified
(and links them), else creates them; then it writes the columns the model has among `workos_id`,
`email`, `name`, `first_name`, `last_name`, `avatar` and `email_verified_at`. Directory Sync calls
the same method, with `profile.id` `None` until the person signs in. `Profile` is the person as
WorkOS describes them: `id`, `email`, `email_verified`, `first_name`, `last_name`, `avatar`, and
`name()`.

## Organizations (feature `organizations`)

```rust
WorkOSServiceProvider::<User>::new()                         // needs `impl HasOrganizations for User`
    .group_role("Engineering", "admin")                      // directory group -> role, first match wins
    .delete_deprovisioned_users()                            // off by default

Organization::find_by_workos_id("org_01H...").await?        // trait WorkOSOrganization
acme.workos_id().await?                                     // Option<String>
```

- A WorkOS organization is a laravel-organization `Organization`, linked in `workos_organizations`.
  It's created the first time a member of it is known (a sign-in into it, a membership webhook for a
  local user, a provisioned directory user), with that member as its owner, since every
  organization there has one.
- WorkOS memberships and their role slugs are members and roles, matched by name (`admin` is
  `Role::Admin`, a custom slug the configured role of that name; an unknown slug is the lowest role,
  with a warning). Sign-in and the `organization_membership.*` webhooks keep them in step; an event
  older than the state already applied is ignored.
- Without the feature none of this exists, and the package works on its own.

## Directory Sync

- `dsync.user.created`/`updated` provision the local user (`sync_from_workos`) and, with
  `organizations`, their membership, with the role of their first mapped group. Inactive,
  suspended or deleted users, and a deleted directory, are deprovisioned: the membership goes; the
  local user stays unless `.delete_deprovisioned_users()` is on and the directory created them.
- `dsync.group.user_added`/`removed`, `dsync.group.updated`/`deleted` keep the user's groups, and so
  their role, in step.
- Every change is an upsert keyed by WorkOS's ids that ignores data older than what's stored, so a
  retried, duplicated or late event changes nothing.

## Webhooks

```rust
// POST /workos/webhook, outside the session and CSRF: verified, stored once, queued.
#[listener]
pub async fn welcome(event: Event<laravel_workos::UserCreated>) -> laravel::Result<()> { .. }
```

- The route checks `WorkOS-Signature` with `WORKOS_WEBHOOK_SECRET` and the tolerance (`400`
  otherwise), stores the event under its id with an insert that ignores a duplicate, and queues
  `ProcessWebhook` unless it's processed already. `200` once stored; `500` if it can't be stored,
  so WorkOS sends it again.
- `ProcessWebhook` claims the event with a conditional update (a lease), so one worker processes it
  however many deliveries and workers there are; it syncs, then dispatches the typed event and
  `WebhookReceived`, then marks it processed. A failure clears the lease and the queue retries it.
- Typed events: `UserCreated`, `UserUpdated`, `UserDeleted`, `MembershipCreated`,
  `MembershipUpdated`, `MembershipDeleted`, `DirectoryUserCreated`, `DirectoryUserUpdated`,
  `DirectoryUserDeleted`, `DirectoryGroupCreated`, `DirectoryGroupUpdated`,
  `DirectoryGroupDeleted`, `DirectoryUserAddedToGroup`, `DirectoryUserRemovedFromGroup`,
  `SessionCreated`, `SessionRevoked`; each holds the event id, the SDK's typed data, and the local
  `user_id` when the person is known. `WebhookReceived` carries every event as the SDK's
  `EventSchema`.
- `session.revoked` ends the local session at its next request.
- `workos:prune` (daily) deletes processed events after `WORKOS_PRUNE_AFTER_DAYS` and sessions
  nobody has used for longer than the framework session could live.

## The Admin Portal

```rust
let url = laravel_workos::admin_portal("org_01H...").sso().await?;
let url = laravel_workos::admin_portal(&acme).directory_sync().return_url("/settings").await?;
Ok(Redirect::to(url))
```

`.sso()`, `.directory_sync()`, `.domain_verification()`, `.audit_logs()`, `.log_streams()`,
`.certificate_renewal()`; `.return_url(..)` and `.success_url(..)` take paths or URLs. With
`organizations`, a laravel-organization `Organization` works in place of its WorkOS id.

## Everything else

```rust
pub async fn show(workos: Inject<WorkOS>) -> laravel::Result<..> {
    let organization = workos.client()?.organizations().get_organization("org_01H...").await?;
}
```

`WorkOS::client()` is the SDK's `workos::Client`, configured from the environment, sending through
the framework's HTTP client (so its logs, tracing and `client::fake()` apply).

## Testing

```rust
let workos = laravel_workos::fake();

let response = workos
    .sign_in(&app, FakeUser::new("user_01").email("dana@example.com").organization("org_01", "admin"))
    .await;
app.get("/dashboard").with_cookies_from(&response).await.assert_ok();

workos.webhook("user.updated", FakeUser::new("user_01").email("dana@new.example")).send(&app).await.assert_ok();
app.post("/logout").with_cookies_from(&response).await;
workos.assert_session_revoked();
workos.assert_sent(|request| request.path == "/portal/generate_link");
```

- `fake()` makes the application's WorkOS client answer from memory: sign-ins with access tokens
  signed by the fake's own key and served from its JWKS (so the real verification runs), refreshes,
  revocations, organizations and portal links. Nothing reaches the network.
- `sign_in` drives `/login` and `/authenticate` as a browser would; `webhook(..).send(&app)` posts
  a correctly signed delivery; `.id(..)` fixes the event id, to deliver one event twice.
- `revoke_sessions()` makes the next refresh fail, as a session ended at WorkOS does.
- Access tokens expire by the application's clock, so `app.travel(10.minutes())` makes the next
  request refresh.

## Errors

One `laravel_workos::Error`, with statuses: not configured (`500`, naming the variable to set),
a sign-in state that doesn't match (`403`, "sign in again"), a cancelled sign-in (`403`), WorkOS
refusing or unreachable (`502`, with WorkOS's message and request id, never a key or token), a bad
webhook signature (`400`), an organization not linked to WorkOS (`422`). Keys, the cookie password
and tokens never appear in `Debug`, logs or errors.

## Changed while building

- `sign_in()` became the `SignIn` extractor: the redirect needs the request's session, which an
  extractor has and a free function doesn't, and it matches `AuthKitLoginRequest`.
- `Error::AccountExists` (409) was added for a sign-in whose email an account it can't take has,
  instead of the database's unique-index error.
- `Error::from_sdk` is public, for code that calls the SDK through `WorkOS::client()`.
- The fake gained `.organization(id, name)`, for the organization names that `get_organization`
  answers, and `FakeRequest`, the type `sent()` returns.
- After the security review: `admin_portal` takes the signed-in `WorkOSSession`, and links only
  for an admin of its organization (`Error::NotAdmin`, which replaced `NotLinked`; the
  `PortalOrganization` forms went). `SignIn` reads no SSO hints from the query string. A
  `workos_users` table keeps each WorkOS user's last applied `updated_at`.
- After the dogfood test: `HasWorkOSId::sync_from_workos` became `create_from_workos` and
  `update_from_workos`, which only write, so the package keeps choosing the account and its link.
  `AccountExists` became a `403`; `NoWorkOSSession` and `StaleSignature` were added;
  `without_webhooks()` and `FakeSignIn`, `FakeMembership`, `FakeDirectoryUser`, `FakeGroup`,
  `FakeDirectory`, `FakeOrganization` and `FakeSession` too. `choose_owner_using` takes any
  `UserKey`.
- After the staging run: the callback revokes the WorkOS session of a sign-in it refuses after the
  code exchange, as AuthKit otherwise keeps signing the browser back in as that person. The
  fake's memberships, sessions and tokens follow WorkOS's real payloads and claims (`client_id`,
  `roles`, `jti`, an `iss` naming the client), and `jobs::complete` fills only Directory Sync's
  events. `tests/live.rs` holds the staging checks, ignored unless asked for.

## Left out of 0.1.0, on purpose

- The SSO API's own flow (`/sso/authorize` and profiles): AuthKit covers SSO with one callback.
- Organization switching inside a session, impersonation tools, MFA and custom sign-in UIs
  (`authenticate_with_password` and friends); the SDK is there for them through `WorkOS::client()`.
- Events API polling as an alternative to webhooks.
