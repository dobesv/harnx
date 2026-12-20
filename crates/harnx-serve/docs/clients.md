# Client lifecycle and event mapping

[Documentation](../../../docs/README.md) · [harnx-serve](../README.md)

Implement client lifecycle, disconnect handling, and event projection.

### Client Implementation Flow

1. **Create**: Clients can either reserve a server-generated short ID via `POST /v1/agents/{agent}/sessions` or choose their own session ID and create it by sending the first prompt to `POST /v1/agents/{agent}/sessions/{session}` (with or without access rules):
   - **JSON-RPC (`Content-Type: application/json`)**: send `session/prompt` with nonblank `text` or non-empty `attachment_refs`, and no `resume` entries. Attachment-only prompts still require the `text` field, which may be `""`.
   - **SSE (`Accept: text/event-stream`)**: send an AG-UI run body with no `resume` decisions whose last supported message (after dropping unknown roles) is a nonblank `user` message.
   - **Session ID format**: Under access rules, client-chosen `:session` IDs must be a safe path segment with no leading or trailing whitespace and satisfy the runtime's `SessionRef` format (`[A-Za-z0-9_-]+`, at least 6 characters); refused IDs (such as `demo` or `pr.12`) receive the guard's HTTP `404`. Without access rules, `:session` on the session prompt route is not checked by `claimable_session_id`, while uploading attachments (`POST /v1/agents/{agent}/sessions/{session}/attachments`) always requires the `SessionRef` format `[A-Za-z0-9_-]+` of at least 6 characters.
   - **Access rules**: Creating a session requires `prompt` scope (`admin` alone returns HTTP `403`, `session creation requires prompt scope`) and stamps the caller as the session's immutable owner. Any non-creating request on an unseen ID returns HTTP `404 Not Found`.
2. **Connect**: Open the session event feed and use promptless AG-UI runs to hydrate or join an active run. An attach after prompt admission waits for a worker or durable completion even before the worker claims the lease. If no worker claims it within `nats_lease_acquisition_timeout_secs` (default 60 seconds), the stream closes with `RUN_ERROR`, not a false `RUN_FINISHED`. This observation timeout doesn't cancel the prompt. Restore the worker and attach again, or explicitly cancel the pending turn; unanswered durable input remains `running` until completed, failed, cancelled, or retracted.
3. **Drive**: Use JSON-RPC on the same canonical session URL to send prompts
   (`session/prompt`) and interrupt runs (`session/cancel`).
4. **Stateless UI**: Clients only send new inputs via RPC; they do not need to re-POST full transcript.

### Disconnect Semantics (D5)

SSE connections are decoupled from execution. Dropping an SSE connection (e.g., reloading page) **does not stop** a running agent. Run continues to completion and persists. Only `session/cancel` or terminal error stops a run.

### Divergence from AG-UI Standards

This implementation deliberately diverges from generic AG-UI/assistant-ui standards for optimization:
- **Last-Message Inspection:** Decision to start a run is based on the last supported message in the SSE POST body (unknown roles are dropped first).
- **Two-Plane Control:** Uses JSON-RPC instead of standard RESTful run endpoints to support mid-run injection.
- **Single Canonical URL:** Both planes share one session permalink and rely on content negotiation instead of sibling routes.
- **Message-ID Replay Guard:** A trailing user row already present in the
  authoritative snapshot is hydration, not a new prompt. There is no general
  request-version or sequence reconciliation protocol.

### Client Lifecycle Verifier Constraints

The `@ag-ui/client` verify layer enforces strict lifecycle pairing: every
`TEXT_MESSAGE_END`/`TOOL_CALL_END`/`STEP_FINISHED` requires a matching `START`
on that subscriber's SSE stream, and `RUN_FINISHED`/`RUN_ERROR` must not fire
while any text/tool/step/thinking segment is open. A `MESSAGES_SNAPSHOT` hydrates
message content but does **not** update the verifier's active-lifecycle sets.

This has significant implications for attach-mid-run paths (local join and
remote-follow):

- **Per-subscriber guard required:** Each new SSE subscriber needs its own
  `LiveStreamGuard` (`ag_ui_lifecycle.rs`) to synthesize missing opens before
  unmatched ends and to finalize open lifecycles before terminal frames.
- **Latch before terminal:** `RUN_FINISHED`/`RUN_ERROR` must be preceded by
  synthesized closes for any lifecycle segments still open in that subscriber's
  guard (text message, step, tool call started on this stream, thinking).
- **Messages snapshot resets guard:** When a live `MESSAGES_SNAPSHOT` replaces
  a lagged broadcast stream, the guard must finalize any open lifecycles first
  so subsequent END events don't appear orphaned. With `runtime-notes`, closes
  must precede `history_snapshot_start`, keeping start adjacent to snapshot.
- **Generation-aware queue:** Remote-follow retains the attached prompt's
  generation through its backpressured event queue. Accepted root interruption
  ends the run without waiting for lease release or `TurnEnd`; a replacement
  generation cannot prolong that run or send its events under the old run ID.
  The lifecycle guard runs at wire emission, after stopped-generation events are
  discarded. It closes only lifecycles actually sent, so discarding a queued
  START cannot leave an orphan END.

See `ag_ui_lifecycle.rs` for the guard implementation and
`ag_ui_remote_follow.rs` for remote-follow integration. Tests in
`ag_ui_lifecycle_tests.rs` verify strict verifier invariants.

### Phase B Scope

Cross-process live synchronization and durable session persistence use NATS.

### AgentEvent → AG-UI mapping

| harnx `AgentEvent` | AG-UI event(s) | Notes |
| :--- | :--- | :--- |
| `Model::MessageChunk` | `TEXT_MESSAGE_CONTENT` | `TEXT_MESSAGE_START` / `TEXT_MESSAGE_END` follow the assistant message lifecycle. |
| `Model::Final` | `THINKING_*` (when needed), then `TEXT_MESSAGE_CONTENT` | If no text streamed for this model call, split leading writer-shaped `<think>` wrappers from the answer. Emit their reasoning only if no thought chunks streamed for that call. |
| `Model::ThoughtChunk` | `THINKING_START`, `THINKING_TEXT_MESSAGE_START`, `THINKING_TEXT_MESSAGE_CONTENT`, `THINKING_TEXT_MESSAGE_END`, `THINKING_END` | Consecutive thought chunks share a segment. |
| `Tool::*` | `TOOL_CALL_START`, `TOOL_CALL_ARGS`, `TOOL_CALL_END`, `TOOL_CALL_RESULT` | `Tool::Started` also sends `CUSTOM tool_summary` right after `TOOL_CALL_START` when the call has template markdown or a coalescing key (see [Tool call coalescing](#tool-call-coalescing)). `Tool::Update` becomes `CUSTOM tool_update`; `Tool::Progress` is dropped as too noisy. |
| `Turn::Started` / `Turn::Ended` | `STEP_STARTED` / `STEP_FINISHED` | Step names use `turn-N`. |
| `Turn::SubAgentProgress` | `CUSTOM` | Name: `sub_agent_progress`. The invocation ID correlates reused child sessions, and `tool_call_id`, when present, names the parent tool call that started the child; progress carries running/done/failed status, elapsed milliseconds, direct token usage, direct tool-call count, and optional `title` (present when the sub-agent reported a session title). |
| `Turn::RetryAttempt` / `ModelFallback` / `HandoffRequested` | `CUSTOM` | Names: `turn_retry_attempt`, `turn_model_fallback`, `turn_handoff_requested`. A handoff request is informational; clients must not navigate on it. Navigation uses the static handoff row from the tool result marker or the confirmed `session_handoff` event. |
| `Session::HandoffCommitted` | `CUSTOM` | Name: `session_handoff`. Emitted only after the target prompt is accepted for dispatch, with nonempty `agent`, resolved `session_id`, optional `handoff_tool_call_id`, and optional durable `after_seq`. Hydration always sets `after_seq` from the handoff log entry's sequence. |
| Attach boundary | `CUSTOM` | Name: `session_attach_boundary`. Emitted immediately after `RUN_STARTED` with `attached_seq` set to the durable log tail observed at attach time, before snapshot, hydrated control, or live events. |
| `Session::Compacting*` | `CUSTOM` (+ `MESSAGES_SNAPSHOT` on completed) | Names: `session_compacting_started`, `session_compacting_completed`, `session_compacting_failed`. Completion adds optional `summary`, `from_seq`, `to_seq`, `compaction_seq`, then emits a replacement with `session_compaction` metadata (see [runtime-note units](#runtime-note-snapshot-units) for negotiated order). |
| `Session::TitleUpdated` / `TitleGenerationFailed` | `CUSTOM` | Names: `session_title_updated`, `session_title_generation_failed`. |
| `Session::Saved` / `AgentInitializing` / `ModelChanged` / `RagIndexing` / `Generic` | `CUSTOM` | Stable names prefixed with `session_...`. |
| `Session::LogSeqAssigned` | dropped | Persistence bookkeeping for local transcript patching; not useful on AG-UI wire. |
| `Plan { entries }` | `CUSTOM` | Name: `plan`. Carries serialized plan entries for plan/todo panels. |
| `Status(StatusLine)` | dropped | Spinner/status chatter is high-frequency and not durable transcript structure, so server keeps it off wire. |
| `Model::Usage` | `CUSTOM` | Name: `usage`. Carries input/output/cached/cache-write/session label for token-cost displays. |
| `Notice::Error` / `Model::Error` | `RUN_ERROR` | Terminal user-visible error path. |

Intentionally dropped today:
- `Tool::Progress` — high-volume progress noise; clients still get durable start/result framing.
- `Status(StatusLine)` — spinner/status chatter is frequent and not durable transcript structure.
- `Notice::Info` / `Notice::Warning` — not currently emitted in server flows worth surfacing; omitted to avoid custom-event spam.

### Tool call coalescing

Some tools declare that consecutive calls with the same arguments are one
logical operation, for example repeated `metis_session_wait` calls on the same
child prompt. The server gives each such call an opaque **coalescing key**.
Clients may fold a run of equal-keyed calls into one row. Folding is display
only: every call, argument and result is still sent and stored.

**Key semantics.** A key is an opaque string (today 32 lowercase hex
characters, e.g. `eb2fab216a63ef964a545510da6a1823`). Compare keys only for
equality; don't parse them or derive them yourself. A call with no key never
folds. Keys exist only for calls that reached `Tool::Started`: calls refused
before start, unparsable calls and calls in sessions recorded before this
feature have none. A pending call (no result yet) has no history key.

#### Where keys appear

| Surface | Shape |
| :--- | :--- |
| Live AG-UI | `CUSTOM tool_summary` with `value: {"tool_call_id": "...", "markdown"?: "...", "coalesce_key"?: "..."}`, sent right after `TOOL_CALL_START`. It is sent when either field is present, so an untemplated keyed tool sends `{"tool_call_id", "coalesce_key"}` with no `markdown`. |
| `session/get`, `session/history`, `GET .../history` | `"history_tool_coalesce": {"<tool call id>": "<key>"}` beside `history_snapshot`. Always present (`{}` when nothing is keyed). Keys are the `toolCalls[].id` values of the rows in the same response; only calls with a persisted result appear. |
| AG-UI SSE snapshots | `CUSTOM history_tool_coalesce` with the same map as `value`, only when the request sends `x-harnx-snapshot-features: tool-coalesce` (comma-separated with other tokens, e.g. `history-reasoning, tool-coalesce`). |
| ACP | `tool_call` updates carry `_meta["harnx:coalesce_key"]`, live and on `session/load` replay. |

With `tool-coalesce` negotiated, **every** `MESSAGES_SNAPSHOT` is followed by
`history_tool_coalesce`, including `value: {}`. Order is fixed:
`MESSAGES_SNAPSHOT`, then `history_reasoning` (only if `history-reasoning` was
negotiated), then `history_tool_coalesce`. When `runtime-notes` is also enabled,
`session_compaction` sits after the snapshot and `history_runtime_notes` ends
[the explicit unit](#runtime-note-snapshot-units). The companions belong to the same
output unit as the snapshot, so a disconnect or shutdown never separates them.
Without the token the companion is omitted and the snapshot is unchanged
(`rawEvent` is never sent).

```text
data: {"type":"MESSAGES_SNAPSHOT","messages":[...]}

data: {"type":"CUSTOM","name":"history_reasoning","value":{}}

data: {"type":"CUSTOM","name":"history_tool_coalesce","value":{"call-1":"eb2fab216a63ef964a545510da6a1823","call-2":"eb2fab216a63ef964a545510da6a1823"}}

```

#### Snapshot and live key precedence

A client keeps two key layers:

1. **History layer.** Each `history_tool_coalesce` companion (or JSON
   `history_tool_coalesce` map) replaces the previous one wholesale. Also
   record the set of tool call IDs that have a result row in that snapshot.
2. **Live layer.** Keys from `tool_summary.coalesce_key`, by `tool_call_id`.

For a call whose ID has a result in the latest snapshot, use only the history
layer; if the ID is absent there, the call is unkeyed even if a live key was
seen. For any other call (started live, still pending, or not yet
snapshotted), use the live key. Clear both layers when switching sessions.

Known limitation: the live stream drops results for calls that never started
(refused before start). Live clients can then fold equal-keyed calls on either
side of the refusal, while a reload shows them as two rows with the refusal
between them. The history layer wins after the next snapshot.

#### Grouping rule

1. Rows owned by a call (its result, failure, links, sub-agent progress) bind
   to that call by tool call ID, wherever they appear. They never open, join
   or close a run.
2. A run is a maximal sequence of calls with the same non-empty key.
3. Reasoning rows don't close a run.
4. Any other visible row closes it: assistant text, user messages, runtime
   notes, a call with a different key, or an unkeyed call.
5. Calls in the same parallel round with the same key join one run.
6. A run of one renders exactly as it would without coalescing.
7. A longer run renders once, anchored on its latest member, with a count
   (`×N`). Earlier members are hidden but may be expandable.

Examples (`wait` = a keyed call; letters in parentheses are keys):

| Rows | Result |
| :--- | :--- |
| wait(x), wait(x), wait(x) | one row `×3` |
| wait(x), assistant text, wait(x) | two rows |
| wait(x), runtime note, wait(x) | two rows |
| A(x), B(y), A(x) (different children) | three rows |
| wait(x), reasoning, wait(x) | one row `×2` |
| parallel A(x), B(y); A's result arrives late; then C(y) | B and C fold; A stays alone |
| wait(x), refused call, wait(x) | reload: two rows and the refusal; live: may fold `×2` (limitation above) |
| `bash_status` on X, `bash_wait` on X | two rows (different tools, no shared group) |

#### Chat clients

A chat client that posts one message per tool call (for example Slack) can
fold a run into one message: remember the message posted for the run's first
call and the run's key, and while the next call carries the same key, edit
that message (`chat.update`) with the latest call's summary and the count
instead of posting a new one. Start a new message when a call with a
different or missing key, assistant text, or a user message arrives.

#### ACP replay order

On ACP `session/load`, harnx replays a round's assistant text **after** that
round's tool calls. Live, the text streams before the calls. ACP clients that
fold on load should treat a round's text as preceding its calls, so the text
closes the previous run rather than splitting the round's own calls.

### Runtime-note snapshot units

The independent `runtime-notes` SSE feature adds `history_snapshot_start` and
`history_runtime_notes` as navigation-control companions. The exact schema,
ordering, map validation and response scopes are authoritative in
[Runtime-note display companions](history.md#runtime-note-display-companions).

One queued replacement owns compaction, rows and negotiated companions until
encoded delivery. Apply admission/sequence fences to that unit, not its prelude
or individual companions. Lifecycle repair happens before emitting start;
no frame may separate start from `MESSAGES_SNAPSHOT`. Internal carrier metadata
is never AG-UI `rawEvent` on the wire. Streamed producers preserve bounded row
serialization and collect only needed display companions.

Clients stage this connection-local unit and commit on its final runtime map,
not on reasoning, timers intended for legacy batching, unrelated callbacks,
run-end frames or notification GET reopen. Reject stale session/connection
callbacks. Incomplete units retain the prior committed tuple; no fallback may
mount a pending classified row as an ordinary user message. Genuine status and
failure UI remains separate. JSON get/page responses need no prelude because
their rows and maps already arrive together.
