The example payloads of WorkOS's events reference (https://workos.com/docs/events), copied as
the docs printed them on 2026-12-10. The staging run of 2026-12-11 (`tests/live.rs`) found every
real user, membership, session and organization event complete: the envelope has its `object`, a
membership its `directory_managed`, a session its `auth_method`, `status`, `expires_at` and
`ended_at`. Those fixtures now carry the fields every real payload had. Directory Sync's are still
the docs' examples, which leave out fields the `workos` crate's generated types require (`object`,
`raw_attributes`), and which the package fills before reading them, as no live directory has sent
one yet.
