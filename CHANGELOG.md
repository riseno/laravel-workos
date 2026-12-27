# Changelog

## 0.4.0

Released on 2026-12-27.

Supports Laravel Rust 0.7.0, which it now requires (`laravel-rust-core` and `laravel-rust-http`
`=0.7.0` too), with laravel-organization 0.6 for the `organizations` feature. 0.3 stays on Laravel
Rust 0.5. No public API or table changed, and nothing else was forced: the 0.6 and 0.7 breaks don't
touch the crate.

### Upgrading

Move your app to Laravel Rust 0.7, following its
[upgrade guide](https://github.com/laravel/rust/blob/v0.7.0/docs/upgrade.md) for 0.6 and 0.7, and
to laravel-organization 0.6 if you use it.

## 0.3.0

Released on 2026-12-23.

Supports Laravel Rust 0.5.0, which it now requires (`laravel-rust-core` and `laravel-rust-http`
`=0.5.0` too), with laravel-organization 0.5 for the `organizations` feature. 0.2.x stays on
Laravel Rust 0.4 and laravel-organization 0.3. No public API changed, and nothing else was forced:
the 0.5.0 breaks don't touch the crate.

### Changed

- Laravel Rust 0.5.0 runs a write outside a transaction again after a dropped connection. The
  crate's such writes (session upserts, refreshes and deletes, and marking a webhook event
  processed or failed) set the same values again, so a repeat is harmless; every sync is inside
  `transaction_with_attempts`, as before.

## 0.2.1

Released on 2026-12-21.

Moves to the `workos` crate 4.1, and adds the events its 4.1 reads. No public API changed
incompatibly.

### Added

- `AuthenticationFactorCreated`, `AuthenticationFactorDeleted` and `AuthenticationFactorVerified`,
  from WorkOS's `authentication_factor.*` webhooks, each with the event id, the SDK's
  `AuthenticationFactor` (with 4.1's `last_verified_at`) and the local `user_id`.

### Changed

- Needs `workos` 4.1 (4.1.0 adds Keycloak and Authentik SSO connection types, Authentik SCIM
  directories, MFA `last_verified_at` and the `authentication_factor.*` events). It changes the
  types of `IssuerTrust.type` and `ConnectedAccount.state_reason`, which the package doesn't use.
  `workos::` types returned by `WorkOS::client()` are 4.1's: a match over `ConnectionType` or
  `DirectoryType` in your own code needs the new variants.
- Since `workos` 4.0.1 the SDK checks TLS against the operating system's trust store, so a
  container image needs `ca-certificates` (the Installation section says so). The package's
  requests go through the framework's client and don't hit the SDK's panic, so it adds no boot
  check.

## 0.2.0

Support for Laravel Rust 0.4.0 (and laravel-organization 0.3 for the `organizations` feature).
0.1 is for Laravel Rust 0.3. No public API changed.

### Changed

- Needs `laravel-rust`, `laravel-rust-core` and `laravel-rust-http` `=0.4.0`. The package still
  reaches four doc-hidden items that `laravel` has no equivalent of: `container::built` (a
  synchronous service lookup, for `fake()`), `clock::system_now` (`laravel::now()` panics outside
  the application, where the fake's own unit tests run), `model::__delete` (a delete that runs the
  model's hooks, for any `U: Model`) and `auth::unauthenticated` (the guest's redirect).
- Laravel Rust 0.4.0 gives the remember-me cookie no expiry date, so users who signed in with it
  sign in again once their sessions expire.

### Fixed

- An organization's, a directory user's email's or a directory group's name of more than 255
  characters is cut to 255 before it is stored, as MySQL's `INSERT IGNORE` cut it already and
  PostgreSQL refused it. The ids that key the tables are WorkOS's, from signed payloads, and
  need no check.

## 0.1.0

The first version: WorkOS for Laravel Rust, on WorkOS's own SDK, the `workos` crate 4. It signs
people in through AuthKit (passwords, social, magic links and SSO) and keeps their session valid,
keeps local users, laravel-organization's organizations and Directory Sync in step with WorkOS,
takes WorkOS's webhooks verified and queued, opens the Admin Portal, and fakes WorkOS for tests.

- AuthKit sign-in: `/login` with a state and PKCE kept in the session, `/register` for AuthKit's
  sign-up, the `/authenticate` callback that checks them, exchanges the code and checks the access
  token against the environment's JWKS, and `/logout`, which revokes the WorkOS session and ends
  AuthKit's. `/login` is the login page `Authenticate` sends guests to, and reads nothing from the
  query string, so a link can't choose the SSO a guest signs in through.
- `HasWorkOSId`: the local user's link to their WorkOS user by `workos_id`, found or created on
  each sign-in, linked by a verified email only to an account whose own address is verified,
  compared exactly but for case, never taken over through another WorkOS user. An address WorkOS
  hasn't verified doesn't keep the old one's verification, and a late `user.updated` with older
  data changes nothing (`workos_users`).
- `ValidateSessionWithWorkOS` on the `web` group: each request's access token checked, refreshed
  once expired, and the browser signed out when the session ended at WorkOS. The tokens live in
  `workos_sessions`, sealed, so a refresh never races a framework session save.
- `WorkOSSession`: the signed-in WorkOS user, organization, role and permissions.
- SSO through AuthKit by organization, connection, domain or email (`SignIn`), in a `POST` handler.
- The `organizations` feature: WorkOS organizations, memberships and roles as
  laravel-organization's, kept in step by sign-ins and webhooks, in order. The first member the
  package sees owns a new organization, and the member with the highest role takes over from an
  owner who leaves, unless `choose_owner_using(|organization, members| ..)` chooses another user.
- Directory Sync: users and groups provisioned and deprovisioned idempotently, roles from
  `group_role` mappings, local users kept unless `delete_deprovisioned_users()`, which still keeps
  one who owns or belongs to another organization. A directory's user is made or linked only on
  the organization's verified domains, so one customer's directory can't make an account another
  company's user would sign up into, or bring one into its organization;
  `WorkOSFake::verified_domain` verifies one in tests.
- Webhooks at `/workos/webhook`: signatures checked with a tolerance, each event stored once by
  its id and processed in a transaction, on the queue, then dispatched as typed Laravel events
  and `WebhookReceived`. Listeners run at least once: one that fails makes the job's retry process
  the event and run its listeners again, and every event carries WorkOS's event id to deduplicate
  by.
- `admin_portal(&workos)`: Admin Portal links in one line, for an admin of the signed-in
  session's own WorkOS organization only (`Error::NotAdmin` otherwise).
- `laravel_workos::fake()`: sign users in, send signed webhooks and assert on what the application
  asked WorkOS, with real token verification against the fake's JWKS. It panics in production.
- `workos:prune`, daily.
- `HasWorkOSId::create_from_workos` and `update_from_workos` write the local user, so an
  application can write it with `create!` and `update!` for model events. They replace
  `sync_from_workos`: the package chooses the account, and sets its `workos_id` and
  `email_verified_at` itself, so an application's own writes can't link an account it wouldn't.
- The callback route is at `WORKOS_REDIRECT_URL`'s path, and a redirect URL that isn't a path or
  an http(s) URL stops the boot.
- One source for each member's role: with `group_role` mappings, a directory decides the roles of
  the people it provisions, whatever their sign-ins and membership webhooks say; without, Directory
  Sync adds members as `member` and never changes a role after. Group names compare without case,
  as laravel-scim's do.
- `AccountExists` is a `403`, so the application's error page shows its message. A
  `WorkOSSession` page answers a user signed in another way with `NoWorkOSSession`, a `403` that
  says to sign out and sign in through WorkOS, and `/login` and `/register` send a signed-in user
  to the page they wanted, else home, with a `status` message.
- Production doesn't boot without `WORKOS_WEBHOOK_SECRET`, unless
  `WorkOSServiceProvider::without_webhooks()` turns the webhook route off.
- Errors say what to check: `StaleSignature` for a webhook signed outside the tolerance names the
  clock, the tolerance and a replay; a missing setting says where to find it; webhook data the
  SDK can't read names its field.
- `choose_owner_using` takes the model's key, `u64` or `i64`, or a member's `user_id`.
- Directory Sync updates and deprovisions an account it linked through that link, whatever its
  verification is now, as laravel-scim does: an account whose `email_verified_at` was cleared no
  longer fails every later event about it, and a directory's new address for someone changes
  their account instead of making another. A new address outside the organization's verified
  domains, or one another account has, isn't applied, with a warning, and the rest of the update
  is.
- The fake: `sign_in(..).with_cookies_from(&guest)` signs in from a guest's browser; membership
  webhooks sent through it change what the session's next refresh carries; `.signed_ago(..)` and
  `.signed_with(..)` make deliveries the route refuses; and `FakeMembership`,
  `FakeDirectoryUser`, `FakeGroup`, `FakeDirectory`, `FakeOrganization` and `FakeSession` build
  the data of every event the package handles.
- Checked against a WorkOS staging environment: `tests/live.rs`, ignored unless run with an
  environment's keys, signs in with real tokens, refreshes, revokes and signs out, links accounts,
  maps an organization and its memberships, opens an Admin Portal link, and reads real events.
- A sign-in the callback refuses after WorkOS signed the user in, as an account it can't link,
  revokes that WorkOS session, which ends AuthKit's own: the next `/login` shows AuthKit's page
  again, where before it came straight back as the same person and was refused again.
- The fake's memberships, sessions and access tokens are shaped as WorkOS's real ones, and a
  refresh after the membership ended is refused with WorkOS's `organization_membership_not_found`.
  Real events come complete, so only Directory Sync's, which the staging run couldn't send, are
  still completed before the SDK reads them.
