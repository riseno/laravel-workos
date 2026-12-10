The example payloads of WorkOS's events reference (https://workos.com/docs/events), copied as
the docs printed them on 2026-12-10, with no WorkOS keys to record live ones. Several leave out
fields the `workos` crate's generated types require (`object`, `raw_attributes`,
`directory_managed`, a session's `auth_method`, `status` and `expires_at`), which the package fills
before reading them.
