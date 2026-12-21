# API reference

Every public item of `laravel_workos`, one line each. `use laravel_workos::prelude::*;` imports the
traits and the common types. Methods return `laravel::Result`; a failure carries an
[`Error`](#errors) with its HTTP status.

## Setup

| Item | Signature | Does |
| --- | --- | --- |
| `WorkOSServiceProvider<U>` | `::<User>::new()` | Registers the configuration, the routes, `ValidateSessionWithWorkOS` on `web`, the migrations, `ProcessWebhook`, and `workos:prune` daily on one runner |
| | `.group_role(group, role)` | With `organizations`: a Directory Sync group's name, and the laravel-organization role its members get; the first mapping that names a group of theirs decides, whatever its case, else `member`. With mappings, the directory decides the roles of the people it provisions; without, it adds them as `member` and never changes a role. A role that isn't configured, or `owner`, stops the application from booting |
| | `.choose_owner_using(\|organization, members\| async { .. })` | With `organizations`: who owns a WorkOS organization's `Organization`, each time it needs an owner: made or brought back (`members`: the person joining), or its owner leaving (`members`: the ones who stay). `organization` is the `workos::Organization`, `members` laravel-organization's `Member`s; return a user's key, the model's (`u64` or `i64`) or a member's `user_id`, a member or not, or `None` for the package's choice. A key with no user is `Error::InvalidConfig` |
| | `.delete_deprovisioned_users()` | Delete a deprovisioned user Directory Sync made, unless they own or belong to another organization; off by default |
| | `.without_webhooks()` | No `/workos/webhook` route, and production boots without `WORKOS_WEBHOOK_SECRET`; for applications that only sign users in. Directory Sync, and organizations' changes between sign-ins, need webhooks |
| `HasWorkOSId` | `impl HasWorkOSId for User {}` | The user as WorkOS knows them; its key is a `UserKey`. With `organizations`, the user implements laravel-organization's `HasOrganizations` too |
| | `.workos_id() -> Option<String>` | The `workos_id` column |
| | `User::find_by_workos_id(id) -> Option<User>` | By that column |
| | `User::create_from_workos(&Profile) -> User` | Makes the user for someone no account here is: by default, writes `workos_id`, `email`, `name`, `first_name`, `last_name`, `avatar` and `email_verified_at`, the ones the model has, to the table directly, so no model events; override it with `create!` for them. A required column it can't fill is `Error::UserModel` |
| | `user.update_from_workos(&Profile) -> User` | Brings up to date the account the package found: by `workos_id`, else by a verified email of an account whose own `email_verified_at` is set, compared exactly but for case. By default writes the same columns; override it with `update!` for model events |
| | | Whatever those two write, the package then sets `workos_id` (the link) and `email_verified_at` as WorkOS verified the account's address |
| `Profile` | `id, email, email_verified, first_name, last_name, avatar`; `.name()` | A person as WorkOS describes them; `id` is `None` for a directory's user who hasn't signed in |
| `UserKey` | `u64`, `i64`; `.to_i64()`, `from_i64(key)` | A user model's key, which the package keeps as an `i64` |
| `WorkOSConfig` | section | `api_key`, `client_id`, `redirect_url`, `webhook_secret`, `cookie_password`, `webhook_tolerance`, `prune_after_days`; `Debug` redacts the secrets |

`with_auth` must call `.discover("laravel_workos")` for `Authenticate` to send guests to `/login`.

## Routes

| Route | Handler | Does |
| --- | --- | --- |
| `GET /login` | `login` | Redirects to AuthKit with a new state and PKCE challenge, kept in the session. Reads nothing from the query string, so a link can't choose the SSO. Marked `#[laravel::auth::page(login)]`. A signed-in user goes to the intended page, else home, with the `status` flash "You're signed in already." |
| `GET /register` | `register` | AuthKit's sign-up screen (`screen_hint=sign-up`); a signed-in user as on `/login` |
| `GET /authenticate`, or `WORKOS_REDIRECT_URL`'s path | `authenticate::<U>` | Checks the state in constant time, exchanges the code with the verifier, the user's IP and user agent, checks the access token against the JWKS, syncs the user and, with `organizations`, their membership, logs them in, stores the session, redirects to the intended page, else `/`. A sign-in it refuses after the exchange revokes that WorkOS session |
| `POST /logout` | `logout::<U>` | Revokes the WorkOS session, logs out, redirects to WorkOS's logout URL with `return_to` the home page |
| `POST /workos/webhook` (no session, no CSRF), unless `without_webhooks()` | `webhook` | Verifies `WorkOS-Signature`, stores the event once, queues `ProcessWebhook` unless processed, answers `{"received": true}` |

Redirects out of the application answer an Inertia visit with `409` and `X-Inertia-Location`.

## Signing in and the session

| Item | Signature | Does |
| --- | --- | --- |
| `SignIn` | extractor | A sign-in through AuthKit |
| | `.organization(id)`, `.connection(id)`, `.domain(domain)`, `.email(address)`, `.sign_up()` | Choose SSO, fill the email, or open sign-up; `.email` also hints its domain. Choose SSO in a `POST` handler, which the CSRF check guards |
| | `.redirect() -> Redirect` | Keep the state and verifier in the session and redirect; fails without a session (`web` routes only) |
| `ValidateSessionWithWorkOS` | middleware, in `web` | For a request whose session has a WorkOS session: check the access token against the JWKS, refresh it once expired by the application's clock, keep the new tokens; on a session that ended (a refused refresh, a revoked or missing row, tokens that don't verify or unseal) invalidate the framework session. WorkOS unreachable, for a refresh or for its JWKS, is a `502`, not a sign-out |
| `WorkOSSession` | extractor | `session_id`, `user` (`workos::User`), `organization_id`, `role`, `permissions`, `impersonator`; a guest gets `Authenticated`'s answer, and a user signed in another way `Error::NoWorkOSSession` |
| | `.can(permission) -> bool` | The access token carries it |
| | `.organization() -> Option<Organization>` | With `organizations`: the laravel-organization one |

## Organizations (feature `organizations`)

| Item | Signature | Does |
| --- | --- | --- |
| `WorkOSOrganization` | trait, for `laravel_organization::Organization` | |
| | `.workos_id() -> Option<String>` | Its WorkOS organization |
| | `Organization::find_by_workos_id(id) -> Option<Organization>` | The one linked to it |
| Sign-in into an organization | | Creates and links the organization the first time (name from WorkOS, the member as owner, or the user `choose_owner_using` chooses), then makes the member's role the session's, unless a directory decides it |
| `organization_membership.*` | | Active membership: member with the role of that name, unless a directory decides it; pending, inactive or deleted: not a member. Data older than what's applied is ignored |
| A member's role | | One source: with `group_role` mappings, a member whom a directory of the organization provisions has their groups' role; everyone else, and everyone without mappings, their WorkOS role |
| An owner leaving | | Hands it to the user `choose_owner_using` chooses, else the member with the highest role; nobody left trashes it; a later joiner restores it as owner, or the user `choose_owner_using` chooses |
| `organization.updated`, `organization.deleted` | | Rename; trash |

A role slug that laravel-organization doesn't list is its lowest role, with a warning; `owner` is
never given by a slug.

## Directory Sync

| Event | Does |
| --- | --- |
| `dsync.user.created`, `dsync.user.updated` (active) | Provision: the local user (`create_from_workos` or `update_from_workos`) through the directory user's link, else by email; with `organizations`, join the directory's organization with the groups' role, or, without mappings, as `member`, keeping the role of someone who's a member already. A new link only when the email is on one of the organization's verified domains (`verified` or `legacy_verified`, the whole domain, any case), or the organization's directory linked the account before; and to an existing account only when its own `email_verified_at` is set. Otherwise skipped with a warning, and `user_id` is `None`. A linked account is updated whatever its verification is now, but keeps its address, with a warning, when the new one is outside the verified domains or another account has it; `email_verified_at` is set only for an address on them |
| `dsync.user.updated` (suspended, inactive), `dsync.user.deleted` | Deprovision, through the directory user's link: leave the organization; delete the user only with `delete_deprovisioned_users()`, when the directory made them and they own and belong to no other organization |
| `dsync.group.user_added`, `dsync.group.user_removed` | Membership of the group as of the event's time; with mappings, the role again |
| `dsync.group.updated`, `dsync.group.deleted` | The group's name, or nobody in it; with mappings, its members' roles again |
| `dsync.deleted` | Deprovision every user of the directory |

Rows: `workos_directory_users` (keyed by the directory user's id, newest `updated_at` wins) and
`workos_directory_group_users` (keyed by group and user, newest event wins).

## Webhooks and events

| Item | Fields | From |
| --- | --- | --- |
| `UserCreated`, `UserUpdated`, `UserDeleted` | `event_id`, `user: workos::User`, `user_id` | `user.*`; `updated` updates the local user unless newer data is applied, `deleted` ends their sessions |
| `MembershipCreated`, `MembershipUpdated`, `MembershipDeleted` | `event_id`, `membership`, `user_id` | `organization_membership.*` |
| `DirectoryUserCreated`, `DirectoryUserUpdated`, `DirectoryUserDeleted` | `event_id`, `directory_user`, `user_id` | `dsync.user.*` |
| `DirectoryGroupCreated`, `DirectoryGroupUpdated`, `DirectoryGroupDeleted` | `event_id`, `group` | `dsync.group.*` |
| `DirectoryUserAddedToGroup`, `DirectoryUserRemovedFromGroup` | `event_id`, `directory_user`, `group`, `user_id` | `dsync.group.user_added`, `user_removed` |
| `SessionCreated`, `SessionRevoked` | `event_id`, `session`, `user_id` | `session.*`; `revoked` ends the local session |
| `AuthenticationFactorCreated`, `AuthenticationFactorDeleted`, `AuthenticationFactorVerified` | `event_id`, `factor: workos::AuthenticationFactor`, `user_id` | `authentication_factor.*` |
| `WebhookReceived` | `event: workos::EventSchema` | Every event |
| `ProcessWebhook` | job `{ id }`, 5 tries, backoff 10 s, 1 min, 5 min, 30 min | Marks the event processed in the transaction that processes it; listeners run after it commits. A listener that fails marks it unprocessed again, so the retry processes it and runs its listeners again: at least once |

`user_id` is the local user's key, when the person has one. `event_id` is the same on every retry,
for a listener that must act once to remember. Every event derives `Event` and
`Queueable`, so `#[listener(queued)]` works. Directory Sync's events that leave out fields the
SDK's types require (an envelope's `object`, a directory user's or group's `object` and
`raw_attributes`), as WorkOS's documented examples do, are filled with neutral values first; the
other events come complete from WorkOS, as the staging run found. Data the SDK can't read is
`Error::InvalidWebhook`, naming the field. On the `sync` queue the
delivery runs the job, so a failing listener makes the delivery a `500`.

## The Admin Portal

| Item | Signature | Does |
| --- | --- | --- |
| `admin_portal(&workos) -> AdminPortal` | the signed-in `WorkOSSession` | Start a link for the session's own organization; awaiting it is `Error::NotAdmin` unless the session's WorkOS role is `admin` |
| `AdminPortal` | `.sso()`, `.directory_sync()`, `.domain_verification()`, `.audit_logs()`, `.log_streams()`, `.certificate_renewal()` | What it's for |
| `PortalLink` | `.return_url(url)`, `.success_url(url)`; await for `String` | Paths are made absolute on `APP_URL`; a link lasts five minutes |

A link for another organization comes from the SDK, `WorkOS::client()?.admin_portal()`, which
checks nothing.

## WorkOS itself

| Item | Signature | Does |
| --- | --- | --- |
| `WorkOS` | service (`Inject<WorkOS>`, `WorkOS::current()`) | |
| | `.client() -> workos::Client` | The SDK's client from the environment, through Laravel's HTTP client; the fake's under `fake()`. It checks nothing about who's asking |
| | `.config() -> &WorkOSConfig` | Its settings |
| `workos` | re-export | The `workos` crate |

## Testing

| Item | Signature | Does |
| --- | --- | --- |
| `fake() -> WorkOSFake` | in an application's context | WorkOS from memory until the handle drops; its own signing key and JWKS; checks PKCE, single-use codes and refresh tokens. Panics with `APP_ENV=production` |
| `WorkOSFake` | `.organization(id, name)` | Name an organization for `get_organization` |
| | `.verified_domain(id, domain)` | Give it a verified domain, on which Directory Sync links existing accounts |
| | `.sign_in(&app, FakeUser) -> FakeSignIn` | `/login`, then the callback with a code for the user; await it for the callback's `TestResponse` |
| | `.webhook(event, data) -> FakeWebhook` | A delivery; `data` is a `FakeUser`, one of the builders below, or JSON. A membership webhook it sends changes the user at WorkOS: the next refresh carries the new role, or is refused once the membership ends |
| | `.revoke_sessions()` | The next refresh fails, as a session ended at WorkOS |
| | `.outage()`, `.recover()` | Every request gets a `503` until `recover`: refreshes fail with a `502`, and nobody is signed out |
| | `.sent()`, `.assert_sent(..)`, `.assert_not_sent(..)`, `.assert_session_revoked()` | What the application asked WorkOS |
| `FakeSignIn` | `.with_cookies_from(&response)`; await for `TestResponse` | Signs in from the browser that got `response`, so a guest lands on the page they wanted |
| `FakeUser` | `::new(id)`, `.email(..)`, `.unverified_email(..)`, `.name(..)`, `.avatar(..)`, `.organization(id, role)`, `.permissions([..])`, `.session(id)`; `Into<serde_json::Value>` | A WorkOS user, for sign-ins and `user.*`; `{id}@example.com`, verified, by default. It's the whole user: change one and send it again |
| `FakeMembership` | `::new(user, organization)`, `.role(slug)`, `.pending()`, `.inactive()` | `organization_membership.*`; active `member` by default |
| `FakeDirectoryUser` | `::new(id)`, `.email(..)`, `.name(..)`, `.organization(id)`, `.directory(id)`, `.suspended()` | `dsync.user.*`; active, `{id}@example.com`, in `directory_fake` of `org_fake`, by default |
| `FakeGroup` | `::new(id, name)`, `.organization(id)`, `.directory(id)`, `.member(FakeDirectoryUser) -> Value` | `dsync.group.*`; `.member(..)` is `dsync.group.user_added`'s and `user_removed`'s data |
| `FakeDirectory` | `::new(id, organization)` | `dsync.deleted` |
| `FakeOrganization` | `::new(id, name)` | `organization.updated`, `organization.deleted` |
| `FakeSession` | `::new(id, user)`, `.organization(id)` | `session.created`, `session.revoked` |
| `FakeWebhook` | `.id(id)`, `.signed_ago(age)`, `.signed_with(secret)`, `.body()`, `.send(&app)` | Signed when sent, by the application's clock, with `WORKOS_WEBHOOK_SECRET`, or the fake's own secret while that's unset; `signed_ago` and `signed_with` make deliveries the route refuses |
| `FakeRequest` | `method`, `path`, `query`, `body` | A recorded request |

## Commands

| Command | Does |
| --- | --- |
| `workos:prune` | Deletes processed webhook events received more than `WORKOS_PRUNE_AFTER_DAYS` ago, and WorkOS sessions not refreshed for the framework session's lifetime plus seven days; scheduled daily |

## Tables

| Table | Key | Holds |
| --- | --- | --- |
| `workos_sessions` | `id` (WorkOS session) | `user_id`, `workos_user_id`, `organization_id`, sealed `tokens` |
| `workos_webhook_events` | `id` (WorkOS event) | `event`, `payload`, `received_at`, `processed_at`, `last_error` |
| `workos_organizations` | `workos_id` | `organization_id` (unique), `name` |
| `workos_memberships` | `organization_id`, `user_id` (WorkOS ids) | `role`, `active`, `synced_at` |
| `workos_directory_users` | `id` | `directory_id`, `organization_id`, `user_id`, `email`, `state`, `created_user`, `synced_at` |
| `workos_directory_group_users` | `group_id`, `directory_user_id` | `directory_id`, `group_name`, `member`, `synced_at` |
| `workos_users` | `id` (WorkOS user) | `synced_at`, the `updated_at` of the data last applied to their local user |

The migrations are named `0001_01_02_1000xx`, after the framework's and laravel-organization's.

## Configuration

| Variable | Default | |
| --- | --- | --- |
| `WORKOS_API_KEY` | | The secret key, `sk_...`, on the API Keys page; required in production |
| `WORKOS_CLIENT_ID` | | The client ID, `client_...`, on the API Keys page; required in production |
| `WORKOS_WEBHOOK_SECRET` | | The webhook endpoint's secret, on the Webhooks page; required in production, unless `.without_webhooks()` |
| `WORKOS_REDIRECT_URL` | `/authenticate` on `APP_URL` | A path or a URL; the callback route takes its path. One that's neither stops the boot |
| `WORKOS_COOKIE_PASSWORD` | SHA-256 of `APP_KEY` | 64 hexadecimal characters, checked at boot |
| `WORKOS_WEBHOOK_TOLERANCE` | `180` | Seconds |
| `WORKOS_PRUNE_AFTER_DAYS` | `30` | Days |

## Errors

| Variant | Status | When |
| --- | --- | --- |
| `NotConfigured(variable)` | 500 | A key is unset; names it and where to find it |
| `InvalidConfig(message)` | 500 | A setting can't work, as a short cookie password or an unknown `group_role` role |
| `InvalidState` | 403 | A callback this browser didn't start, or already used |
| `SignInFailed(description)` | 403 | AuthKit sent an error back, as a cancelled sign-in |
| `WorkOS(message)` | 502 | WorkOS refused or couldn't be reached; its status, code, message and request id |
| `InvalidSignature(reason)` | 400 | A webhook signature that doesn't verify: check `WORKOS_WEBHOOK_SECRET` |
| `StaleSignature(seconds)` | 400 | A webhook signed further from the server's clock than `WORKOS_WEBHOOK_TOLERANCE`: check the clock and the tolerance; a replayed delivery is refused on purpose |
| `InvalidWebhook(reason)` | 400 | A webhook body that isn't an event, or data the SDK can't read, naming the field |
| `NoWorkOSSession` | 403 | A `WorkOSSession` page opened by a user signed in another way: sign out, then sign in through WorkOS |
| `NotAdmin` | 403 | An Admin Portal link for a session that isn't an admin of a WorkOS organization |
| `AccountExists(email)` | 403 | A sign-in whose email an unlinkable account has: its address isn't verified, here or at WorkOS, or another WorkOS user has it. A `403`, so the error page shows its message |
| `UserModel(message)` | 500 | A user model whose required column WorkOS can't fill |
| `Error::from_sdk(context, &workos::Error) -> Error` | | The SDK's errors as `WorkOS(..)`, without their requests |
