# Execution latency and restart ordering

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Investigate leases, stale holders, timing, and attach ordering.

### Latency contract

Interruption is complete for the user the moment the `Cancel` append is
acknowledged. Nothing waits for delivery, wind-up, child sessions or tool
processes to die.

- The editor is available again as soon as the outcome returns. A steering
  message typed immediately lands after the `Cancel` and starts the next turn.
  Exit-after-interrupt proceeds on the same acknowledgement.
- The append is bounded at two seconds. A timeout or failure is reported as a
  failed interrupt the user can retry, never silently swallowed — the log is the
  authority, so an append that did land is found by the next history read even
  if its acknowledgement was lost.
  The TUI runs the whole request on its own task and only checks the join
  handle from its render loop, so the budget is spent on the broker rather than
  on 80 ms render ticks.
- To see where a slow interrupt's time went: the cancellation id is a UUIDv7,
  so its timestamp is when the request was minted. Compare it with the `Cancel`
  entry's stream time and the frontend's log lines, which carry its pid. For
  a session in a shared stream, `harnx info sessions --cluster <cluster>
  --agent <agent> <session-id>` prints its stream and prefix, and
  `nats stream get <stream> --last-for <prefix>.<n> -j` reads entry `<n>`; for
  a session with a stream of its own, use
  `nats stream get SESSION_<sha256 of the storage key> <n> -j`. The frontend's
  log lines are `abort signal received`, `interrupt appended`, and `attached
  to session` for the attach that precedes the TUI's request.
- If the owning worker is dead, the wind-up runs on the next activation once
  its lease is free. A worker that finds a session lease held by a holder
  recorded in the lease as living on this host and provably gone — the pid no
  longer exists, or exists but is a different process or a zombie — deletes
  that stale lease at its observed revision and acquires the session
  immediately, instead of waiting out the lease TTL (30 s by default) on
  NAKed redeliveries. "This host" means the same machine, the same boot and
  the same pid namespace: the lease records a one-way hash of machine id,
  boot id and pid-namespace inode, and reclaim needs a full match. A pod
  restart under Kubernetes lands in a fresh pid namespace, so per-pod restarts
  wait for broker TTL expiry instead of taking this immediate fast path (or,
  on worker activation if the lease survives past its TTL, the broker-clock
  age recovery below); local mode and deployments that share one pid
  namespace get the fast path. For generic lease acquisitions (GC election
  and k8s leader election), everything short of that same-host dead-holder
  proof — records without holder identity, a different host, a live pid, or
  a platform that can't record a strong host identity (only Linux does) —
  keeps broker TTL expiry as the only reclaim path, so a live holder is
  never reclaimed. Operators see a successful reclaim as
  `harnx_nats_operations_total{op="lease_reclaim",outcome="ok"}` plus the
  `reclaimed stale session lease from dead holder` info log. A lost CAS is
  recorded as `outcome="error"` (the delete returned `WrongLastRevision`); the
  `lease_reclaims` counter in the worker's metrics snapshot is internal and
  not exported. The user is not kept waiting either way: frontends return on
  the durable `Cancel`, never on the lease disappearing.
- A lease that remains present past its own TTL — for example after a worker
  on another host dies, or when a lease record stays in the KV bucket past
  expiry — has a second recovery path, scoped strictly to worker activation
  (preflight and claim). Generic lease acquisitions (the GC election lease,
  k8s leader election, and scoped leases) keep the legacy behavior above: they
  never reclaim by age and never ask the broker for the time. On worker
  activation, the lease is reclaimable only when its age on the broker's
  clock is strictly more than three effective TTLs
  (`broker_now - entry.created > 3 * effective_ttl`; equality is not
  expired), where `effective_ttl` is the larger of the claimant's configured
  TTL and the observed writer's own TTL. The writer's TTL evidence comes from
  the same stored message's `Nats-TTL` header (from the `async-nats`-decoded
  `HeaderMap`; supported harnx writers emit a single `Nats-TTL` header):
  - An absent header is treated as a legacy default-writer record and plans
    against the 30 s default-lease floor (`max(claimant_ttl, 30 s)`), never a
    shorter guess. Headerless custom writers with a TTL above 30 s are
    outside this compatibility bound unless the claimant's own configured
    TTL is at least as large.
  - A present header that is zero, `never`, malformed, overflowing, or
    otherwise not understood by this build disables age-based reclaim
    entirely for that lease (a holder provably dead on this host stays
    reclaimable through the first path regardless).
  - Duplicate `Nats-TTL` headers on a manual or custom-writer entry are
    outside the supported writer assumption: NATS Server honors the first
    `Nats-TTL` header, whereas `async-nats` normalizes duplicate header
    names with last-wins semantics into `HeaderMap`, so a trailing
    duplicate hides the first value.
- Age is judged against the entry's broker `created` timestamp using the
  broker's own clock, never the worker's UTC or the payload's `acquired_at`
  string. On contention, the worker sends `STREAM.INFO` to the lease stream
  (`KV_harnx_leases` by default) and reads top-level `ts`, which is set by
  the responding server's wall clock. In a clustered deployment, the response
  is accepted only when `cluster.leader` is non-empty — meaning cluster
  metadata names a stream leader rather than a leaderless follower-only view;
  `cluster.leader` does **not** prove the responding server itself is the
  leader, since another replica can answer `STREAM.INFO`. A solo
  non-clustered stream has no `cluster` field and no other replica whose
  clock could disagree. Safety assumes broker wall clocks across replicas
  remain reasonably synchronized and stable relative to the
  `3 * effective_ttl` margin, and healthy holders commit renewals in less than
  their TTL. Broker time removes arbitrary worker UTC skew, but there is no
  safety guarantee under arbitrary broker clock jumps or unbounded
  cross-replica skew — a fresh authoritative `entry.created` timestamp cannot
  cancel a fast responder clock. Age recovery also relies on the same local
  lease-loss detection and log-tail CAS as ordinary TTL expiry; it does not
  add broker-side commit or effect fencing against a stalled holder that
  resumes after takeover (see [Leases & Fencing](failover.md#leases--fencing)). Future entry timestamps
  (`broker_now < entry.created`) and duration overflows never authorize
  reclaim. A clock request failure (timeout, transport failure, or JetStream
  API error) settles through the stage's existing error path, the same as a
  lease read failure, and never authorizes a purge. A successful response
  without usable time evidence — `ts` missing or malformed, or a clustered
  response with no `cluster.leader` — treats the age as unknown: the holder
  stays protected and the activation parks on the normal busy path with a
  warning log. The reclaim itself is the same revision-checked purge as the
  dead-holder path, so a holder that renewed meanwhile wins the CAS and keeps
  the session, and Delete or Purge markers are never age-classified as active
  leases. Verified against NATS Server 2.11.6 `STREAM.INFO` (`ts`) responses;
  worker ACLs must allow `STREAM.INFO.KV_<bucket>` and
  `STREAM.MSG.GET.KV_<bucket>` under the configured JetStream API prefix.
  Operators see a successful age reclaim as
  `harnx_nats_operations_total{op="lease_reclaim",outcome="ok"}` plus the
  `reclaimed stale session lease by broker-clock age` info log, which
  carries `revision`, `age_secs`, `effective_ttl_secs`, and
  `reason=broker-age` (plus `holder_worker_id` and `holder_pid`) and never
  claims the holder died: age alone is not proof of death.
- The worker activation claim requires its own TTL to be a positive whole
  number of seconds (create and renewal encode whole seconds on the wire,
  and the confirmation deadline must equal the TTL actually sent), and it
  anchors that deadline immediately before the successful create —
  including one that follows a reclaim purge. An acknowledgement that
  arrives after the TTL it confirmed means the lease may already have
  expired by the time the worker learns it owns the key: the claim purges
  it at its own revision and defers, so no session work ever runs under an
  expired lease.
- In local mode the worker and its tool servers die with the frontend
  (parent-death signal on Linux; macOS and Windows still leak processes). In HA
  mode workers are daemons and see the `Cancel` live through their watchers.

### Restart ordering and attach

Interrupting a root session and exiting leaves child sessions whose own logs
still look resumable, and their activations may be redelivered before the root's
wind-up has cancelled them. Two guards make the order irrelevant.

**Ancestor check.** A sub-agent session records `parent: { session_id,
tool_call_id }` in its metadata at creation. Before rolling an
`InFlightResumable` turn forward — and before each later turn of the same
session — the worker runs `refuse_resume_under_interrupted_parent`
(`nats_worker/daemon_turn_input.rs`): if a parent delegation
invocation ended in `Cancel` or `Error`, nothing is waiting for the child's
answer, so it does not resume — it interrupts itself with a `parent-stop:`
cancellation and winds up instead. The walk follows admission links upward,
at most 32 levels, and stops at a detached admission (issue #2779):
`session_send` work keeps running after its parent stops, while the
synchronous children of a detached parent still stop when that parent itself
is cancelled. The guarantee needs every worker on the new version; an older
worker resuming such a child still cancels it. A parent whose admission
metadata lives at another broker is skipped — the snapshot copied at dispatch
still bounds the child, and the original RPC cancellation crosses brokers. A
parent log that fails to load ends the child's turn with an `Error` entry
rather than being retried — the activation is Term'd, not retried, so a
transient read failure costs the child its turn.

**Idempotent wind-up cancels.** When the root is activated, its wind-up resends
a cancel for every call with no journal reply, catching any child that slipped
through. The window is one activation wide.

Local worker ids change across restarts, so an activation addressed to a dead
local worker is terminated as misrouted. Frontends therefore re-derive
`TurnStatus` when they open or attach to a session and republish the pending
activation to their own worker (`NatsSession::republish_pending_activation`):
wind-up for `InterruptedPendingWindUp`, resume for `InFlightResumable`. In HA
mode the durable work stream redelivers unacknowledged activations by itself.
