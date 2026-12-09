# Failover, fencing, and idempotency

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Understand failover safety and diagnose sub-agent completion stalls.

## Failover & Safety

### Leases & Fencing
Harnx uses a renewable CAS (Compare-And-Swap) lease in NATS KV:
- **TTL**: ~30 seconds.
- **Renewal**: Every ~10 seconds.
- **Fence Token**: The KV revision of the lease, stamped as metadata on durable log entries that carry a `fence_token` field.

Revision CAS on the `harnx_leases` key protects lease acquisition, renewal, release, and stale-lease reclaim so two healthy workers cannot concurrently renew the same lease. Under the broker-clock and renewal bounds in [Latency contract](latency.md#latency-contract) (synchronized, stable broker clocks relative to `3 * effective_ttl`, and healthy renewals committing within their TTL), active renewers are protected from age-based reclaim.

This is not a strict storage-enforced no-stale-writes or no-stale-effects guarantee:
- **Local loss detection**: A worker marks its lease lost and aborts when renewal, deadline tracking, or `revalidate_ownership` detects failure; loss is not detected instantaneously at broker expiry or takeover.
- **Tail CAS, not atomic lease fencing**: Worker log writes (`FencedSessionLogSink` / `NatsSessionLogBackend`) check the worker's local `is_held()` flag before calling lease-unaware `append_fenced`, which enforces the expected tail (`Nats-Expected-Last-Sequence` on a `SESSION_*` stream, a per-subject expectation on a cohort session's prefix) to preserve log ordering and `Cancel` detection rather than atomically checking current lease ownership or revision on the broker. On a non-`Cancel` tail conflict, `WriterRule::Turn` rebases `expected_tail` and retries.
- **Effect boundary**: Pre-dispatch `revalidate_ownership` runs on HITL, tool replay, and handoff boundaries (ordinary tool dispatch relies on `abort_signal`); it confirms ownership up to that renewal CAS and cannot stop a check-then-dispatch race or revoke already in-flight tool calls or external side effects after takeover.
- **Metadata CAS and transport resends**: Checked metadata mutations (`SessionMetadataStore::patch_guarded_if_changed_checked`, used by `settle_pending_experiment`) revalidate live lease ownership immediately before every publish: the initial write, each outer revision-conflict retry, and each same-revision resend inside `harnx_nats_common::cas::update_checked`. On `TimedOut`/`Other`, the CAS reads back from the stream leader; matching persisted bytes confirm the earlier write without another check or publish, and an unchanged revision triggers a fresh ownership check before the resend. This is separate from the metadata `worker_fence_token` and revision CAS and is not a cross-bucket transaction across `harnx_leases` and `harnx_sessions`: losing the lease between a successful check and the broker applying that publish (or an earlier unacknowledged publish landing after read-back) can still commit the write.

If a worker stalls or pauses past its renewal window and later resumes before detecting loss, it can still append a queued log entry or execute an in-flight tool effect after another worker has acquired the lease. That stale-writer window already exists after ordinary broker TTL expiry; worker-activation age recovery exposes the same window when it reclaims a lease Put that survived past `3 * effective_ttl` on the broker's clock (follow-up fencing is tracked in [issue #2939](https://github.com/dobesv/harnx/issues/2939)).

### Diagnosing sub-agent completion stalls

An assistant message in the child transcript does not prove the parent received
the result. Check the child's `TurnEnd` or lease release, then the parent's
`ToolResults` for that invocation. A terminal result in the parent distinguishes
a missed display update from a blocked invocation. Live progress is advisory;
the session follower repairs missed terminal progress from durable tool results.

Completion polling retains raw history and reads only entries beyond its last
successful cursor. It remains independently pollable while delivering advisories
and cancellation. Each refresh is bounded to 30 seconds; three consecutive failed
reads report that completion is not known. Similarly, an unbounded tool request
ends after three failed registration checks instead of silently waiting through
a persistent backend outage. These failures do not attest that the child stopped.

`NatsSessionLog::read_range` skips only explicit `NoMessageFound` retention gaps.
Transport and storage errors must fail the read: treating them as missing entries
can hide completion or fabricate an incomplete transcript. Do not advance a
replay cursor after a partially successful read.

### Resume & Idempotency
On activation, the worker repairs pending tool calls before asking the model to
continue. NATS invocations are journaled in `harnx_tool_invocations` before dispatch,
with the original call identity and durable `ToolCalls` sequence. The dispatcher
hands that sequence down (`ToolEvalContext::tool_round`): a new round takes it from
its own append, and a round resumed after approval or a restart takes it from the
orphan it repairs. Looking it up in the transcript instead costs one JetStream
request per entry on every call. Recovery reissues the journaled request with
`ToolRequest.replay`, attested by the current parent owner.
Dispatch also revalidates the worker's live lease; a graph owner snapshot alone
cannot prove that the lease remains held. Saved replies can be recovered without
a current tool registration or live tool server.
Redispatch must retain the logical server identity and raw tool name; the process
scope may change after restart.
The tool server returns a persisted reply, joins its existing in-memory invocation,
or applies its `Toolset` replay policy. The default permits advertised read-only or
idempotent tools; other tools return an interrupted-operation error. A refusal to
replay does not assert that unknown external work has stopped.
Opting into replay permits overlapping observers: a tool must tolerate repetition
or reattach its durable job even if the prior observer is still alive. A graph
ownership transfer by itself does not provide exactly-once external side effects.

Resumable tools opt into replay and checkpoint a durable job handle before starting
work. Sub-agent tools retain the child session and use the original invocation ID
as its prompt admission ID, so replay follows the admitted turn without appending
another prompt. Prompt recovery uses transcript lookup plus tail CAS, not just the
broker's time-limited message deduplication. Child ID reservations retain the
invocation identity in canonical metadata, closing the crash window before the
checkpoint is written. The original timeout includes recovery setup time. A
completed child's durable result is recovered before applying an expired deadline.
Run-deadline records (`RunLimitsRecord`) persist before execution and are loaded
on replay rather than recomputed; this prevents deadline renewal on crash or
worker restart.

Replies must be persisted before execution ownership is marked stopped: graph
nodes can be pruned before the parent writes `ToolResults`. Journal records retain
the original server provenance and remain until session deletion. Cleanup follows
transcript/lease removal and retains a deletion tombstone to reject late dispatch.
It removes the session's rows with one stream purge filtered to their subjects,
because a KV purge per row would leave a marker message that nothing removes.
Tool servers cache the journal handle and reconcile its replica count against the
execution store periodically, outside the request path.
The journal bucket is S2-compressed. Opening the journal, and that periodic
reconcile, turn compression on for a bucket an older build created without it.
nats-server records the change at once, but each server only starts compressing
its copy after it restarts, and then only blocks it fills or rewrites from then on.
Two kinds of row expire instead of waiting for a session deletion. The deletion
tombstone (`deleted/<session>`) lasts an hour: a worker that loaded the
session's calls before the deletion loses its lease at its next renewal,
seconds later. A session started again under the same agent and local id has
the same storage key, so its tool calls are refused until the hour is up. The
age is also checked when the tombstone is read, which retires tombstones older
builds wrote without a TTL. A call with no parent session has a row keyed
`standalone/<call>` that no deletion removes, and each write to it sets a TTL
of a week. That has to stay well above any call's running time, because a row
that expires under a running call turns its reply into an error.
These TTLs need the bucket to allow per-message TTLs. A KV config turns them on
through `limit_markers`, which also has NATS leave a marker for a minute where
a row expired. Opening the journal and the periodic reconcile turn them on for
an older bucket, with the same marker TTL, so that the next `ensure` finds the
bucket unchanged. Until then, tombstones and rows are written without a TTL
and stay, as before, because a bucket that doesn't allow TTLs rejects a message
that carries one.
Journaled recovery does not repeat approval or post-use hooks.
Legacy calls without a journal record retain the hint-based retry/interruption
fallback, with lease revalidation after approval and before dispatch.

User messages submitted while a tool is running are durable immediately, so
their physical log entries may appear between the corresponding `ToolCalls`
and `ToolResults`. Replay preserves the logical model order—tool call, tool
result, then queued user—and orphan detection continues across those interleaved
user entries. When the resumed turn completes, its `TurnEnd.through_seq` covers
every queued user already included in replay; a zero-sequence completion
boundary is invalid. These invariants keep repair idempotent and prevent a
completed session from reconstructing as perpetually busy.

Appending a user row and publishing its worker activation are separate broker
operations. Once the append succeeds, its log sequence is authoritative: an
activation failure must be retried for the pending durable turn and must never
fall back to appending the same frontend text again. Session reconstruction and
the worker lease make repeated activation safe while preserving exactly one
user row. Each targeted recovery attempt has a distinct JetStream message ID,
so an activation already acknowledged by a worker that later stalled cannot
suppress the replacement worker's wakeup during the duplicate window.
