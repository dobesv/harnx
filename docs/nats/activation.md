# Activation dispositions and delivery

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Understand activation acknowledgement, redelivery, and delivery limits.

### Activation dispositions

An activation's final JetStream acknowledgement determines whether a
replacement worker may resume:

- **Progress ACK** (`AckKind::Progress`): sent immediately when a worker
  receives the activation, then every `ack_wait/3` (10s in production) while
  the session runs. Prevents redelivery during normal execution.
- **Terminal ACK** (`AckKind::Ack`): the session is complete; no replacement
  worker will resume. Used for `UserCancelled` and
  `Completed{settled:true, has_queued_input:false}`.
- **Terminal NAK with Term** (`AckKind::Term`): the activation cannot succeed.
  Malformed payloads are terminated without a session-log write. A refusal
  (see below) and the tenth failure before a turn starts are terminated only
  after persisting `SessionLogEntry::Error`. A typed broker/stream size rejection
  is terminated on its first failure, with an `Error` entry when that entry can
  be appended. An activation past the delivery limit is terminated without one.
- **Non-terminal NAK** (`AckKind::Nak(None)`): failover path. The replacement
  worker resumes from the journal. Used for lease loss and shutdown.
- **Busy NAK** (`AckKind::Nak(10–12s)`): the fallback for busy deliveries past
  a worker's waiter capacity or busy-wait budget, and the handback when a lease
  race on the wind-up or failure-budget preflight finds another holder (see
  below). The delivery goes back to JetStream; it does not consume the failure
  budget. A busy NAK doesn't itself trigger the worker's 100-delivery
  termination, but it increments JetStream's shared delivery count, so one
  later non-busy error can reach that limit. A busy-only cycle is bounded by
  the consumer's `max_deliver` (200).
- **Delayed NAK** (`AckKind::Nak(0.1–2s)`): exponential backoff for failures
  before a turn starts, claim errors and rejected settlements. Retries with
  increasing delay up to 2s maximum.

A typed size rejection skips the failure budget, both before and during a turn:
redelivering the same oversized entry cannot make it fit. The worker tries to
record the failure, then terminates only that delivery even if the diagnostic
`Error` entry also exceeds the size limit. Later user messages still start new
activations; termination does not disable the session.

Other failures between claiming the lease and starting the turn count toward a
budget of ten, including loading the session's metadata, freezing its run
limits, recovering a child result that completed before its deadline and
arming the invocation's deadline. A refusal is a failure no redelivery can
change, so it doesn't wait for the budget: the second delivery that refuses
the activation records it and terminates the activation, and the metric counts
it as `harnx_activation_claims_total{outcome="refused_term"}`. Waiting for a
second refusal costs one redelivery and keeps a single wrong read from failing
a prompt for good.

A prompt with no durable run admission is refused. Frontends write the
admission before they append the prompt, so a prompt in the log without one
was sent before run admissions existed, or by a path that skipped admission.
The `Error` the worker records says so and asks for the prompt to be sent again,
which admits it as a new run. A session that was mid-turn when its cluster
moved to a version with run admissions ends that way when a worker next picks
it up, unless its activation is past the consumer's delivery limit (see
"Delivery limits" below). Workers never run such a prompt under default limits, because
that would have the worker grant run authority only a frontend may grant, and
would let a sub-agent whose admission went missing outlive its parent's
deadline. Admission reads go to the stream leader (see "Read a record that was
just written" in the [recovery table](recovery.md#recovery-contract-and-shared-implementation)), so a missing admission is not a
replica that hasn't caught up yet.

Admission also refuses caller-supplied message ids that use the reserved
`runtime-note-v1-` and `timing-v1-` prefixes, on both the ordinary prompt path
and fixed-ticket admission (`prepare_fixed_admission`, restored tickets, append
and reservation). A prompt filed under a reserved prefix would be skipped by
every executable-prompt check and never run. Internal compaction re-logs copy
ids verbatim without passing through admission, so runtime notes and timing
rows keep their reserved ids.

A user row's identity is its stable message id, and compaction re-logs kept rows
under that id at fresh sequences. The admission-side consumers — replay's
pending-input reconstruction (`seed_settled_user_ids` in
`session_reconstruct.rs`), the mid-turn fold (`fold_new_user_messages_since`),
`pending_prompt_admission_checks`, and `invocation_prompt_seq`
(`repeated_user_row_copies` in `nats_session_metadata/admission.rs`) — all key
an id to its first effective occurrence and treat later copies as history. The
sites must agree: if one picks a compaction copy as an invocation's prompt, the
answered admission looks non-terminal and the next prompt coalesces into the
completed invocation.

Mid-turn injection follows the same rule. The worker's tool-round callback
selects durable, admitted rows and input preparation pushes them into session
memory verbatim (`Input.injected_user_messages`, ids and log seqs intact),
never as fresh ID-less text: a later compaction re-log would persist ID-less
user rows that no admission path can verify, failing with "injected user row
has no admission identity" (issue #2493). Legacy ID-less rows written by that
bug still fail closed; they are repaired by starting a clean turn, not by
trusting the `[Runtime note]` text prefix, which user prompts may legitimately
mimic.

The ten-failure limit is counted in the `harnx_activation_failures` KV bucket
(`activation_failure.rs`, one-hour TTL per key). If a worker can't read or
update that bucket, it logs a warning and retries the activation with a
delayed NAK. The budget isn't enforced while the bucket is down, so an
activation that keeps failing before its turn starts goes on until the delivery
limit ends it, without an `Error` on the session. Watch worker logs for either
of these warnings:

- `activation failure counter unavailable for '<session_id>': ...` (metadata
  preflight)
- `failed to count activation failure: session_id=<session_id> error=...`
  (session setup)

Repeated warnings for the same session mean that activation is cycling. Restore
the bucket (check JetStream health and KV permissions) and the limit applies
again from the next failure.

#### Busy waiting

An activation whose session is busy — running on the same worker, or leased by a
foreign worker — is not NAKed back into the broker. The worker parks it on a
busy waiter (`daemon_runtime/busy_wait.rs`): a task outside the admission
permits that keeps the delivery's progress heartbeats going, so JetStream
holds the delivery and `info.delivered` stays frozen at its current count. No
broker round trip happens while parked, and the parked interval doesn't advance
the delivery count or trigger the worker's delivery limit. A delivery whose
heartbeat has stopped — a wind-up
lease lost mid-claim — is never parked: it is handed straight back, because
JetStream would redeliver it behind a sleeping waiter. A heartbeat that stops
while the waiter is already asleep is handled the same way: the sleep watches
the heartbeat task, and the delivery is handed back the moment it stops, not at
the next recheck — the recheck can fall past the acknowledgement deadline. The
waiter wakes on
this worker's own session release (a turn finished, or an admission claim
gave up its reservation without acquiring a lease), on the lease key
disappearing from KV (foreign release, or TTL expiry after a crash), or on a
recheck timer that runs at the lease TTL (clamped to at least one second) to
cover a dropped watch; every wake re-runs the full claim path, so
live-holder exclusion and stale-holder fencing are exactly those of a fresh
delivery. Renewal Puts on the lease key are ignored while parked — only a
delete wakes the waiter, the recheck deadline is absolute across them, and the
busy-wait budget caps the sleep, so a still-busy delivery is handed back when
the budget expires rather than after another recheck interval. The waiter also
claims once immediately after parking, so a release that lands between the
busy check and the registration cannot cost a recheck interval. Parked
waiters are bounded per session (default 4) and in total (the per-session
capacity times the worker's admission concurrency, 32 by default); the
capacity and the six-hour busy-wait budget are currently test-tunable only,
not operator settings. Shutdown sends parked waiters an un-delayed NAK. Below
the consumer's `max_deliver` (200), another worker can receive the delivery on
a shared route. On a worker-targeted route, another frontend's worker cannot
receive it; recovery requires the owning frontend to restart a worker on the
same route. A waiter that reaches the settlement timeout during normal shutdown
is aborted and joined; its slot is reconciled, and an unsettled delivery is
redelivered after its ack wait on the same consumer route while below that
limit.

Aborting the daemon future cancels the shutdown token, but skips
`finish_worker_shutdown` and its waiter-settlement timeout. Waiter settlement
is not bounded by that timeout when the daemon future is externally aborted.

#### Delivery limits

A worker terminates an activation instead of handing it back once JetStream
has delivered it 100 times (`MAX_ACTIVATION_DELIVERIES`): a preflight read
failed, the claim failed or the settlement was rejected. Busy deferrals are
exempt from the worker's delivery-limit termination: parking preserves the
current JetStream delivery count, which may already exceed one after an earlier
redelivery. Busy NAKs that fall back to the broker (waiter overflow, or the
busy-wait budget expiring while the session remains busy) also don't trigger that worker
limit, but they still increment JetStream's shared delivery count. After enough
busy redeliveries, one claim, preparation, preflight or settlement error can
reach the worker's 100-delivery limit and terminate the activation. A busy-only
cycle remains subject to the consumer's own `max_deliver` backstop (200). The worker logs
`terminating activation after <n> deliveries instead of redelivering it` with
the session and counts
`harnx_activation_claims_total{outcome="delivery_limit_term"}`. Shutdown NAKs
don't trigger this worker limit. Below the consumer's `max_deliver` (200), a
rolling deploy can hand an activation back for redelivery; at that limit, a NAK
doesn't guarantee another delivery.

The activation consumers carry their own limit as a backstop: `max_deliver`
200, and a backoff that keeps the 30s ack wait for the first 30 deliveries and
then grows to 60s, 120s and 300s. NATS uses the backoff entry in place of the
ack wait, and it measures a delayed NAK against it: a NAK asking for `delay`
on delivery k comes back after `delay - ack_wait + backoff[k-1]` (for this
consumer, exactly `delay` on the steady deliveries). Past the steady entries
the cadence slows to the backoff itself — a busy NAK on delivery 100 comes
back after roughly five minutes — and a session busy for longer than the
busy-wait budget hands its queued activations back to this cadence. A
redelivery that remains busy can park again with a fresh six-hour budget when
waiter capacity is available.
JetStream's limit only stops activations no worker settles, such as one
that crashes every worker that takes it, and it does so without logging
anything.

Workers apply this configuration when they start, with `create_consumer`,
which updates a consumer an earlier version created without a limit.
`get_or_create_consumer` returns an existing consumer unchanged. An activation
already delivered more than 200 times when a worker updates its consumer is
never delivered again, even if the limit is raised later, and NATS 2.12.5 and
later keep it in the stream. On a cluster that had activations cycling before
the upgrade, those are the ones past the limit: no worker refuses them or
records an `Error`, so whoever waits on them is not told. Remove them with
`nats stream rmm <stream> <seq>`. A new message to an affected session starts a
new run as usual.

**Remote tool calls must not be cancelled on failover.** When a worker receives
a failover abort signal, `NatsToolProvider::invoke_tool`
(`nats_tool_provider.rs:276-280`) checks `!abort.aborted_failover()` before
publishing a remote cancellation. Abandoning only the local wait lets the
replacement worker recover the tool result from the invocation journal. A
remote cancel would journal an interruption the replacement mistakes for the
tool's outcome.
