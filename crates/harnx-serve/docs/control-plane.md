# AG-UI streams and JSON-RPC control

[Documentation](../../../docs/README.md) · [harnx-serve](../README.md)

Use SSE subscriptions, request negotiation, and session RPCs.

## AG-UI Support (Phase 2)

`harnx-serve` implements a two-plane communication model on one URL. Content negotiation decides whether a session `POST` becomes an SSE subscription or a JSON-RPC control call.

### Single-URL Negotiation

For `POST /v1/agents/:agent/sessions/:session`, negotiation follows this tiebreak rule:

1. If request has `Accept: text/event-stream` → SSE subscription plane.
2. Else if request has `Content-Type: application/json` → JSON-RPC control plane.
3. Else → `406 Not Acceptable`.

This rule keeps subscriber requests and JSON-RPC calls unambiguous even if both target same session URL. `GET` on same URL keeps existing behavior: `Accept: text/html` returns HTML page, otherwise server returns JSON history snapshot.

### Two-Plane Architecture

#### 1. SSE Subscription Plane
**Endpoint:** `POST /v1/agents/:agent/sessions/:session`

**Header:** `Accept: text/event-stream`

Provides AG-UI events for a run. Unknown message roles (including `reasoning` and
`activity` echoed by AG-UI clients) are accepted and dropped before selecting a
prompt. The body's **last supported message** selects the mode:

- **Prompted run** (last message is a non-empty `user` message whose ID is not
  already present in the authoritative snapshot): a pure delta
  stream — `RUN_STARTED` → `session_attach_boundary` →
  `STEP_*`/`TEXT_MESSAGE_*`/`THINKING_*`/`TOOL_CALL_*`/`CUSTOM` → `RUN_FINISHED`
  (or `RUN_ERROR`). The stream **terminates** after the
  terminal event so the client's `runAgent()` promise resolves. No
  `MESSAGES_SNAPSHOT` is emitted (it would predate the just-sent user message).

  The request body may include `timeout_secs` to limit run duration. Positive
  values can only shorten the target agent's configured run limits; they cannot
  extend beyond the policy. The worker checks the value against the agent's
  limit, so this also holds for agents whose files this server doesn't have.
  Omitted, null, zero, or negative values inherit the
  agent/global timeout policy. A deadline stop ends the stream with `RUN_ERROR`;
  manual cancellation still ends with `RUN_FINISHED`.
- **Promptless join** (no non-empty trailing user message): hydrates with a
  synthetic `RUN_STARTED` → `session_attach_boundary` → replacement unit.
  Without `runtime-notes`, replacement starts `session_compaction` → `MESSAGES_SNAPSHOT`;
  with it, [explicit snapshot ordering](history.md#runtime-note-display-companions)
  starts `history_snapshot_start` → `MESSAGES_SNAPSHOT` → `session_compaction`
  and finishes with `history_runtime_notes` after enabled companions.
  For an idle session it appends
  a synthetic `RUN_FINISHED` and closes, whatever the last turn's outcome
  (`session/get`'s `last_turn` reports it); for a running or interrupted session it
  follows that run's live events through the real terminal event.

Passive clients keep a separate `GET .../events` connection open. Each
`session-updated` notification tells the client to run a promptless hydrate (or,
when the server's session actor is active, join its live AG-UI run). This keeps
the AG-UI run stream finite while allowing browser tabs to invalidate each
other's snapshots. The event feed and underlying NATS fan-out are advisory, not
history: clients rehydrate from the durable session log after notifications and
at terminal or reconnect boundaries. Non-web frontends consume the same NATS
fan-out directly and converge from that durable log as well.

Note: the request body must be a JSON object containing a `messages` array (e.g.
`{"messages":[]}`); a bare `{}` is rejected as an invalid AG-UI request.

#### 2. JSON-RPC 2.0 Control Plane
**Endpoint:** `POST /v1/agents/:agent/sessions/:session`

**Header:** `Content-Type: application/json`

Same canonical session URL, negotiated into programmatic control.

- **`session/get`**: Returns session state and capabilities.
  ```json
  { "jsonrpc": "2.0", "id": 1, "method": "session/get" }
  ```
  **Result:** `{ "state": { … }, "history_snapshot": [...], "history_reasoning": { … }, "history_tool_coalesce": { … }, "history_runtime_notes": { … }, "compaction": { … }, "last_turn": { … }, "history_warnings": [], "capabilities": { "multiClient": true, "persistence": "nats" } }`
  `history_reasoning` maps assistant row IDs to the reasoning removed from their
  `content`, or is `{}`. See [Snapshot reasoning](history.md#snapshot-reasoning).
  `history_tool_coalesce` maps tool call IDs in `history_snapshot` to their
  coalescing keys, or is `{}`. See [Tool call coalescing](clients.md#tool-call-coalescing).
  `history_runtime_notes` maps classified user wire IDs in that response to
  bounded compact labels, or is `{}`. See [Runtime-note display companions](history.md#runtime-note-display-companions).
  `compaction` is optional and omitted until the session has been compacted. See
  [Compacted history snapshots](history.md#compacted-history-snapshots) for its shape.

  `state` is one of six shapes, derived from the durable session log (plus the
  session lease, so a turn this server never started is still reported as
  running):
  - `{ "status": "idle" }`
  - `{ "status": "running", "run_id": "…", "started_at": "…" }` — a turn owned
    by a remote worker, or an admitted prompt waiting for its worker, reports
    plain `{ "status": "running" }`, with no run id. This means durable work is
    outstanding, not that a worker necessarily holds the lease.
  - `{ "status": "stalled", "reason": "unclaimed", "prompt_seq": 41 }` — the
    prompt at that log sequence has waited past the lease-acquisition timeout
    (`nats_lease_acquisition_timeout_secs`, default 60) without a worker
    claiming it, and no lease is held. A worker that later claims the prompt
    turns the state back to `running` on the next read, so poll or re-check
    before giving up.
  - `{ "status": "stalled", "reason": "worker_lost", "prompt_seq": 41 }` — a
    worker wrote output for that prompt's turn, then its lease disappeared and
    the grace a follower's watchdog gives a reappearing lease has passed since
    its last timestamped log write. `last_turn` still describes the last terminator, so a
    stalled turn reads as one that never finished, which is what happened.
  - `{ "status": "interrupting" }` — this server's interrupt append is in
    flight.
  - `{ "status": "interrupted", "cancel_seq": 12 }` — a `Cancel` at that log
    sequence ended the turn.
  - `{ "status": "awaiting_approval", "pending_interrupts": { … } }` — the turn
    is parked at an approval gate. It is not interrupted; the client's next move
    is a decision, not another cancel.

  A stalled turn keeps `canPrompt` and `canCancel` true: `session/prompt` can
  add input for a worker to pick up, and `session/cancel` can settle the
  stalled prompt.

  `last_turn` says how the session's most recent turn ended, from the last
  `turn_end`, `error` or `cancel` entry in its log. It is omitted until a turn
  has ended, and it stays while a later turn runs. A client that stopped
  following a run needs it: `state` reads `idle` after any outcome, and
  `history_snapshot` holds messages only, so a turn that failed partway looks
  like one that finished with a short reply. A turn that stalled with no
  terminator has no `last_turn` entry — `state.status: "stalled"` is what
  reports it.
  - `{ "outcome": "completed", "seq": 41, "ended_at": "…" }`
  - `{ "outcome": "error", "seq": 41, "ended_at": "…", "message": "…" }` — the
    worker gave up on the turn, for the reason in `message`.
  - `{ "outcome": "timed_out", "seq": 41, "ended_at": "…", "deadline": "…" }` —
    the run reached its time limit.
  - `{ "outcome": "interrupted", "seq": 41, "ended_at": "…", "requested_by": "…" }`
    — a user, parent session or frontend interrupted the turn, the same
    `cancel` that makes `state` read `interrupted`. `requested_by` is omitted
    when the cancel didn't name one.

  `seq` is the log sequence of that entry. `ended_at` is omitted for entries
  written without a timestamp.
- **`session/history`**: Reads archived transcript pages without changing the session or model context. Takes `before_compaction` or inclusive `from_seq`/`to_seq`, plus optional `limit`; subsequent pages take an opaque `cursor`. See [History paging](history.md#history-paging).
  ```json
  { "jsonrpc": "2.0", "id": 8, "method": "session/history", "params": { "before_compaction": 15, "limit": 2 } }
  ```
- **`session/prompt`**: Sends a new user prompt, creating the session if it doesn't exist.
  ```json
  { "jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": { "text": "hello" } }
  ```
  **Result:** `{ "status": "accepted", "run_id": "...", "message_id": "..." }` (idle) or `{ "status": "enqueued", "run_id": "...", "message_id": "..." }` (running). `message_id` is the AG-UI wire ID of the durable user row, so clients can reconcile an acknowledged prompt with a later transcript snapshot. It is `null` only for test executors without durable admission.

  Optional `timeout_secs` parameter limits run duration. Positive values can only
  shorten the target agent's configured run limits policy; they cannot extend
  beyond it. Omitted, null, zero, or negative values inherit the agent's default.
  ```json
  { "jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": { "text": "hello", "timeout_secs": 300 } }
  ```

  Optional `attachment_refs` parameter supplies `cid:media:` attachment refs
  (as returned by the upload endpoint) with the prompt (attachment-only prompts
  still require a `text` field, which may be `""`):
  ```json
  { "jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": { "text": "what is this?", "attachment_refs": ["cid:media:..."] } }
  ```
  When access rules are configured, each newly supplied `cid:media` ref is
  authorized against its source session before anything is admitted: the
  caller needs the same access to the session that uploaded the attachment
  that the session routes require — matching owner (including alias
  expansion) or admin scope on the source agent, with the source agent
  normalized for the destination cluster (bare for the default cluster,
  `agent@cluster` otherwise). For an existing, accessible session, at most 32
  `cid:media` refs are accepted per prompt; a longer list is rejected as
  `-32602` (HTTP 400) before any broker work, and prompts without `cid:media`
  refs do no broker work at this layer at all. An unauthorized or
  unattributable source (no record, no named agent, or a record that cannot be
  decoded) returns the generic `-32005` error below for the whole list, before
  the session log gains any entry or a turn is activated. If the source
  session's metadata cannot be read because the broker is unavailable — the
  open, or a read classified as broker unavailability — the prompt fails
  closed with `-32003` (HTTP 503), logged server-side at `warn`, so an outage
  is not mistaken for a denial. Admitting an authorized ref lets the
  destination session use its content. Same-session refs, a caller's own
  cross-session refs, and admin callers keep working; without access rules a
  ref remains a bearer capability. When access rules are enabled and the target
  session does not exist yet, attachment validation runs before metadata
  creation: unauthorized, malformed, or `>32` `cid:media` refs all return the
  guard's HTTP `404 Not Found` (not `400` / `-32602` or `-32005`), and broker
  unavailability returns HTTP `503 Service Unavailable`, leaving no session
  created.
- **`session/cancel`**: Interrupts the session's current turn by appending one
  durable `Cancel` to its session log. Takes no parameters — an interrupt always
  targets whatever turn is running. It returns as soon as that append is
  acknowledged, not when the worker has finished stopping its tools.
  ```json
  { "jsonrpc": "2.0", "id": 3, "method": "session/cancel" }
  ```
  **Result:** one of
  - `{ "outcome": "idle" }` — no turn was running, so nothing was appended.
  - `{ "outcome": "accepted", "cancel_seq": 12 }` — the `Cancel` landed at that
    log sequence.
  - `{ "outcome": "already_interrupted", "cancel_seq": 12 }` — a `Cancel`
    already terminates this turn. Repeating the call is harmless.
- **`session/compact`**: Requests manual compaction of the session's conversation history.
  Takes no parameters.
  ```json
  { "jsonrpc": "2.0", "id": 4, "method": "session/compact" }
  ```
  **Result:** one of
  - `{ "status": "submitted", "compaction_id": "..." }` — compaction request submitted to the session log.
  - `{ "status": "already_in_flight", "compaction_id": "..." }` — attached to an existing compaction operation.
  - `{ "status": "nothing_to_do", "outcome": { ... } }` — tail log indicates compaction is unnecessary. `outcome` is an adjacent-tagged `CompactOutcome`:
    - `{ "status": "compacted" }` — session was recently compacted.
    - `{ "status": "unchanged", "detail": "no_user_messages" | "nothing_eligible" | "already_compacted" }` — nothing to compact for the given reason.
    - `{ "status": "failed", "detail": "..." }` — prior compaction attempt failed with the error message in `detail`.

**Error Codes:**
- `-32001`: Unknown session (HTTP 404) for operations that require an existing session, such as `session/get`, `session/history`, `session/cancel`, `session/compact`, and read-state updates. `session/prompt` creates the session if absent.
- `-32003`: Session actor or history storage unavailable (HTTP 503). Transient: retry the call. For existing sessions, broker outages during attachment source checks also return `-32003` (HTTP 503). On unseen IDs, broker outages during metadata read/reservation or pre-reservation attachment checks instead return HTTP `503` with the guard's JSON error body, not JSON-RPC `-32003`.
- `-32004`: Prompt rejected (HTTP 409), including a prompt on an existing session whose attachment refs cannot be resolved or parsed (on an unseen ID under access rules, pre-reservation attachment rejections return the guard's HTTP 404 instead).
- `-32005`: Attachment not found (HTTP 404): with access rules configured, a `session/prompt` attachment ref on an existing session whose source session the caller cannot access, or that has no readable, decodable owner record. Generic by design; it does not reveal whether the referenced object exists. (On an unseen ID, unauthorized, malformed, or `>32` `cid:media` refs return the guard's HTTP 404.)
- `-32601`: Method not found
- Standard JSON-RPC 2.0 codes (-32700, -32600, -32602); with access rules configured on an existing session, `session/prompt` also returns `-32602` (HTTP 400) for more than 32 `cid:media` refs (on an unseen ID, `>32` `cid:media` refs return the guard's HTTP 404 instead).

`session/cancel` on an idle session is not an error; it returns
`{ "outcome": "idle" }`.
