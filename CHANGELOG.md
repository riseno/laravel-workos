# Changelog

## Unreleased

The first version: WorkOS for Laravel Rust, on WorkOS's own SDK, the `workos` crate 4.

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
