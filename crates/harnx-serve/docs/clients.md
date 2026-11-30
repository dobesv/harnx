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
  so subsequent END events don't appear orphaned.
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
| `Tool::*` | `TOOL_CALL_START`, `TOOL_CALL_ARGS`, `TOOL_CALL_END`, `TOOL_CALL_RESULT` | Progress/update still dropped as too noisy. |
| `Turn::Started` / `Turn::Ended` | `STEP_STARTED` / `STEP_FINISHED` | Step names use `turn-N`. |
| `Turn::SubAgentProgress` | `CUSTOM` | Name: `sub_agent_progress`. The invocation ID correlates reused child sessions, and `tool_call_id`, when present, names the parent tool call that started the child; progress carries running/done/failed status, elapsed milliseconds, direct token usage, direct tool-call count, and optional `title` (present when the sub-agent reported a session title). |
| `Turn::RetryAttempt` / `ModelFallback` / `HandoffRequested` | `CUSTOM` | Names: `turn_retry_attempt`, `turn_model_fallback`, `turn_handoff_requested`. A handoff request is informational; clients must not navigate on it. Navigation uses the static handoff row from the tool result marker or the confirmed `session_handoff` event. |
| `Session::HandoffCommitted` | `CUSTOM` | Name: `session_handoff`. Emitted only after the target prompt is accepted for dispatch, with nonempty `agent`, resolved `session_id`, optional `handoff_tool_call_id`, and optional durable `after_seq`. Hydration always sets `after_seq` from the handoff log entry's sequence. |
| Attach boundary | `CUSTOM` | Name: `session_attach_boundary`. Emitted immediately after `RUN_STARTED` with `attached_seq` set to the durable log tail observed at attach time, before snapshot, hydrated control, or live events. |
| `Session::Compacting*` | `CUSTOM` (+ `MESSAGES_SNAPSHOT` on completed) | Names: `session_compacting_started`, `session_compacting_completed`, `session_compacting_failed`. Completion adds optional `summary`, `from_seq`, `to_seq`, `compaction_seq`, then emits `session_compaction` metadata and re-snapshots the transcript. |
| `Session::TitleUpdated` / `TitleGenerationFailed` | `CUSTOM` | Names: `session_title_updated`, `session_title_generation_failed`. |
| `Session::Saved` / `AgentInitializing` / `ModelChanged` / `RagIndexing` / `Generic` | `CUSTOM` | Stable names prefixed with `session_...`. |
| `Session::LogSeqAssigned` | dropped | Persistence bookkeeping for local transcript patching; not useful on AG-UI wire. |
| `Plan { entries }` | `CUSTOM` | Name: `plan`. Carries serialized plan entries for plan/todo panels. |
| `Status(StatusLine)` | dropped | Spinner/status chatter is high-frequency and not durable transcript structure, so server keeps it off wire. |
| `Model::Usage` | `CUSTOM` | Name: `usage`. Carries input/output/cached/cache-write/session label for token-cost displays. |
| `Notice::Error` / `Model::Error` | `RUN_ERROR` | Terminal user-visible error path. |

Intentionally dropped today:
- `Tool::Progress` / `Tool::Update` — high-volume progress noise; clients still get durable start/result framing.
- `Status(StatusLine)` — spinner/status chatter is frequent and not durable transcript structure.
- `Notice::Info` / `Notice::Warning` — not currently emitted in server flows worth surfacing; omitted to avoid custom-event spam.
