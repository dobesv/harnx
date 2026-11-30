# Multi-client sessions

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Reflect busy state and reconcile pending or interrupted tool calls.

## Multi-Client Support

Multiple clients can attach to a single session:
1.  Clients replay the **durable history** from the JetStream stream.
2.  Clients subscribe to **live advisory events** on `sessions.{id}.events` for real-time updates (streaming chunks, tool progress).

Late-joining clients automatically converge to the same state by replaying the durable log.

### Busy-State Reflection for Remote Workers

The Web UI's promptless AG-UI run (`POST /v1/agents/:agent/sessions/:session`
with `Accept: text/event-stream`) chooses its follow path from local run
ownership and durable pending input, not just the session lease:

- **Local actor running**: the SSE stream follows the `SessionActor` broadcast,
  which emits real-time `AgentEvent`s from the model/tool loop.
- **No local run + remote lease active or unanswered durable prompt**: the
  endpoint attaches to `SessionEventStream` before waiting for a worker. It
  translates eligible advisories to AG-UI frames and polls durable history. A
  `TurnEnd` whose `through_seq` covers the prompt, a later `Cancel` or `Error`,
  or retraction settles the attachment. If a short turn completes between
  lease polls, the stream hydrates its durable output before finishing.

`session/get` reports unanswered durable input as `running` even before a
worker claims the lease. This means work is outstanding, not proof of a live
worker. Both actor-owned turns and remote attachments bound their initial
claim wait with `nats_lease_acquisition_timeout_secs` (default 60 seconds).
An unclaimed attachment emits `RUN_ERROR`, never a false `RUN_FINISHED`, when
that budget expires. Increase the budget for slow worker startup or queue
backlogs. The timeout ends observation, not the durable prompt, which may run
later. Clients must distinguish `RUN_ERROR` from successful completion.

Once the configured claim budget has passed with no lease, `session/get`
itself stops reporting `running` and reports
`state: { "status": "stalled", "reason": "unclaimed", "prompt_seq": … }`.
Editing the pending prompt does not reset that budget: the replacement row
carries no timestamp and no admission of its own, so its age is read from
the original prompt's admission.
A turn with worker output in the log reports `"reason": "worker_lost"` if no
lease is present and the last timestamped worker write is at least the
follower watchdog's grace old. An approval decision records no timestamp, so
a turn whose newest worker row is the decision reports `running` until a
later timestamped write. Both are read-time derivations from the log
and the lease sample, identical on every replica and after an actor reap: no
terminal entry is invented, so a worker that claims the prompt afterwards
turns the state back to `running` on the next read. `canPrompt` and
`canCancel` stay true, and `last_turn` keeps describing the last `turn_end`,
`error` or `cancel`, so a stalled turn never masquerades as one that finished.

Both deadlines are judged against wall-clock timestamps read from the log and
the metadata store, so they assume the writer's clock and the reader's clock
are within seconds of each other (NTP-synced hosts). The lease sample is the
primary signal, so skew alone cannot fabricate a stall — it only shifts the
moment a genuinely stalled turn crosses the 14s/60s boundaries, and
future-dated timestamps read as young.

After observing a lease, remote follow uses the existing consecutive-absence
checks to report worker loss. Worker death and task failure produce `RUN_ERROR`
on both paths; the local-actor path also supervises turn-task panics.

#### Recover an unanswered prompt after a delivery limit

Worker and consumer [delivery limits](activation.md#delivery-limits) can stop redelivery
without writing a terminal entry. An unanswered prompt then reads as
`stalled` in `session/get` after the claim budget expires, instead of
`running` indefinitely. Observers still don't invent a worker-fenced `Error`
or `Cancel` to mark it finished.

1. Check worker availability, cluster subscriptions, and queue backlog. Restore
   the worker, then re-attach with a promptless run; attachment republishes
   pending activation so the durable prompt can run.
2. If the work should not run, send `session/cancel` or retract the user prompt.
   A durable cancellation or retraction settles pending input.
3. To send new input, use `session/prompt` on the same session. It admits a new
   prompt even when earlier input is still pending. Cancel or retract the old
   input first if it must not be included in the resumed work.

Alert on increases in `harnx_activation_claim_deadlines_total` (frontend or
parent watchdog expirations) and
`harnx_activation_claims_total{outcome="delivery_limit_term"}` (worker delivery
limit terminations). Also alert on sustained JetStream consumer `num_pending`
backlog, inspected with `nats consumer info <stream> <consumer>` or the NATS
exporter's `nats_consumer_num_pending` metric. The worker's binary
`harnx_worker_activations_waiting` gauge is not the cluster backlog. Correlate
these signals with worker logs; consumer delivery-limit drops don't increment
the worker's termination counter. See [activation metrics](../metrics.md#worker-activation-and-lease-claims).

The session metadata watch endpoint (`GET .../events`, `session_updates` in the
serve implementation) is separate from the AG-UI run stream and provides
lightweight `session-updated` notifications that trigger client rehydration.
Two distinct endpoints keep the AG-UI run stream finite and properly sequenced
(RUN_STARTED → … → RUN_FINISHED or RUN_ERROR), while the watch channel converges late
observers on the same durable state.

Tool confirmations are **point-to-point** over NATS: the worker sends the
confirmation request to the `ToolConfirmationRoute` subject carried on the
activation (stored as `tool_confirmation_subject`). Only the owning frontend
receives the prompt. If the frontend includes a message with its decision, it
commits that user row to the session stream before replying; the worker then
places it after the real or blocked tool result. Other observers see the
durable log updates after the decision.

### Trailing Tool Calls: Pending vs. Interrupted

A bounded history snapshot can legitimately end at `ToolCalls` while the lease
holder is still executing the tool. Read-only observers sample the session lease
before loading history (and again afterward if it was initially free): while
either sample is active, replay preserves that tail as pending and AG-UI emits
the assistant tool call without a result. Only a lease-free replay turns a
trailing call into an interrupted result. Replay also ignores redundant
`ToolResults` for IDs that already completed, so old recovery artifacts do not
appear as current orphan warnings.

An interrupted turn does not stay in that state for long. The worker's wind-up
appends one `ToolResults` entry answering every call the `Cancel` cut off, using
the tool's real reply where the invocation journal has one and the
`tool call interrupted by user` placeholder otherwise, so a replayed transcript
ends with a complete tool round rather than a guess about a dangling call.
