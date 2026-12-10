# Changelog

## Unreleased

The first version: WorkOS for Laravel Rust, on WorkOS's own SDK, the `workos` crate 4.

- AuthKit sign-in: `/login` with a state and PKCE kept in the session, `/register` for AuthKit's
  sign-up, the `/authenticate` callback that checks them, exchanges the code and checks the access
  token against the environment's JWKS, and `/logout`, which revokes the WorkOS session and ends
  AuthKit's. `/login` is the login page `Authenticate` sends guests to.
- `HasWorkOSId`: the local user's link to their WorkOS user by `workos_id`, found or created on
  each sign-in, linked by a verified email, never taken over through another WorkOS user.
- `ValidateSessionWithWorkOS` on the `web` group: each request's access token checked, refreshed
  once expired, and the browser signed out when the session ended at WorkOS. The tokens live in
  `workos_sessions`, sealed, so a refresh never races a framework session save.
- `WorkOSSession`: the signed-in WorkOS user, organization, role and permissions.
- SSO through AuthKit by organization, connection, domain or email (`SignIn`).
- The `organizations` feature: WorkOS organizations, memberships and roles as
  laravel-organization's, kept in step by sign-ins and webhooks, in order.
- Directory Sync: users and groups provisioned and deprovisioned idempotently, roles from
  `group_role` mappings, local users kept unless `delete_deprovisioned_users()`.
- Webhooks at `/workos/webhook`: signatures checked with a tolerance, each event stored once by
  its id and processed once in a transaction, on the queue, then dispatched as typed Laravel events
  and `WebhookReceived`.
- `admin_portal(organization)`: Admin Portal links in one line.
- `laravel_workos::fake()`: sign users in, send signed webhooks and assert on what the application
  asked WorkOS, with real token verification against the fake's JWKS.
- `workos:prune`, daily.
