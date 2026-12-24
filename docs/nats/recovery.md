# Broker recovery and local startup

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Choose safe recovery helpers and diagnose patient local startup.

### Recovery contract and shared implementation

Local broker ownership is temporary; its authenticated endpoint and JetStream
store are persistent. The first owner lets NATS allocate a port. Subsequent
owners bind that same port with the same token, publishing a new owner nonce.
`ports.json` survives shutdown; the exclusive lifetime lock establishes whether
an owner exists. A port conflict fails explicitly rather than moving the broker
and stranding existing clients. Keep this file private (0600); it contains the
local authentication token.

`nats_local_server::LocalBroker` continuously checks ownership, including while
a frontend is idle or awaiting a sub-agent. Both frontend worker supervision and
configuration-backed local connections retain this guard. When an owner exits,
survivors elect one replacement. Existing workers keep their PIDs, environments,
tool servers, and activation routes. Exiting a frontend still shuts down that
frontend's own worker tree; this recovery contract covers surviving frontends.
Waiting for a live local `nats-server` to start or recover has no total
wall-clock deadline — see
[Local broker startup waits](#local-broker-startup-waits-visible-status-and-cancellation).

All production runtime and tool-server connections use
`harnx_nats_common::connect::NatsEndpoint`. It keeps reconnecting to the stable
endpoint with bounded reconnect delay. Reusing the same `async_nats::Client`
preserves Core subscription identity. Socket reconnection alone cannot recover
messages lost while disconnected: Core NATS is at-most-once, whereas durable
state must be read back after reconnect. See the
[NATS reconnect guidance](https://docs.nats.io/learn/resilient-clients/reconnection).

Use these operation-specific patterns when adding a NATS caller:

| Operation | Recovery rule and implementation |
| --- | --- |
| Read durable state | `recovery::read` retries transport reads within a fixed deadline. Decode/validate outside the retry. Never translate an unreadable record into absence. |
| Read a record that was just written | A follower answers KV `get` and `entry` from whatever it has applied: async-nats sends them as direct gets whenever the bucket allows it, and it creates every KV bucket that way. `keys` lists from a consumer, which NATS can place on any replica. Read such records from the stream leader, whether this process wrote them a moment ago or another one did before handing over the work. For a key, use `harnx_nats_common::leader_reads::{entry, entry_with_headers, get}`, which send `STREAM.MSG.GET` and refuse a key with a wildcard, because the leader treats that subject as a filter; `entry_with_headers` returns the `kv::Entry` alongside that same stored message's `async-nats`-decoded `HeaderMap` (single-value/last-wins on duplicate header names; not lossless raw wire headers). `leader_reads::entry_matching` takes `*` tokens on purpose and answers with the newest key they match, so it suits only a pattern that one key can match, such as the invocation journal's lookup of a call by session and wire call id. The session metadata store reads every key that way (`SessionMetadataStore::leader_entry`), so a frontend sees the admission it just wrote and a worker sees what its frontend wrote before activating it. Nothing answers such a read while the stream elects a leader, where a follower used to, so the store retries it with `leader_reads::retry_transient` for up to `RECOVERY_TIMEOUT`; a stream that doesn't exist fails at once. For a listing, page `STREAM.INFO` with a subjects filter and refuse a page whose `cluster` names no leader: while the stream has no leader, every replica answers that request from its own store. `harnx_nats_common::leader_reads::subjects` does that; the interaction checkpoint store and the cohort prefix listing (`nats_session_log/cohort/prefixes.rs`) use it, and `invocation_journal/leader_reads.rs` does the same for the tool invocation journal. A plain `STREAM.INFO` is answered the same way, so a stream's message count or last write time needs the same check before it decides anything: `leader_reads::answered_by_leader` is the rule, and the session GC applies it in `StreamGcContext::fresh_stream_info` before a stream's age or emptiness allows a delete. The object store has the same issue: async-nats creates `OBJ_harnx_attachments` with `allow_direct`, so the metadata reads behind `get_media` are direct gets a lagging follower can answer with "not found" for a write that was already acknowledged. Prompt admission and cold worker hydration (`harnx-runtime/src/nats_attachments.rs`) confirm a `get_media` miss with `harnx_blob_store::media::leader_media_info`, a raw `STREAM.MSG.GET` on the metadata subject that returns tombstones visibly; a live entry is enough for admission (size and MIME come from the metadata), while hydration fetches the bytes with `read_media_from_leader` (next-by-subject raw gets on the chunk subject, no consumers, which a lagging replica could host) and still validates the digest. `put_media`'s dedup uses the same leader lookup and skips only live objects, so a tombstone or a stale follower entry never suppresses a write. End-of-round attachment sync (`sync_session_attachments` in the same file) relies on the same live-object check for refs that middleware or the tool server uploaded without a local worker copy, uploading the local blob only when the leader misses. A deployment that restricts JetStream subjects must allow `$JS.API.STREAM.MSG.GET.OBJ_harnx_attachments` for attachment writes and these fallback reads. The upload handler captures the session record at the first accepted part and re-reads it after each stored part whenever the session has a metadata record — a never-created owner (an upload that bypassed session creation) has no record to protect it and stores unrechecked — and when the session was deleted or replaced it purges the just-written object version (`harnx_blob_store::media::purge_media_version`), which deletes the object's metadata message with `STREAM.MSG.DELETE` and purges that version's chunks with `STREAM.PURGE`; credentials that upload attachments need those two subjects on the same stream as well. |
| Append a transcript entry | Retain the same message ID, payload, and CAS expectation through `recovery::retry_until`. Retry timeout/broken-pipe errors; a CAS conflict is authoritative. A cohort session's append also retries 10163, which a replicated stream's leader answers while it can't yet check the per-subject expectation. Its entry 1 also retries stream-not-found: that entry is published straight after the same handle found or created the shared stream, and on a cluster a server that has not yet learned of a new stream answers as if there were none. For later entries stream-not-found is final, and a handle that only opens logs is refused before it publishes entry 1 when the stream is missing. |
| Mutate session metadata | `cas::update` reads back an ambiguous acknowledgement from the stream leader. Matching persisted bytes confirm the write; an unchanged revision permits retrying the exact CAS. A different value or revision leaves the outcome unknown. (`cas::update_checked` re-runs the caller's lease-ownership check before each resend on an unchanged revision; see [Leases & Fencing](failover.md#leases--fencing).) |
| Renew a session lease | Retry the same deduplicated CAS only until the previously confirmed lease deadline. A conflict or expired deadline fences the worker; reconnect never restores lost ownership. |
| Invoke a tool | `rpc::request`, `RequestActivity`, and `ReplyTarget` confirm activity and acknowledge replies. Resend a completed result until receipt, never rerun the handler. A NATS 503 is not a reply receipt. |
| Renew discovery registration | `registry::refreshes` retains a separate pending renewal future so broker latency cannot block serving requests, controls, or shutdown. |
| Observe turn completion | Incremental transcript polling operates independently of live advisories. Durable coverage determines which prompt completed; a prior turn's advisory cannot complete an injected prompt. |
| Consume worker activations | Reopen the durable pull stream after errors/closure, replacing a consumer that can no longer deliver (see [Activation consumer recovery](#activation-consumer-recovery)); acknowledge according to the activation's durable admission and lease state. |

General recovery operations have a 15-second budget (`harnx_nats_common::recovery::RECOVERY_TIMEOUT`):
the window an in-flight broker operation — a leader read, a CAS retry, an RPC
awaiting its reply — keeps retrying a transient failure. It is an operation
budget, not a process startup budget: waiting for a live local `nats-server` to
publish its port, accept authenticated connections, or finish JetStream
recovery is unbounded and cancellable instead (see
[Local broker startup waits](#local-broker-startup-waits-visible-status-and-cancellation)).
RPC handler heartbeats renew
the activity deadline, so a healthy long-running handler has no imposed total
duration beyond its configured timeout. Results retain a bounded receipt window.
Loss of activity or exhausted recovery reports that the call's outcome is
**not known**; it does not prove that a side effect was rolled back or that a
descendant stopped. Interruption never depends on that answer: the session log
alone decides whether a turn ended.

Deploy the frontend, worker, and tool binaries together for this contract.
Older clients still receive ordinary replies, but an older server cannot provide
the activity receipts expected by a new long-running RPC caller. Restart all
local frontends for the persistent endpoint policy: an old broker owner still
deletes its discovery metadata at shutdown. No transcript variant is added.

Regression coverage lives in `nats_local_server/failover.rs`,
`local_worker_supervisor.rs`, `harnx-runtime/tests/it/interruption_fencing.rs`, and
`harnx-nats-common/tests/it/registry_ttl/recovery.rs`. Failover tests must retain
existing clients and in-flight work while removing the broker owner; reconnecting
a newly constructed client alone does not establish recovery.

### Activation consumer recovery

Workers pull activations through a durable consumer: the shared `workers`
consumer on `WORK_NOTIFY_<cluster>`, or a local worker's own consumer on
`LOCAL_WORK_NOTIFY_V2`. Two faults stop deliveries for good if a worker only
pulls again, and both leave activations queued with no receiver:

- **The stream or the consumer was deleted**, for example by an operator, by a
  cluster recovery that recreates streams, or because the consumer had no pulls
  for its one-hour inactive threshold. Open pulls end with `consumer deleted`
  and new ones with `no responders`.
- **The consumer is past the end of its stream.** A cluster recovery can
  recreate the stream, restarting its sequence numbers, while the consumer
  keeps its old position. The broker accepts pulls and reports no error, and
  updating the consumer keeps the position. In `nats consumer info`, the last
  delivered stream sequence is higher than the stream's last sequence.

`ActivationReceiver` (`nats_worker/activation_recovery.rs`) checks for both
before it reopens a failed pull stream, and once a minute while one is open.
Starting workers check the position too. For a missing stream or consumer the
worker runs the same `ensure_activation_consumer` as at startup. For a consumer
past the end, it deletes the consumer first, after a second reading confirms
the position. A new consumer delivers everything still in a cluster's work
queue, so an activation that was being handled can arrive again; the session
lease handles that as it does any redelivery. Activations that were in a
deleted stream are gone. If the broker doesn't answer a check, the worker keeps
the consumer it has.

The delay between attempts starts at 250 ms and doubles up to 2 seconds. A
worker logs `worker activation stream failed; reopening: ...` as a warning for
the first failure only (later ones at debug level), and `worker activation
stream recovered after <n> failed attempts` once a message arrives or the
stream stays open for 2 seconds.

### Local broker startup waits, visible status, and cancellation

Starting or recovering the local broker used to kill a healthy `nats-server`
after a fixed 15-second startup deadline; a large JetStream store recovering at
startup could never finish. There is no total startup deadline anymore. The
startup wait covers four observed phases — the child reporting its version,
publishing its bound port, accepting authenticated connections, and another
owner holding the lifetime lock — and waits as long as the owned child stays
alive. Status notices describe the observed phase, the child's PID where one is
known, and elapsed wait time; they never claim JetStream is rebuilding, because
slowness alone is not evidence of recovery. The first notice appears after 5
seconds and repeats every 10 seconds in the same wait episode.

- **Manual exit.** Every waiting caller can stop waiting: press Ctrl-C to
  interrupt a Cmd-mode wait or exit a waiting TUI through its normal cleanup.
  Notices say so. A wedged child may wait indefinitely by explicit user choice;
  periodic status and cancellation replace the automatic deadline failure.
- **Caller vs owner cancellation.** Cancelling one caller drops only that
  caller's wait. The broker acquisition itself is owned by the frontend
  execution scope, not by any request, so a cancelled caller never kills a
  startup another caller still needs, and a turn/request abort cannot poison
  later broker recovery. Real frontend shutdown is different: it joins the
  startup/recovery task, stops and reaps the owned child before releasing the
  lock, and prevents any late ready publication, so another process can take
  over ownership afterwards.
- **Retries stay bounded where they should be.** Genuine child exits and
  definitive startup or configuration errors still fail fast with diagnostics
  and keep the existing finite spawn-attempt policy. Per-attempt connect and
  flush probes stay short (1 second) and retry against the same live PID
  instead of tearing the child down; the child's exit is checked between
  attempts. Shutdown keeps its bounded stop/escalation path.
- **Fresh callers during recovery.** A new managed-local caller waits for the
  current readiness generation — it never accepts a cached ready state, an
  unchanged nonce, or a held lock as proof of authenticated reachability. If
  its connection fails during an owner transition, it returns to the patient
  acquisition path instead of failing through the shared connector's
  recovery-operation budget; remote/HTTP/A2A callers keep their existing
  connector policy. The managed-local wait itself also sits outside the
  bounded operation budgets that start only after readiness: the 15-second
  session-id reservation, the 10-second session listing, and the worker
  operation/activation deadlines.
- **Where notices appear.** Broker wait notices go to stderr during Cmd
  operation and TUI bootstrap, before the terminal is set up, so they are
  visible during slow startup and `--final-only` output on stdout stays
  machine-readable; once the TUI is live they route as ordinary notices. A
  TUI whose initial history load failed repairs its transcript after the
  broker returns — the first successful stream attachment schedules a
  read-only history reload in the background, failures leave the displayed
  transcript alone and retry, and no restart or new turn is needed.

### Scoped startup/recovery timeout audit

Task-scoped audit for #2922, recorded 2026-11-26 against branch
`local-broker-restart-loop-nats-server-is-killed` (`13b32b329` plus the
uncommitted T4 documentation). Each row was rechecked against current code at
the named symbol; this is not a claim that every timeout in the repository was
inspected. Dispositions other than "keep" are follow-up work candidates, not
changes made by this fix: the contracts below are independent subsystems.

| Site / symbol | Budget | Purpose | Progress on expiry | Retry / cancel / status | Disposition |
| --- | --- | --- | --- | --- | --- |
| `harnx-runtime/src/nats_local_server.rs` + `nats_local_server/wait_notice.rs` startup waits | none (formerly 15s `PORT_REPORT_TIMEOUT`/`STARTUP_TIMEOUT` total deadlines) | wait for version probe, port report, authenticated readiness, or another owner | never discarded while the child lives; notices at 5s then every 10s; Ctrl-C cancels the individual waiter; frontend shutdown reaps the owned child before unlock | fixed by this change (#2922 T1/T2) |
| `nats_local_server.rs` `CONNECT_TIMEOUT` | 1s per attempt | per-attempt connect/flush probe | probe failure retries the same live PID; child exit between attempts fails fast | keep |
| `nats_local_server.rs` `SHUTDOWN_TIMEOUT` | 5s | stop/escalate the owned child during shutdown | shutdown correctness; unlock still requires reaped child | keep |
| `harnx-nats-common/src/recovery.rs` `RECOVERY_TIMEOUT` | 15s | retry window for in-flight broker operations (leader reads, CAS, RPC with heartbeats) | reports outcome "not known"; never rolls back a side effect | keep; operation budget, distinct from startup (see above). Managed-local acquisition was moved outside it |
| `harnx-nats-common/src/connect.rs` `NatsEndpoint::connect` | 15s initial connect recovery | bound the first connect of a remote/HTTP/A2A endpoint | reconnect options keep retrying afterwards; connect no longer waits before the first attempt (#2918) | keep for remote endpoints — an externally operated broker outage must surface as an error, and a silent unbounded remote wait would have no local status to show. Managed-local initial readiness no longer routes through it |
| `harnx-runtime/src/config/paths_split.rs` `reserve_new_session_id_with_timeout` | 15s reservation, 3s per attempt | bound the actual session-id reservation operation | managed-local acquisition/readiness now happens outside the budget and is caller-cancellable (T1); the reservation itself stays bounded. On the local cluster only failures a broker hand-off can produce are retried (`config/reservation_retry.rs`); any other is returned at once, and the timeout error carries the last failure an attempt returned | keep |
| `harnx-runtime/src/config/session_ops_split.rs` `REMOTE_SESSION_LIST_TIMEOUT` | 10s | bound the session listing after readiness | readiness wait outside the budget (T1/T2); listing stays bounded | keep |
| `harnx-runtime/src/nats_worker/tool_supervisor.rs` `TOOL_STARTUP_TIMEOUT` | 15s | wait for a spawned tool server's registration | `SupervisorLauncher::start` (`server_reconciler/supervisor_launcher.rs`) fails the launch, dropping the supervisor kills the child, and the reconciler reports the server unavailable (tools degraded for that activation) until a later activation starts it again; no wait status to the user. (`ToolServerSupervisor::retry_unregistered`, which would re-wait a live child, has no callers) | can abandon healthy progress if a tool server legitimately needs >15s to register — follow-up F2 |
| `harnx-runtime/src/nats_worker/daemon_runtime.rs` `SESSION_TOOL_SERVER_START_TIMEOUT` | 20s | session waits for a tool server another session is still starting | same degraded-tools fallback | keep, revisit together with F2 |
| `harnx-runtime/src/nats_worker/activation_transport.rs` `WORK_NOTIFY_ACK_WAIT` / `ack_wait` | 30s | activation acknowledgement and redelivery correctness | delivery semantics, not startup; max-deliver and backoff rules apply | keep |
| `harnx-mcp-bridge/src/lib.rs` `INITIALIZE_TIMEOUT` / `LIST_TOOLS_TIMEOUT` | 30s / 10s | MCP handshake and tool listing; warns every 5s while a handshake is outstanding; on timeout the wrapped child is torn down with the transport | can kill a healthy MCP server that is slow to initialize, discarding its startup progress; no cancellation short of the caller's abort | follow-up F1 |
| `harnx-client/src/llama_server/process.rs` `wait_until_ready` (`DEFAULT_READY_TIMEOUT`) | 300s (configurable) | wait for llama-server health on its socket; child exit fails fast | no wait notice and no in-wait cancellation during the silent 5-minute window | follow-up F3 |
| `harnx-runtime/src/local_orchestrator.rs` `wait_for_readiness` | unbounded while the worker lives | local worker startup | notices after 5s, every 10s; abort checked between polls | keep — this is the precedent the broker wait now follows |

Follow-ups, ranked by user impact, each a separate design and change:

- **F1 — MCP bridge startup patience.** A healthy MCP server needing more than
  30s to initialize is killed. Mirror the broker wait: visible status, caller
  cancellation, and no total deadline for a live child that is still making
  progress. Constraints: tools must be known before the agent loop runs, the
  tool-supervisor registration deadline interacts with this one, and the
  progress warning currently only logs — surfacing it to the frontend needs
  worker-side notice plumbing.
- **F2 — tool-server startup patience (15s/20s pair).** A tool server slower
  than 15s leaves its tools missing for the activation. Constraints: the
  activation ack window and the session start timeout must grow together,
  startup retry must not double-register a server, and the current
  degraded-tools fallback is safe, so the deadline is wrong only for slow
  starts.
- **F3 — llama-server readiness status.** Add the same notice cadence and a
  cancellable wait to `wait_until_ready` without changing the 300s default or
  the fast-fail on child exit. Constraints: model-server lifecycle is out of
  scope for the broker fix and any change must keep a genuine hang bounded by
  user choice, not a silent deadline.

Timeouts serving different contracts were reviewed and left intact on purpose:
leader reads / CAS / RPC retry windows (`recovery.rs`), session leases (~30s
TTL, ~10s renewal, reclaim by proof-of-death), shutdown escalation, daemon
tool-server registration (90s KV TTL refreshed every 30s, so a terminating
replica cannot delete a shared registration), activation ack/redelivery, and
lease acquisition timeout (`nats_lease_acquisition_timeout_secs`, 60s default).
These bound correctness of in-flight operations, not healthy startup progress,
and removing them would create split-brain or lost-work risks.
