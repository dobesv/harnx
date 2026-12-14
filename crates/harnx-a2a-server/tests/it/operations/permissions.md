# NATS service permission tests

`nats-permissions.conf` is an executable **sandbox** profile for the pinned NATS
server (2.15.3). It has known passwords and an anonymous admin for test setup;
don't deploy it as production authentication. Operational setup and rollout are in
[`docs/a2a-operations.md`](../../../../../docs/a2a-operations.md).

The profile shows the subjects each role needs. Its users have passwords so it
reads easily, but a harnx process can't log in with a password: it
authenticates with a token (`token`, `HARNX_NATS_TOKEN`) or a TLS client
certificate (`tls_cert` and `tls_key`), and has no user or password setting.
A deployment gives these permissions to users that harnx can authenticate as.

`permissions.rs` checks provisioning/CAS/leader APIs, event conditional publication,
cohort session log creation, append and read-back for both roles,
worker transcript/lease APIs and subject purge permissions. On a cohort stream
two sessions share, the worker lists streams and the stream's session logs the
way the hourly sweeps do, purges one session's entries by its subject filter,
follows the other session, and deletes the stream once it is empty.
`permissions/flow_control.rs` delivers more than one flow-control window to each
role's ordered consumers: the worker's session log followers on both layouts
and the backend's KV watch. Negative probes require an observed NATS permission
violation, not a successful socket write.

Only these tests prove the restricted roles' grants: their connections log in
as `a2a_backend` or `worker`. `multi_replica/operations` runs the profile with
a real worker daemon and backend, but it doesn't prove the grants. Its A2A
store client logs in as `a2a_backend`; the worker daemon, the runner's session
connections and session GC connect through harnx configuration, which can't
send this profile's passwords, so they run as the anonymous admin.

| Role | Allowed resource families | Denied probes |
| --- | --- | --- |
| Backend | STREAM CREATE/UPDATE/INFO/MSG.GET/PURGE, metadata/lease KV APIs and watches, flow-control answers for those watches (`$JS.FC.KV_harnx_sessions.>`, `$JS.FC.KV_harnx_leases.>`), `a2a.tasks.>`, transcript append/read (legacy `sessions.*.log` and cohort `slog.>`), cluster activation publication, metadata/read invalidations | STREAM DELETE (task events and `SESSIONS_` streams), STREAM.LIST, worker activation consumer creation, unrelated subject |
| Worker | Activation pull consumers/ACK, transcript lifecycle (legacy `sessions.*.log` and cohort `slog.>`), KV metadata/leases, task-event INFO/PURGE for GC, journal/blob resource APIs, `STREAM.LIST` for the hourly sweeps, cohort session purge by subject filter, follower consumers on a `SESSIONS_` stream, STREAM DELETE of any stream (`$JS.API.STREAM.DELETE.*`; the product deletes only orphan `SESSION_` streams and old empty `SESSIONS_` streams in the sweeps, and a legacy session's own `SESSION_` stream when the session is deleted), flow-control answers (`$JS.FC.>`) | `a2a.tasks.>` publication, unrelated subject |

The backend has no `STREAM.DELETE`. When it has created a session's own
`SESSION_` stream and its read of the record after the create finds a cohort
location, it can't remove that stream: the server drops the delete request
without an answer, so the delete fails only at the connection's request
timeout (10 seconds by default; harnx sets no JetStream context timeout for
it) and the backend logs the failure. Its caller then gets the same "read its
record again" error as when the delete works, and the stream stays. If the
record creator's lookup after its write saw the stream, the record is legacy
by then and the stream is the session's log. Otherwise the stream sits
beside the cohort record, where a process with no cached answer reads it as
the session's log, until the session is deleted or an operator removes it.
As a record creator the backend needs no delete: when it finds a stream of
the key's own after writing a cohort record, it rewrites its own record to
legacy.

The worker's `$JS.API.STREAM.LIST` is for its two hourly sweeps: one finds
`SESSION_` streams with no session record, the other old empty `SESSIONS_`
streams and the session logs in them that no record names. Each finds its
streams by name prefix in one stream listing. The backend lists no streams.
Operator commands that also list streams (`harnx info sessions`,
`harnx list orphan-streams`) belong to neither role.

Every ordered consumer has flow control on: session log followers, KV watches
and key listings, object store reads. Once a window of messages is pending
(2 MiB in the tests), the server asks the client to answer on
`$JS.FC.<stream>.<consumer>.<id>` and delivers nothing more until it does, so a
role that can't publish there stalls after the first window. An answer reads no
data. The backend creates consumers only on its two KV buckets, so it answers
only for those streams; the worker may create consumers on any stream (KV
buckets, object store, session logs of both layouts), so it gets `$JS.FC.>`.

KV slash-containing keys occupy a single dot-delimited NATS subject token.
`$KV.harnx_leases.sessions.*.a2a.lock` doesn't match the actual
`$KV.harnx_leases.sessions/{storage}/a2a/lock`. Broad KV-token service access
can't separate worker and A2A lease paths; code enforces that separation.
This is not a per-user task ACL. Principal/export access stays in AccessRules.

Task readers use leader `STREAM.MSG.GET` and no task-event consumers.
KV watches and activation dispatch have their own existing consumers.
Tests assert task-event `consumer_count == 0`.

New tool/hook profiles need their own permission probes. These tests cover
text-turn backend/worker provisioning and coordinated session cleanup, not every
installed tool subject.
