# Middleware deployment and crash recovery

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Deploy compatible readers and writers and recover unfinished dispatches.

## Deployment and crash limits

BashKit and Monty execute inside the worker process. Limits and cancellation
handle ordinary script failures, but **a Monty panic, abort or native crash can
terminate the worker**. This isn't process isolation for untrusted Python.
Deploy reviewed scripts and keep an external worker supervisor.

### Durable suspension and siblings

A worker writes the private checkpoint before `InteractionRequested`. It settles
or durably classifies in-flight siblings, then writes `SuspensionReady` before
showing any request. Each finalized call gets its own `ToolCallCompleted` before
its terminal UI event. Frontends show one unresolved request at a time in the
latest manifest's order, which needn't match request append order.

Responses are fenced, first-wins writes to `InteractionResponse` before the call
reruns. They must name the interaction ID and exact request sequence. Identical
retries succeed without a second append; conflicting, stale, wrong-sequence and
post-completion replies are rejected. Tool arguments, stdout and the stash can't
approve a request.

Only the answered call reruns, from the outermost middleware with its last
committed checkpoint and accepted responses. Completed siblings don't run their
middleware, confirmation, or provider again. Pending unanswered calls stay
waiting. The worker merges all results in original call order into one
`ToolResults` entry before calling the model. Handoff activation is round-level:
Atlas can't start while a sibling still awaits a response.

### Clearing or resetting a suspended session

`.empty session` and `.reset session` append `Clear`. This abandons every earlier
unfinished tool round, including pending confirmations and selected handoffs that
haven't dispatched. A new prompt runs normally; recovery doesn't resume or repair
those rounds. Old confirmation replies are rejected, and their approvals don't
authorize new calls, even if a tool call ID is reused.

Clear doesn't undo side effects that already happened or stop an operation already
running outside the worker. Check external state before manually retrying a call.
Private checkpoints and dispatch records remain stored until session deletion;
Clear doesn't purge them. While the Clear boundary remains in the effective log,
these older records are inert: guards and recovery select only post-Clear rounds,
whose higher log sequence numbers keep their checkpoints separate. New rounds
still get the normal ownership checks and fresh confirmation requests.

### Crash recovery and unknown outcomes

There is no interpreter continuation or automatic replay of `next`. Recovery
reuses completed outer results. An interrupted attempt with no physical dispatch
intent can restart from its previous committed interaction boundary. If an
unfinished attempt started any downstream or allowlisted helper dispatch, recovery
ends that call with an **interrupted, outcome unknown** error rather than rerunning
its script. Even a completed leaf reply isn't a completed middleware result.
A crash after the reply but before `save` or the next durable confirm boundary
therefore doesn't repeat the operation; the diagnostic can say the downstream
tool completed but the middleware didn't finish.

An unknown-outcome error means an operation might already have happened. Check
external state before manually retrying a side-effecting call. `save`/`saved`
prevents repeats across committed suspension boundaries, not exactly-once effects
across every crash window. A missing referenced checkpoint also ends the call as
interrupted, never a fresh dispatch based on missing evidence.

Changing the resolved middleware chain invalidates old approvals. If no physical
dispatch started in any attempt of that call, the worker discards the stale
request and reruns fresh, prompting again. If a downstream or helper dispatch
already started, it returns a middleware-changed error warning that the operation
may already have happened. Keep policy updates separate from unfinished work.

### Cluster rollout and rollback

Running a tool call under any non-empty `middleware:` chain enables durable
interaction mode in the worker. This writes new `SessionLogEntry` variants
(`ToolCallCompleted`, `InteractionRequested`, `SuspensionReady`, and
`InteractionResponse`) to the session log. Similarly, non-modal A2UI surface
actions write `SessionLogEntry::SurfaceAction`. The writers of `SurfaceAction`
are `harnx surface act`, the TUI surface action modal, the `harnx-serve`
`session/surface_action` JSON-RPC method, and the worker control path. Older
harnx binaries hard-reject transcripts containing unknown entries. In
multi-instance deployments sharing a NATS cluster, follow a reader-first rollout:

1. **Upgrade every session-log reader and control client first.** Upgrade workers,
   `harnx-serve`, `harnx-a2a-server`, ACP, and any TUI or CLI instances reading
   shared logs before enabling middleware on workers or submitting surface actions.
   Older readers cannot read sessions once new entries are written. Frontends and
   API clients must also upgrade before workers because the surface-action control
   protocol uses an early `Pending` acknowledgement: older clients cannot
   deserialize `Pending`, drop the acknowledgement, and fall back to idle execution
   after 40 seconds, which can run a slow direct tool a second time while the new
   worker is still executing it. Deploy confirm-capable and surface-capable frontends
   before expecting them to answer confirmation requests or act on surfaces. Readers
   across the cluster must be upgraded before producers write any new entries.
2. **Hold back middleware writers until readers are upgraded.** Any non-empty
   `middleware:` list starts writing durable entries. The updated `pantheon`
   and `coding` packages ship middleware chains for proxy auth (`packages/{pantheon,coding}/tool_servers/bash.yaml`)
   and Daedalus handoffs (`packages/pantheon/agents/daedalus.md`).
   To prevent workers from writing new entries during the rollout window:
   - Keep previous package versions pinned on workers, or
   - Remove the `middleware:` blocks from `packages/{pantheon,coding}/tool_servers/bash.yaml`
     and `packages/pantheon/agents/daedalus.md` (and any other declaring file) before deploying package files to workers.
   - Do not try to disable middleware with global `middleware:` entries
     such as `{name: confirm-atlas-handoff, enabled: false}` in `config.yaml`.
     The configuration loader evaluates global entries first, before agent definitions
     exist, and errors with "cannot disable an unknown earlier entry". Later definitions
     in agent front matter would re-add the entry anyway. Remove the entry directly
     at its declaring source instead.
3. **Understand confirmation and proxy-auth fallback without middleware.**
   - Pinned packages containing legacy command hooks fail config loading in
     this release. A rollback needs an older binary with its matching package.
     Saved legacy approvals remain readable and answerable in this release. Never
     delete session logs or checkpoint stores to unblock or roll back a session.
   - If the updated `pantheon` package is deployed with the `middleware:` block
     removed from `daedalus.md`, `atlas_session_handoff` has neither hooks nor
     middleware. Handoffs to Atlas execute directly without prompting for confirmation.
   - If `middleware:` is removed from `tool_servers/bash.yaml`, commands run
     without proxy-auth environment injection unless environment variables are
     configured manually.
4. **Drain in-flight turns before upgrading workers running middleware.** Workers
   from older releases leave no round-start or attempt-start records in the checkpoint
   store. Without those records, crash recovery must classify calls using the current
   middleware chain: matching calls end interrupted with unknown outcome. Finish
   or cancel in-flight turns before changing worker binaries or configuration.
5. **Keep the private checkpoint store reachable.** Workers lazily create the NATS
   JetStream bucket `harnx_interaction_checkpoints` on the first durable tool round.
   Every worker that may execute or resume the session must have reachability and
   JetStream permissions to create and access this bucket. Store errors block recovery
   of the whole round; confirmed absence differs from a read failure. Do not delete
   the store to unblock a session. The principal deleting sessions or running
   orphan-stream GC also needs stream-info and purge permission on
   `KV_harnx_interaction_checkpoints`.
6. **Rollback constraints.** Newer workers write a round-start record before dispatch.
   A reader-capable worker parks that work until a writer-capable worker resumes it,
   and parks marked post-results handoffs awaiting dispatch. Rolling back below the
   reader-capable version is unsupported once any durable interaction entry,
   `SurfaceAction`, or round-start record exists in the session. Rollback below
   this release is one-way once any `SurfaceAction` exists in a transcript.

Private store retention is bounded to **64 MiB per call**, with **8 MiB per stored
value** (the script checkpoint and stash have [tighter limits](confirmation.md#keep-a-downstream-result-without-running-the-tool-twice)). Records
remain until the round's `ToolResults` commits, then are removed; unfinished
rounds are cleaned up with the session. Preserve this store alongside session logs
through failover. It contains snapshots and execution observations that must not
be published as transcript or model input.

Middleware emits tracing events for start, finish and failure with its name.
Legacy process `PostToolUse` hooks no longer run from middleware: since lifecycle
`hooks:` became in-process event scripts (T3.4), no legacy tool hook servers can
be configured, so each `next` dispatch fires middleware only.

## Example tests and timing

`crates/harnx-runtime/tests/it/middleware/documentation.rs` reads the fenced
examples across the [Tool Middleware](../middleware-guide.md) chapters listed
in its `GUIDE` constant (all `docs/middleware/*.md` pages except
`github-attribution.md`) verbatim and executes every Bash/Python script,
including the YAML script. It also uncomments and executes the middleware
example in `example_config/config.yaml`, which must match the first example in
`docs/middleware/configuration.md`. `documentation.rs` indexes the fenced
blocks across `GUIDE` by position in fixed chapter order. The tests use echo tools instead of launching a shell on the host. Existing
middleware integration tests cover nesting, refs, helper allowlists and both
error policies.

An ignored `middleware_noop_latency` integration test compares an empty chain,
`next`, and `call_next()` using the real runtime context and engine with an
in-process echo provider. From the repository root, run
`CARGO_BUILD_JOBS=8 cargo nextest run -p harnx-runtime --test it middleware_noop_latency --run-ignored only --nocapture`.
It reports warm per-call mean, median and p95, plus the difference from the empty
chain. It excludes context construction, model latency and NATS transport; it's
not an end-to-end cloud latency measurement. Timing has no pass/fail threshold.
