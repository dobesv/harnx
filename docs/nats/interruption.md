# Interruption and cancellation

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Request cancellation and understand fenced appends and tool cleanup.

## Interruption

Stopping a turn is one durable append. A `Cancel` entry in the session log
terminates the turn in progress at its sequence, and nothing else — no side
bucket, no lease state, no in-memory flag — gets a say. Any process that can
read the log can see that the turn was stopped, which is what makes an
interrupt survive a worker crash, a frontend restart and a broker reconnect
without a coordination protocol between them.

`sessions.{id}.control` still carries an `Interrupt` message, but only as a
latency hint so a live worker reacts in milliseconds instead of on its next
read. A worker that receives one re-reads the log and acts only if a `Cancel`
is really there. Losing that message costs nothing.

### The model

A turn starts with the first user `Message` after the previous terminator and
ends at the next one; a *terminator* is a `TurnEnd`, an `Error` or a `Cancel`.
A `Cancel` at sequence `S` ends the turn running at `S` and is that turn's
terminator — an interrupted turn never gets a `TurnEnd`. User messages queued
before `S` stay in history but never run as a turn of their own; they are input
for whatever the user does next. A tool call is complete once some `ToolResults`
entry carries an output for its call id, real or placeholder, and complete calls
are never cancelled and never replayed.

`harnx_core::session_reconstruct::TurnStatus` is the one classification every
component derives from the log rather than from each other: `Idle`;
`InterruptedPendingWindUp { cancel_seq, cancellation_id, orphans }`, meaning the
last terminator is a `Cancel` and some earlier `ToolCalls` has no results
anywhere in the log; or `InFlightResumable { orphans }`, meaning a user message
follows the last terminator.

A `Cancel` carries a fence token (0 when the writer holds no lease, the normal
case for frontends), an optional `cancellation_id`, and an optional
`requested_by` label. The cancellation id is minted per interrupt request and
is stable only within that request: it doubles as the append's `Nats-Msg-Id`,
so the internal retries of one conflict loop are deduplicated by it. Pressing
Ctrl+C a second time is a new request and mints a new id. Older entries that
have only the fence token still deserialize.

### Fenced appends

Every turn append by a worker or a frontend is fenced on the tail the writer
last observed: `Nats-Expected-Last-Sequence` on a `SESSION_*` stream, and a
per-subject expectation on the session's prefix for a cohort session. It also
carries a stable `Nats-Msg-Id` so a lost publish acknowledgement is recognised
rather than written twice.
(`append_event_async` and the worker's unfenced path remain for lease-less
callers that own no turn and so have no tail to fence against.) `append_fenced`
returns either the sequence it landed at or a `Conflict` carrying every entry
that appeared past the expected tail, so the loser of a race decides by reading
what actually happened instead of retrying blindly. A worker's own fenced appends
to one session take turns rather than race (a `Cancel` excepted), so the
conflicts below come from other processes and from writers queued ahead; see
[Sessions](../development/sessions.md).

| Writer | On conflict |
| --- | --- |
| Worker, turn output (assistant `Message`, `ToolCalls`, `ToolResults`, `TurnEnd`, `Error`) | A newer `Cancel` ended the turn: abandon the entry with a `TurnInterrupted` error and wind up. Everything else is legitimate tail movement — queued user input, a HITL decision from the control listener, a sub-agent or handoff marker written through another handle on the same lease — so re-read, advance the expected tail and retry, up to 8 rounds. |
| Worker, wind-up `ToolResults` | Keep going even past a second `Cancel`: the log still owes those calls a result. A conflicting `ToolResults` that already answers any of the same calls IS this wind-up, whoever wrote it, so its sequence is adopted rather than a second answer appended. Byte equality would not do: two workers closing the same round out stamp their own timestamps, and a reply that reached the journal in between turns a placeholder into a real result. The publish also carries a message id derived from the session and the `Cancel`'s sequence, so a replacement worker racing the original is deduplicated by the broker before the tail check runs at all. |
| Frontend, user `Message` | Advance the tail and retry. A `Cancel` in between just makes the message part of the next turn. |
| Frontend, cascade, or worker aborting locally, `Cancel` | A terminator already in the tail settles it. If that terminator is a `Cancel` carrying our own `cancellation_id`, our acknowledgement was lost and the append counts as accepted. Otherwise retry at the new tail. |

Worker appends additionally check that the worker's local lease is still held
(`is_held()`) and stamp its KV revision as `fence_token` on entries that carry
one. Lease-key CAS keeps two healthy workers from concurrently renewing the same
lease, while `append_fenced`'s stream-tail compare-and-swap closes the
check-then-write race against a `Cancel` that lands mid-append (it does not
atomically verify current lease ownership on the broker; see
[Leases & Fencing](failover.md#leases--fencing)).

### Requesting an interrupt

`nats_session::interrupt_session` is the only way in, used by the TUI, the web
UI through serve, the one-shot CLI and the sub-agent tool. It reads the log's
last entry, decides, and returns an `InterruptOutcome`: `Idle` when no user
message follows the last terminator, so there is no turn to stop and nothing is
appended; `Accepted { cancel_seq }` when the `Cancel` landed; or
`AlreadyInterrupted { cancel_seq }` when one already terminates this turn.
Calling again with the same `cancellation_id` is harmless. The last entry is
all it reads: a `TurnEnd` or `Error` means idle, a `Cancel` means already
interrupted, and anything else is treated as a turn in progress and fenced on
that sequence, so a completion that lands in between rejects the append and is
re-read from the conflict. An idle session whose last entry is a mutation or
control entry therefore gets a stray `Cancel`, which the protocol tolerates;
that is the price of keeping the transcript's length off the interrupt's path.

After an accepted append it fires two best-effort wake-ups and waits on neither:
the control hint above, and a **wind-up activation** targeting
`requested_seq = cancel_seq`. A live worker settles that activation as already
running; if no worker holds the lease, one activates, finds
`InterruptedPendingWindUp` and closes the turn out. That is how an interrupt
crosses a dead worker without anyone walking a tree of operations — each
session's own worker cancels its own calls, and the sub-agent tool's cancel
interrupts the child session the same way one level down.

### Failover vs user cancellation

Worker session execution distinguishes **failover** from **user cancellation**
because confusing them causes work loss.

- **User cancellation** (`AbortSignal` with `aborted_ctrlc()` /
  `aborted_ctrld()`): writes a durable `Cancel` to the session log and
  requires a held lease so the `Cancel` is fenced. Turn disposition is terminal
  ACK — the session is done and no replacement worker will resume it.
- **Failover** (`AbortSignal` with `aborted_failover()`, or lease lost):
  local execution aborts **without** writing `Cancel`. Turn disposition is
  non-terminal NAK (`Nak(None)`) so a replacement worker resumes from the
  journal. Never send terminal ACK once failover is latched.

The `FinishCause` enum (`execution_control.rs`) encodes this distinction:
`UserCancelled` vs `Failover(Shutdown|LeaseLost)`. Only `UserCancelled` and
`Completed{settled:true, has_queued_input:false}` produce terminal ACK.

### What the worker does

**Session watcher** (`nats_worker/session_watcher.rs`). Each activation follows
the session's log (`NatsSessionLog::follow_after`), starting just after the tail
observed at activation and independent of whatever the turn is awaiting.
Entries this worker wrote itself are skipped. A user `Message` only sets a
pending-input flag, because the turn loop reloads the tail at each tool round
and again at its drain check; queued input is folded in there without the
watcher having to interrupt anything. A `Cancel` snapshots the calls in flight,
hands the cancel publishes to a detached task so they survive the watcher being
torn down, then fires the abort signal. Its cursor advances per message, so a
broker hiccup resumes just past the last one delivered rather than replaying
and re-cancelling.

**Wind-up** (`nats_worker/wind_up.rs`). A `Cancel` ends the turn but leaves the
log owing a result for every call the turn had already made, and a transcript
whose last `ToolCalls` is unanswered cannot be replayed to a model. The lease
holder looks each interrupted call up in the invocation journal by session, tool
round and tool-call id — a row is keyed
`sessions.<session>.<round>.<tool call>.<wire call id>`, so the journal lists
only the interrupted rounds' rows — then appends
exactly one `ToolResults` entry: a call that finished while the interrupt was
travelling wrote its result to the journal rather than the log, so that real
output is recovered and used; every other call gets the placeholder
`{ "error": "tool call interrupted by user", "cancellation_id": … }`. It emits
`TurnEvent::Interrupted`, which frontends treat like `Ended` for busy state, and
the lease is released once it is done. No `TurnEnd`, no model call.

Cancels are resent on the way through. While a wind-up is still owed, every
attempt sends an idempotent cancel for each interrupted call the journal has no
reply for — the previous worker may have died between cancelling some calls and
writing their placeholders, and a remote tool may still be running. Once the
`ToolResults` entry is durable, nothing is resent again. A tool that finishes
after that point still records its reply in the journal, where the first reply
written wins, but no one reads it: the transcript already answers that call, and
the turn it belonged to is over.

A journal read that fails abandons the whole wind-up rather than writing a
placeholder over a result it simply could not see. Nothing is appended, so the
turn stays `InterruptedPendingWindUp` and the next activation does the wind-up
over again. That is safe because the reverse case is also handled: once a
wind-up has appended its `ToolResults`, the orphans are answered, so a second
pass reconstructs `Idle` and writes nothing.

The model is told why the round ended. A `Cancel` renders into model context at
its log position as `[Runtime note] The user interrupted this turn. Incomplete
tool calls above were cancelled.` With the per-call placeholders beside it, each
carrying its call's partial result when the tool recorded one, that is enough
for the model to make sense of a tool round that came back with no real answers.

**Activation.** `activation_preflight.rs` winds an interrupted turn up before
anything else may run for that session. A pure wind-up acknowledges the
activation and stops there; a wind-up with a steering message queued behind the
`Cancel` continues into the turn loop, which now sees an idle session with
pending input. An activation whose `requested_seq` names a `Cancel` already
wound up is acknowledged as covered.

### Cancelling tools and sub-agents

Cancellation travels one level at a time through the tool protocol, never by
inspecting a tree. `ControlMessage::cancel(server, session_id, call_id,
cancellation_id)` goes to the server's control subject
(`harnx.v1.{instance}.tools.control`) and is answered with a
`CancelAcceptance`: `Accepted`, `AlreadyFinished`, `Rejected { reason }`, or
`Unknown { reason }` meaning the cancel may have committed and should be retried
with the same id. Acknowledgements are for logging; no caller blocks on one.

Each tool decides what cancel means — bash kills a process group, MCP sends
`notifications/cancelled`, the sub-agent tool interrupts its child session, a
third-party tool stops whatever remote work it started. A tool that begins
durable work first records a **checkpoint**, its own resume handle, in the
invocation journal under `(session_id, call_id)`, and the framework hands that
checkpoint back on every later cancel or replay so the tool can act after any
process restart.

A tool server that receives a cancel for a call it is not running does not
shrug. It reads the journal row: a recorded reply answers `AlreadyFinished`, no
row at all answers `Rejected { "unknown call" }`, and otherwise it builds an
invocation from the stored checkpoint and calls the toolset's own `cancel`
(`harnx-toolset-server/src/control.rs`). That **orphan cancel** path is what
stops a call after the process that started it is gone. Cancellation is
idempotent throughout: a call may be cancelled any number of times, with the
same or different cancellation ids. The acknowledgement can change as the call
progresses, for example from `Accepted` to `AlreadyFinished`.

A second control kind, `ControlKind::NewMessage`, is not a cancel. A tool whose
spec carries `harnx:stop_on_new_message` (bash `spawn`/`wait`, command templates
with `on_user_message: terminate`, time `wait`/`wait_until`, the sub-agent
`session_send`/`session_wait`) opts in to being ended
early when a new user message arrives for the waiting session. The worker sends
the control message to the server, which trips the call's `new_message` token;
the call then returns its normal result with `stopped_by: "new_message"`. It
records no cancellation and does not end the turn, so the model reads the
message on its next step. A call that opted in and sees a message already
pending at admission gets the same effect from the `harnx:new_message_pending`
request capability. Older servers drop the unknown control kind and the wait
runs to its limit, as it does over the k8s-sandbox proxy and MCP stdio routes,
where the opt-in is stripped. A server that receives `NewMessage` for a call it
is not yet running answers the retryable `Unknown`, and the worker resends it a
bounded number of times. Unlike bash background waits, an opted-in foreground
command template terminates and reaps its process group before returning
`status: interrupted` with partial output; re-run the template to wait again.

Dropping a NATS tool response wait before completion (for example, at a script
deadline) removes its in-flight registration and schedules a fire-and-forget
cancel through this control path. Dropped waits and explicit aborts publish the
same cancellation three times, 100 ms apart, with a one-second timeout per
publish. These bounded retries cover short admission races: an unknown-call
rejection leaves no pending-cancel tombstone, and an orphan `Accepted` can run
before the live invocation is registered. Retries do not wait for an
acknowledgement or stop on a successful publish. Admission delayed beyond this
retry window can still miss the cancellation.

Completion removes a reservation only when the wait still owns it. Completed
waits and replaced reservations do not schedule another cancel batch. Failover
also suppresses cancellation so a replacement worker can resume the remote
invocation.

Sub-agents are an ordinary tool whose checkpoint holds the child session id.
Both the live cancel and the orphan `cancel` read that checkpoint and call
`interrupt_session` on the child with `requested_by = "parent:<session_id>"`.
Each of those is a fresh interrupt request with a cancellation id of its own —
the cascade is not one id travelling down a chain, and nothing correlates the
levels by id. The one place a parent's id is reused is the ancestor check: a
child that finds its parent's invocation interrupted appends its own `Cancel`
carrying the cancellation id it read off the parent's log. The child's worker —
live, or revived by the wind-up activation — then cancels its own calls in
turn, and that recursion is the entire cascade. A sub-agent call writes nothing
to the parent's log; the parent model learns the child's session id from the
call's output, or from its partial result when the call does not succeed.

Tool calls made with no parent session (the direct stdio client) get no
checkpoint, no control subject and no orphan-cancel path. Nothing owns a session
log for them, so there is no interrupt to carry.

### Live events

Advisory events are fenced by sequence, not by identity. `LiveEventState`
records the `Cancel`'s sequence through `accept_interrupt`, and `should_render`
drops any envelope whose `after_seq` is below it. A worker that has not yet seen
the `Cancel` cannot have appended anything at or after it, so that comparison
removes exactly its stale in-flight chatter.

The fence is a sequence in one session's log, and every log numbers its
entries from 1, so a client following several sessions keeps one
`LiveEventState` per session: `fork` re-attaches to the same session and keeps
its fence, and any other session starts from `LiveEventState::default()`. The
TUI keeps one for its root session, replaced when the root changes, and one for
each sub-agent session it monitors. A fence borrowed from another session
silently drops this session's advisories until its log passes the borrowed
sequence. Durable reconciliation still arrives, so in the TUI the symptom is a
transcript that stops mid-turn while finished sub-agent rows keep appearing.

### Upgrading from the execution-control gate

The internal tool protocol is **v5**. A tool server that registers under
another version fails discovery loudly with "incompatible tool protocol … upgrade
workers and tool servers together", so none of its tools load at all. Deploy
workers, tool servers and frontends together.

The `harnx_execution_control` KV bucket is never created or read again.
Operators delete it once:

```bash
nats stream rm KV_harnx_execution_control
```

Nothing is migrated. Existing session logs stay readable: old `Cancel` entries
carrying only a fence token deserialize fine, and old orphan `ToolCalls` are
still repaired on load with lost-response results. Session metadata written
while worker commits went through the old ledger carries a `worker_projection`
key; it is accepted on read so those records still load, nothing consumes it,
and it is never written again.
