# A2A replica operations

A2A backends share context authority, message identities and task events in NATS.
Any replica can admit, read, cancel or stream a task without sticky routing.
The worker execution lease remains separate from the A2A context lease.

## Listeners and readiness

Enable readiness and Prometheus metrics on separate ports from the A2A listener:

```sh
harnx-a2a-server --agent reviewer --cluster production \
  --host 0.0.0.0 --port 3020 \
  --healthz-addr :8081 --metrics-addr :8456
```

`GET :8081/healthz` returns an empty `503 Service Unavailable` during startup.
It changes to `200 OK` only after agent validation, NATS/JetStream connection,
coordination provisioning, backend setup and binding the A2A listener succeed.
SIGTERM or Ctrl-C changes readiness back to `503` before aborting/draining runners
and finishing HTTP shutdown. Backend abort closes open SSE streams. In-flight
unary requests can still hold process exit until they finish or the termination
grace period triggers SIGKILL. Readiness tracks startup and shutdown, not
continuous broker health or worker capacity. It isn't a liveness probe or proof
that all admitted tasks have settled.

Both optional listeners are disabled unless configured. `HARNX_HEALTHZ_ADDR` is
an alternative to `--healthz-addr` (CLI wins). Metrics require `--metrics-addr`;
there's no environment variable fallback. `/healthz` and `/metrics` aren't served
on the A2A application port. Blank hosts bind `0.0.0.0`; restrict these unauthenticated
operational listeners to the probe/scraper network rather than public ingress.
See [Kubernetes deployment](deployment/overview.md#a2a-backends-behind-ingress)
for named ports and a readiness probe.

## Request logs

Use the `harnx_a2a_server::requests` tracing target to see completed calls without
logging message content. Each handled unary call records its export, canonical
method, available task/context/message IDs, resulting task state or A2A error,
and `duration_ms`. A streaming call emits its record at EOF/drop with
`events_sent` and `end_reason`, so a long-lived subscription has no completion
record while it's still open. Agent Card fetches and the server's own
identity/access/compatibility rejections are included.

```sh
HARNX_LOG_LEVEL=info \
HARNX_LOG_FILTER=harnx_a2a_server::requests \
HARNX_LOG_FORMAT=json \
harnx-a2a-server --agent jira=team/triage
```

Read JSON fields under `fields`. For example, `method=SubscribeToTask` followed by
`end_reason=client_disconnect` shows a dropped subscription; a later `GetTask`
or `SubscribeToTask` record shows how the client recovers. `terminal` and
`interrupted` mean a task reached an expected response boundary.
`server_shutdown` means the backend abort ended the stream. Setup, rejection and
delivery errors use `error`; pre-stream rejections have `events_sent=0`.
EOF without a boundary uses `stream_closed`. Counts measure events yielded to
the SSE codec, not confirmed client receipt. Keepalive comments aren't counted.

Caller `user_id` is absent at `info`; a separate `debug` event contains the
resolved identity, which can be a Forge DN. Treat debug logs as personal data.
Tokens and message parts aren't logged. The shared `HARNX_LOG_*` settings apply;
`RUST_LOG` is only a bare-level fallback.

External JSON-RPC router parse/envelope/parameter-decoding and method-not-found
errors aren't hooked by these records. Unknown export paths aren't recorded
either. Use HTTP metrics for those responses. See the
[A2A server README](../crates/harnx-a2a-server/docs/setup.md#request-logging) for the
field list and coverage details.

## Provisioning and limits

Verified dependency pair: **NATS Server 2.15.3 / async-nats 0.53.0**. The lease
bucket uses the server's message-TTL and limit-marker features. Don't infer support
from the older minimum version for conditional publication alone.

Startup provisions metadata, leases and `HARNX_A2A_TASK_EVENTS`, then validates
its policy. Unsafe existing streams fail startup; harnx doesn't silently rewrite
retention settings or evict data to fit a smaller limit.

| Setting | Selected policy |
| --- | --- |
| Storage / replicas | File, configured cluster replica count (local mode R1) |
| Retention / discard | Limits / DiscardNew, `discard_new_per_subject=true` |
| Global byte cap | 134217728 bytes (128 MiB) |
| Per-subject message cap | 128, rejects new messages rather than dropping predecessors |
| Active checkpoint window | 65 confirmed events, plus at most one pending event |
| Message age / message TTL | No automatic expiry; `max_age=0`, `allow_message_ttl=false` |
| Event payload | Broker ceiling, normally 1048576 bytes (1 MiB) |
| Serialized authority | Smaller of fresh KV-stream and broker ceilings, minus 1024 bytes for CAS headers |
| Serialized new input | At most half the authority ceiling before header reserve (512 KiB at default broker limit) |
| Answer text | At most 224 KiB of JSON-encoded text at default ceiling; reduced for large retained input or a lower KV/broker ceiling |
| Reader delivery buffer | 64 events per subscriber; zero JetStream task-event consumers |

Answer sizing reserves space for four answer copies (artifact, history, status,
pending response) and authority/input overhead. JSON escape bytes count, not just
UTF-8 bytes. The complete serialized document is still checked before CAS. A model
result beyond the answer budget fails the A2A task explicitly; it isn't silently
truncated or replayed. Durable runtime history remains available through normal
session APIs. The existing 64 KiB `--max-data-part-bytes` setting controls rendered
data and inline-file parts, **not arbitrary text messages**.

Set `HARNX_A2A_EVENT_MAX_BYTES` to a positive byte count **before initial stream
creation** to choose a different cap. It doesn't resize an existing stream. Raise
an existing `max_bytes` through JetStream administration, preserving every other
validated setting. Don't lower byte or subject limits below retained data, or
change to DiscardOld, MaxAge or per-message TTL to relieve pressure.

A byte budget is an admission/backpressure boundary, not a promise that every
workload fits. Include active event history, retained terminal answers, message
headers and replication disk cost when sizing it. Metadata, transcript and blob
stores retain their existing independent policies; the 128 MiB cap bounds task
events, not total cluster disk use.

## Checkpoint cleanup and session GC

Every event commits snapshot, logical cursor and one outbox envelope in the same
context CAS. A pending event is never evicted to make room. Rolling cleanup uses
only persisted confirmed sequence cutoffs and preserves the latest subject
predecessor. It never uses a moving stream-wide `keep=N` cutoff.

**NATS 2.11.6 treats filtered purge `seq=1` as a full purge.** Harnx skips that
cutoff. For `seq>1`, purge removes messages before the frozen cutoff, not the
cutoff itself. A delayed or repeated purge can't remove newer publication.

A bounded background event scan visits at most 32 messages per pass. After a
terminal event's 30-second reader grace and positive stop/archive/mapping/final
publication proofs, it compacts that task to its final event. This applies to
archives from earlier turns too. Grace is not a delivery guarantee: slow readers
or retention gaps receive an interruption/reconnect error instead of silent loss.
HTTP disconnect doesn't cancel admitted work; dropping a reader stops only its
private pump. No durable subscriber consumers need manual teardown.

Worker session GC runs hourly only when `cleanup_remote_sessions_days` (or
`HARNX_CLEANUP_REMOTE_SESSIONS_DAYS`) is positive. Default is disabled. Session
retention keeps live message identities, including the global first-message
reservation. There is no independent short deduplication TTL. The same pass also
deletes `SESSION_` streams that have no session metadata once nothing has
written to them for the retention window, unless a lease or unresolved A2A work
holds the session; the guards are read again before each delete, and an A2A
session goes through the same coordinated deletion as below. New sessions keep
their logs in shared `SESSIONS_` streams; the pass purges idle logs in them
that no session record names, and deletes old, empty ones (see
[Cohort Stream Sweep](nats/retention.md#cohort-stream-sweep)).

Deletion acquires the distinct A2A scoped lease, validates the exact context
revision and revision-purges authority before deleting the transcript. It refuses
unallocated winning reservations and unresolved admission, stop, cancellation,
projection or outbox work. An expired A2A lease alone isn't proof of safe deletion.
Periodic GC skips such work even when the worker execution lease has disappeared.

After fencing (capturing the canonical metadata revision and purging `sessions/<key>/a2a/context`),
deletion closes a cohort session's log location in its record. The close waits for the fence, so a
refused deletion leaves the session usable. Deletion then removes the transcript (first on normal
deletion and retention GC; last on orphan-stream GC): the session's `SESSION_` stream, or a cohort
session's entries under its prefix of the shared stream. It also removes the worker lease,
invocation journal, non-canonical session-prefix keys, private interaction checkpoints,
media/plan blobs, task event subject, first-message winner, recovery registry, and scoped lease,
then purges the canonical `sessions/<key>/meta` record last. Registry goes last among A2A keys (and
canonical metadata last overall) so partial cleanup keeps the session owner and
can retry.
KV purge markers retain fencing evidence without retained message payloads. A delayed
first event (predecessor zero) can land after whole-subject GC and broker dedup
expiry; the bounded event sweep removes it only with a leader-confirmed authority
tombstone. It cannot resurrect task authority.
Deleted contexts must use a new session identity; don't reuse a purged storage key.
Unused losing allocation hints can be pruned after the existing 300-second grace,
but only without metadata, authority, lease or a matching winning reservation.

Explicit deletion uses the existing command:

```sh
harnx delete session <session-id> --agent <agent> --cluster <cluster>
```

If deletion is refused, settle the original task or restore NATS capacity and
retry. Don't remove the reservation/registry manually to bypass the refusal.

## Permissions

The executable test profile is
[`nats-permissions.conf`](../crates/harnx-a2a-server/tests/it/operations/nats-permissions.conf).
Its tests log in as each role and exercise backend provisioning/CAS/leader
reads/conditional publication, session log appends, follows and purges, worker
GC APIs, and negative denied subjects. They also run whole turns with a backend
and a worker that hold only these grants (streamed text, an approved tool, a
handoff, a cancel) and check that the broker refused nothing. Validate its syntax with the pinned server:

```sh
nats-server -t -c crates/harnx-a2a-server/tests/it/operations/nats-permissions.conf
```

Each process logs in as its role's user with `user` and `password` in
`nats_servers/<cluster>.yaml`, or `HARNX_NATS_USER` and `HARNX_NATS_PASSWORD` in
a worker's environment (see [Broker login](nats/setup.md#broker-login)), or with a
TLS client certificate that the broker maps to the user. A token can't select a
user.

nats-server answers a denied publish or subscription with an error that harnx
only logs, so a missing grant looks like something else: no streamed text until
the turn ends, an approval that is slow to act, a tool that never registers. Look
for `Publish Violation` and `Subscription Violation` in the nats-server log; each
line names the user and the subject.

**This is a sandbox profile, not production credentials.** Remove `no_auth_user`
and the anonymous user, replace known test passwords with your authenticated
service identities, enable TLS and restrict network access before deployment.
Change `runner` in the backend's deny list to the name of each cluster it serves.
Some tool servers keep state in buckets of their own, which the profile doesn't
grant: `$KV.harnx_pr_watches.>` for the GitHub pull request tools, and
`$KV.harnx_tool_credentials.>`, `$KV.harnx_tool_credential_locks.>`,
`$KV.harnx_tool_oauth_states.>` and `$KV.harnx_tool_user_catalogs.>` for remote
MCP servers with per-user credentials.

Backend additions include task-event STREAM CREATE/INFO/MSG.GET/PURGE,
`a2a.tasks.>`, metadata/lease KV APIs and watches, transcript APIs (`sessions.*.log`
for legacy session logs, `slog.>` for cohort session logs),
`cluster.*.sessions.notify`, and metadata/read-state invalidations. The backend
subscribes to `sessions.*.events`, the live advisories (streamed text, tool
progress) that the worker publishes there, and sends cancels and decisions to the
worker on `sessions.*.control`. It reads session logs through short-lived pull
consumers, so it may create, pull from and delete a consumer on any stream except
the work queue, `WORK_NOTIFY_<cluster>`, which its deny list names.

The worker also serves `cluster.*.tool_reservations.reserve` and
`cluster.*.operator_tools`, announces itself on `cluster.*.worker.ready`, and
queues sub-agent and handoff work on `cluster.*.sessions.notify`. It and the tool
servers it starts share one login, so the worker's user both calls and serves
`harnx.v1.*.tools.>`. Its other buckets are `harnx_tool_registry`,
`harnx_tool_invocations`, `harnx_interaction_checkpoints` and
`harnx_activation_failures`. Worker GC needs
event-stream INFO/PURGE, scoped-lease KV access and global registry/reservation
purges in addition to its existing transcript/journal/blob permissions. The
worker also needs `$JS.API.STREAM.LIST`: its two hourly sweeps, one for `SESSION_`
streams with no session record and one for old empty `SESSIONS_` streams and the
session logs in them that no record names, find their streams by name prefix in
a stream listing.

Both roles answer flow control. Every ordered consumer (session log followers,
KV watches and key listings, object store reads) stops delivering after a window
of messages until the client answers on `$JS.FC.<stream>.<consumer>.<id>`. The
backend answers on `$JS.FC.KV_harnx_sessions.>` and `$JS.FC.KV_harnx_leases.>`,
the only streams it creates ordered consumers on; the worker, which may create consumers
on any stream, answers on `$JS.FC.>`. An answer reads no data.

Backend stream DELETE, stream listing and worker-queue consumers are denied;
worker publication of task events is denied. There are no task-event consumer APIs in the
reader path. KV watches and worker activation consumers are separate existing
consumers.

KV keys contain slashes within one dot-delimited NATS subject token. NATS `*`
doesn't match part of that token, so this profile cannot enforce separate worker
and A2A lease paths with slash wildcards. Broad KV access is for trusted services,
not end users. Application ownership fences and the existing principal/export
AccessRules remain required. Shared-broker permissions aren't per-user task ACLs.

## Full capacity and diagnostics

On DiscardNew rejection, the same pending identity remains durable. No next event
or context reuse is allowed until it resolves. Free checkpoint-covered history or
GC only settled expired sessions; otherwise raise the event budget. Retry the
original message ID. Never rebase an event onto a missing predecessor, clear its
outbox manually, or replay a missing prompt. Broker outages can delay all confirmed
recovery.

Enable `harnx-a2a-server --metrics-addr :8456` to export bounded-label diagnostics:

- `harnx_a2a_owner_lost_total`: successful takeover of unresolved retained work.
- `harnx_a2a_pending_age_seconds{phase="admission|cancel|outbox"}`: observed ages
  of pending work, not completion latency or an exact queue-size gauge. Older
  records without timestamps use their retained snapshot time.
- `harnx_a2a_sweep_lag_seconds`: elapsed time between completed registry scan
  cycles, including scan work and idle delay.
- `harnx_a2a_events_purged_total{phase="checkpoint|terminal|deleted"}`: messages
  actually removed by safe cleanup.
- `harnx_a2a_operations_total{op="publish|recovery|sweep",outcome="ok|error"}`: operation
  attempts. Check broker event-stream bytes/message count and pending ages together.

No session, task, principal or subject is a metric label. Structured recovery and
reader-interruption logs contain those identities for incident correlation.

## Upgrade and rollback without mixed writers

1. Deploy runtime readers that understand `admission_closed` before enabling its
   writers. Old readers must not encounter that transcript variant.
2. Stop routing new turns to old A2A backends. Drain admitted turns to durable stop,
   archive, mapping and final event publication. HTTP connection drain alone isn't
   task drain. Safely close unresolved old admission before context reuse.
3. Stop all old A2A writers. Don't mix process-local and coordinated writers, or
   old/new retention implementations writing the same contexts.
4. For an older event stream lacking per-subject DiscardNew, first verify all
   retained subjects are settled and checkpoint-compact terminal history while
   preserving each predecessor. Only then provision the validated policy. Never
   lower the subject cap below retained counts. Startup fails until this is done.
5. Start coordinated backends on the same NATS account/cluster and export set,
   verify permissions and recovery diagnostics, then scale behind ALB/ingress.
   Keep exports configured until their unresolved work settles.

Recovery is eventual and lease-TTL-based (default A2A lease 30 seconds, renewal
10 seconds), with **no fixed failover SLO**. The successful context CAS is the
ownership fence, not wall-clock expiry alone. Broker uncertainty extends recovery.
Interrupted work is never automatically replayed. Already completed tool side
effects are not rolled back.

### Rolling back server versions

Old server replicas (before interactive tool approval) cannot handle parked
`INPUT_REQUIRED` tasks: they treat unowned tasks as ordinary orphans and fail
them with "interrupted by server restart" on startup or foreground access.

Before rolling back to a version without interactive tool approval:
- Drain parked approvals: answer or cancel tasks in `TASK_STATE_INPUT_REQUIRED`.
- Drain steered continuations before rollback. Follow-ups to a running task are
  steered into its turn (issue #2774) and are answered in continuation rounds that
  can still run after the task's root answer already streamed. A follow-up sent to
  a task whose steered work has not settled blocks new work on that context, so
  let running tasks settle first instead of assuming `CancelTask` alone is enough
  while the drain is still in flight.
- Query active sessions via `ListTasks` with `status="TASK_STATE_INPUT_REQUIRED"`
  (or `"input-required"`) per context. ListTasks is paginated: check `nextPageToken`
  on each response and pass it as `pageToken` (with optional `pageSize`) until
  `nextPageToken` is empty.
- Use `CancelTask` to settle any remaining parked approvals that cannot be answered.
- Any unresolved parked task will be marked `TASK_STATE_FAILED` once an older
  replica claims or recovers it.

## Measured scope and capacity gaps

Task7 measurements used Linux light sandbox, actual NATS 2.11.6 file storage and R1. The
224 KiB answer case emits 69 chunks through a real worker and independent reader,
retains 65 events at about 478 KiB, and completes in about 9.5 seconds (100 ms
coalescing plus test barriers). Checkpointed authority is about 690 KiB; the full pending terminal authority
measured **919805 bytes**. A separate real CAS succeeds at **1047552
serialized bytes**, rejects larger values without revision change, and verifies a
lowered 128 KiB KV limit is read freshly. Tiny-capacity and 128-message subject
saturation probes reject new publication, preserve predecessors and recover after
safe purge. These are regression/load probes, not a production throughput benchmark.

Not measured: sustained concurrent sessions/subscriber fanout, R3 latency/disk
amplification, cross-zone network faults, deployment ALB drain behavior, and every
installed tool/hook's permissions. Raw task readers currently poll at a 100 ms
idle cadence, so broker request load grows with subscriber count. Run deployment
load tests and choose budgets for your retention horizon before claiming capacity.
