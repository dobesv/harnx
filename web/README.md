# Harnx Web Chat Client

This is the first-version React + Vite + TypeScript web chat client for the `harnx-serve` AG-UI server, as tracked in issue [#959](https://github.com/ai-tools/harnx-ag-ui/issues/959).

## Prerequisites

- **Node.js**: ≥ 24.12.0 (pinned in `web/.nvmrc`)
- **pnpm**: ≥ 11.10.0 (pinned in `packageManager` field)

This is a standalone project within the `web/` directory. Rust developers do not need to modify their environment to run the frontend.

## Local Development Loop

Developing the chat client requires a two-terminal setup: one for the backend server and one for the frontend dev server.

### Terminal 1: Backend (harnx-serve)

Run the AG-UI server in dry-run mode. This serves the API in "echo mode" (no LLM or persistence required), which is sufficient to verify the connection.

```bash
cargo run --bin harnx-serve -- --dry-run
```

- **Server URL**: http://127.0.0.1:8000
- **Verification**: `GET http://127.0.0.1:8000/v1/agents` should return at least one agent.

### Terminal 2: Frontend (Vite)

Install dependencies and start the Vite development server.

```bash
cd web
pnpm install
pnpm dev
```

- **Vite URL**: http://localhost:5173

### Vite Dev Proxy

The development server is configured in `web/vite.config.ts` to proxy requests starting with `/v1` to `http://127.0.0.1:8000`. This allows the client to use same-origin relative URLs (e.g., `/v1/chat/completions`) and bypasses CORS during development.

The proxy is configured to be **SSE-safe**. It disables buffering for `text/event-stream` responses, ensuring that assistant streaming (thinking and tool calls) passes through to the browser unbuffered.

## How to Use

1. Open http://localhost:5173 in your browser.
2. Select an agent from the list.
3. Click **"New chat"**.
4. Type a message and press Enter.
5. Watch the streamed assistant reply. Text, thinking, and tool calls will render as the agent emits them.
6. Use the **Cancel** button to stop a running turn.

## Feature Scope (v1)

- **Included**:
  - Streaming text, thinking, and tool-call rendering.
  - Session switching.
  - File attachments with local pending previews and confirmed removal.
  - Turn cancellation.
  - Tool approval and session handoff confirmations (approve/deny responses and reconnect replay).
  - Middleware interactions: `confirm` approve/deny dialogs and `a2ui` modal forms (Text, Button, ChoicePicker, TextField, Card, Column) with interactive editing, canonical response mapping, server rejection display, and deny dismissal.
  - Non-modal A2UI surfaces: inline interactive surfaces attached to tool-call cards or rendered directly in the thread without blocking the composer or conversation flow. Operators submit actions via `session/surface_action` with pending, resolved, and error states; resolved surfaces hydrate from durable log events.
  - Thinking rendering: live reasoning (AG-UI `THINKING_*` / `REASONING_*`
    events) and hydrated reasoning render as collapsible "Thinking" `<details>`
    blocks (`web/src/components/ThinkingBlock.tsx`), open while streaming and
    collapsed when done or on reload. Two hydration wire formats are supported:
    - **Structured `history_reasoning` (current)**: `ChatProvider.tsx` sends
      `x-harnx-snapshot-features: history-reasoning, tool-coalesce, runtime-notes`
      on same-origin requests (omitted on cross-origin URLs to avoid CORS
      preflight failures against older servers) so SSE streams emit explicit
      snapshot units: `[lifecycle closes if needed]`, `history_snapshot_start`,
      `MESSAGES_SNAPSHOT`, `session_compaction` (always present, including
      `null`), enabled `history_reasoning` (`name: "history_reasoning"`,
      `value: Record<string, string[]>`), enabled `history_tool_coalesce`, and
      `history_runtime_notes` last (legacy servers without `runtime-notes` emit
      `session_compaction`, lifecycle closes, `MESSAGES_SNAPSHOT`, and then
      `history_reasoning` / `history_tool_coalesce`; see
      [`harnx-serve` history docs](../crates/harnx-serve/docs/history.md#runtime-note-display-companions)).
      `HarnxHttpAgent` consumes this control metadata and injects synthetic
      `role: "reasoning"` messages (`id: "<ownerId>:reasoning-<index>"`)
      immediately before each owning assistant message so
      `@assistant-ui/react-ag-ui` hydrates reasoning parts without exposing the
      raw custom event. Each `history_reasoning` map replaces the previous map
      (including `{}`). RPC/HTTP history responses (`session/get`,
      `session/history`, `GET .../history`) include the same sibling
      `history_reasoning` map for `ArchivedHistoryMessages.tsx`.
    - **Legacy inline `<think>`/`<thinking>` tags (fallback)**: older servers
      without `history_reasoning` emit inline tags inside assistant message
      content. `MessageTextPart.tsx` reads
      `useAgUiDisplayExtras<HarnxDisplaySidecar>()?.hasHistoryReasoning` when the
      sidecar is present and falls back to `useHistoryReasoningSupport()` only
      when the sidecar is absent; `ArchivedHistoryMessages.tsx` checks whether
      `history_reasoning` is present on the RPC/HTTP history response. Both
      parse inline tags only for `assistant` messages and only when structured
      `history_reasoning` is absent, so literal `<think>`/`<thinking>` tags in
      user/system rows or modern assistant answers render verbatim in both views.
    - **Upgrade / cross-origin note**: servers strip inline `<think>` tags from
      assistant snapshot text unconditionally and deliver reasoning via
      `history_reasoning` only when requested by `x-harnx-snapshot-features`
      (`history-reasoning, tool-coalesce, runtime-notes`). Because that header
      is sent only on same-origin requests, cross-origin web deployments do not
      receive structured `history_reasoning`, `history_tool_coalesce`, or
      `history_runtime_notes` in the main transcript (archived history still
      displays them via RPC/HTTP). Old web builds paired with a new server also
      lose thinking in hydrated reloads because they do not send the opt-in
      header; deploy matching web assets alongside the server (server-first for
      cross-origin).
- **Out of Scope** (Deferred to `harnx-webui-parity` backlog):
  - General transcript message editing and history rewinding.
  - Model switching.
  - NATS single-owner-route fanout redesign for multi-client tool approvals.

When a message is accepted for an existing session while the agent is busy, the
client shows it as queued and keeps the composer available. The queued row is
replaced by the server-authored transcript row when the session update arrives.
The `session/prompt` RPC can return `enqueued` before the subscriber hydrates
the durable user row. The response includes that row's `message_id` so the
client can replace the exact queued row, even when another tab sends the same
text. Queued rows are displayed outside assistant-ui's message runtime:
adding one there would cause a promptless session refresh to resend it as a new
turn. `pendingPrompts.ts` retires each queued row by ID when hydration completes.
If an older server omits `message_id`, the accepted row stays visible until a
page reload because the client cannot safely identify its transcript counterpart.
If another client deletes or rewinds an acknowledged row before this tab hydrates
it, its queued placeholder can also remain until reload. Retiring that placeholder
safely requires an authoritative deletion signal; a timeout could hide a prompt
that is still queued behind a long-running turn.

## Build and CI

### Production Build
To generate a production build in `web/dist/`:
```bash
pnpm build
```

### Type Checking
This project uses TypeScript project references. The root `tsconfig.json` has `"files": []` and only references sub-projects. Run `-b` (build mode) to typecheck all files:
```bash
pnpm exec tsc -b
```
A bare `tsc --noEmit` loads the root config and typechecks **zero files** — it always exits 0 and provides no verification. This is a common footgun: always use `tsc -b`.

### CI Workflow
The web client is integrated into the `.github/workflows/web-ci.yml` lane. It runs automatically on any changes to the `web/**` path.

## Future: Release Embedding

Single-binary embedding via `rust-embed` (embedding the `web/dist` assets into the `harnx-serve` binary) is deferred and does not gate the v1 release. See the `harnx-webui-parity` backlog for details. Currently, the web client is served exclusively via the Vite dev server or a standalone static host.

### Compaction snapshots and atomic snapshot units

`patches/@assistant-ui__react-ag-ui@0.1.13.patch` fixes the pinned adapter's
snapshot handling and pairs with `ChatProvider.tsx` for atomic runtime snapshot
publication (`history_snapshot_start` -> `MESSAGES_SNAPSHOT` -> companions ->
single `publishUpdate()`). A snapshot between tool rounds discards the
accumulator's completed parts (`RunAggregator.checkpointSnapshot`) and anchors
the next reply on the new transcript head while keeping open text, reasoning,
and pending tool state live. Status-only events after a snapshot don't create an
empty assistant row.

`useAgUiDisplayExtras<T>()` exposes committed per-snapshot display metadata
(`compactionMetadata`, `hasHistoryReasoning`, `historyCoalesceKeys`,
`historyCoalesceResultIds`, `runtimeNotes`) alongside the committed message
tuple in the same React render without extra renders. Snapshot imports with
`history_reasoning` replace earlier historical reasoning instead of merging it
back in (`history_reasoning: {}` clears stale historical reasoning while keeping
active stream reasoning). Malformed top-level `history_reasoning` payloads
(`parseHistoryReasoning` returning `undefined`) are ignored rather than coerced
to `{}`, leaving prior reasoning and pending legacy idle snapshots intact;
legacy streams without `history_snapshot_start` still flush pending snapshots
after the 50 ms `SNAPSHOT_REASONING_FLUSH_MS` delay when `history_reasoning` is
absent, trigger the same abort/recovery path on strict import failure, and
retain `lastFlushedIdleSnapshot` only after a successful flush. Per-message
runtime-note metadata (`__harnx_display`) is stripped in `toAgUiMessages` before
SDK assignment and outbound serialization.

`registerAgUiSnapshotExtras` triggers a full synchronous transaction inside
`AgUiThreadController` (not just pinning the public `snapshot`): on import
failure it rolls back `session`, `snapshot`, `state`, `displayExtras`,
`(activeRunAgent ?? agent).messages`, `RunAggregator`, and internal
replay/history-ID maps together, and defers history persistence and
tool-result resumes until after `publishUpdate()`. Aborted staged or legacy
snapshot arrays are marked via `markAgUiSnapshotAborted` (`isAgUiSnapshotAborted`
in `@assistant-ui/react-ag-ui`) so an aborted publication cannot later mutate
controller state. Legacy recovery registers `{}` without `displayExtras` so the
controller still enables strict rollback while `hasNextDisplayExtras`
(`snapshotExtras?.displayExtras !== undefined`) clears stale `displayExtras` to
`undefined` instead of forging an empty sidecar.

On protocol errors, 10s unit/publication watchdog timeouts, or strict controller
import failures, the transaction marks the failed primary run `observeOnly` and
issues at most one sterile recovery POST (`messages: []`, `state: {}`,
`tools: []`, `context: []`, `forwardedProps: {}`, no `resume`) via a fresh
transport-only `HttpAgent` inside the owning `HarnxHttpAgent.runAgent` call (at
most two POSTs per `runAgent()` call total; never via scheduler reload or a live
SDK agent that could re-trigger prompts, tools, or approvals). Recovery
distinguishes a genuine primary `RUN_ERROR` from observer/transport failures: a
recovery-stream `RUN_ERROR` is treated as an observer failure (never child
terminal authority), whereas after a genuine primary `RUN_ERROR`
(`sawPrimaryServerRunError`), recovery `RUN_STARTED`/`RUN_FINISHED` events are
suppressed (`suppressLifecycleAfterPrimaryRunError`), primary diagnostics are
preserved, and coherent foreground recovery commits re-emit `RUN_ERROR` so
unresolved `sub_agent_progress` children transition to `failed` (`ChildMetricsSubscriber`
holds child failure across recovery lifecycle events and the 5s startup grace
via `pendingFailureRef`). First coherent snapshot publication disarms the
initial 10s recovery deadline (`disarmInitialDeadline()`) so healthy joined
streams past 10s stay open, while later explicit units keep per-unit 10s
`watchdogTimer` limits and post-publication or recovery failures latch
`recoveryExhausted` (retaining the last committed tuple) until a fresh
`runAgent()` call. Because `recoveryExhausted` makes both `isSyncBlocked()` and
`isSyncExhausted()` true, mounted `RuntimeSessionSubscriber` observers discard
passive SSE wakeups rather than auto-rearming or resubmitting prompts;
recovering an exhausted mounted session requires reload or session remount, not
an accepted `session/prompt` RPC.

`RuntimeSessionSubscriber` separates its sync-state subscription
(`[enabled, eventsUrl, syncBindingKey]`, with `syncOwner={agent}`) from its SSE
`EventSource` effect (`[enabled, eventsUrl]`), so replacing `HarnxHttpAgent` on
the same URL rebinds `subscribeSyncState` and flushes one coalesced
`pendingWhileBlocked` wakeup without recreating `EventSource`. In
`SubAgentSessionNotes.tsx`, `ChildMetricsSubscriber` fences callbacks via
per-instance `activate`/`dispose` tokens and keys `observerErrors` by
`{ instanceKey, message }` (`agent:sessionId:startedAtMs`) so removed-and-readded
notes or disposed observers cannot surface stale alerts.

The adapter notifies listeners of streamed content from a zero-delay timer, so
a test that reads thread state right after an event waits a timer tick first.

Keep the source and distributed JavaScript changes in sync when updating this
patch. `ChatProviderCompactionStreaming.test.tsx` and
`ChatProviderSnapshotAtomic.test.tsx` use the real mounted runtime and must
pass before updating or removing the patch. Ship the patched web bundle with or
before the runtime that emits explicit snapshot units. Compaction lifecycle
CUSTOM events update Harnx state without synthesizing chat message parts.

## HTTP Layer Architecture

HTTP calls span two modules, not one: `web/src/api.ts` and `web/src/cancellationApi.ts` (added in PR #1817). Shared primitives live in `web/src/httpClient.ts` to avoid circular imports.

### Retry Behavior

- **Reads auto-retry:** `listAgents`, `listSessions`, `getAgent` use `fetchJsonWithRetry` with capped exponential backoff (initial ~0.5–1.5s, steady-state mean 60s) and jitter. Backend outages show a connecting state during initial load or a non-blocking banner for background failures.
- **Writes do not replay:** `createSession`, `uploadAttachment`, `sendPrompt`, `submitHitlDecision`, and `cancel` use `observedFetch` — they notify connection status but never auto-retry. The caller manages retry timing.

### Status Classification Order

**Status classification happens BEFORE body parsing.** This is critical:

- HTTP 5xx responses (including 502/504 from proxy or ingress with HTML bodies) are classified as `TransientError` and enter the retry loop.
- HTTP 4xx responses are classified as `PermanentError` and fail immediately.
- Malformed JSON on 2xx is a `PermanentError`.

A 502 Bad Gateway with an HTML error page must retry, not fail permanently as "malformed JSON."

### Cancel Semantics (from PR #1817)

`cancel()` in `cancellationApi.ts` preserves its original contract:
- Parses JSON body before checking `res.ok`, so a JSON-RPC error (e.g., `-32002` idle session) can be inspected.
- Treats `-32002` as benign success (session already idle).
- Uses a 15-second `AbortSignal.timeout` (`CANCELLATION_TIMEOUT_MS`), aligned with `GET_TIMEOUT_MS` to avoid spurious degradation on slow-but-valid responses.

### Session List Pagination and Refresh

The session list (`useSessionDiscovery`) implements keyset pagination over the backend's `GET /v1/agents/:agent/sessions` endpoint. Key invariants:

- **Explicit pagination state**: `hasLoadedExtraPagesRef` tracks whether pages beyond the first have been loaded. Refresh behavior differs based on this flag:
  - When false, page-1 refresh adopts the server's `next_cursor` and drops stale items that fell off page 1 (except the `selectedSessionId` placeholder).
  - When true, refresh merges page 1 into the multi-page list while keeping the tail cursor (a valid keyset position).
- **Cursor version guard**: `loadMoreVersionRef` increments on each successful `loadMore`. A reconcile in flight when `loadMore` completes cannot clobber the advanced cursor.
- **Deep-link placeholder handling**: An unhydrated `selectedSessionId` placeholder is excluded from cursor/presence checks, preserving it for hydration by subsequent pages.
- **IntersectionObserver cascade prevention**: In `useSessionPaginationObserver` (`useSessionPagination.ts`, rendered via `SessionLoadMore` in `SessionPicker`), the observer effect depends on `[hasMore, containerRef, sentinelRef]` with stable refs. A `wasIntersectingRef` gate ensures `loadMore` triggers only on transitions into view (`isIntersecting && !wasIntersecting`), not on replayed observer callbacks after load completion.
- **Synchronous loading guard**: `isLoadingMoreRef.current` is set synchronously at the beginning of `loadMore()` before any async tick, preventing same-tick duplicate triggers from concurrent sentinel intersections or manual button clicks.

### Session Status is Event-Driven (issue #2116)
Status derives from AG-UI run-lifecycle events (`RUN_STARTED`, `RUN_FINISHED`, `RUN_ERROR`,
`turn_interrupted`, `hitl_pending_approval`). The SSE `/events` endpoint is a lossy wake-up
channel only; authoritative status flows through the AG-UI run stream. If UI state appears stale,
reload re-hydrates from the server's durable log.

### Abort vs Timeout Classification

`AbortSignal.timeout()` rejects with a `TimeoutError` DOMException (name `'TimeoutError'`), **not** `AbortError`. The `isAbortError()` predicate in `httpClient.ts` matches both:

- `name === 'AbortError'` — caller-aborted requests, component unmount
- `name === 'TimeoutError'` — `AbortSignal.timeout()` expiry
- String messages like `'signal is aborted without reason'` — benign SDK aborts

Timeouts must **not** trigger `noteTransientTrouble()`, or slow-but-valid polls flip the connection banner (historical root cause of #1861). When extending abort predicates, ensure restore/cleanup paths remain unconditional — only gate user-facing error surfacing on the benign check.

### DEV Test Seam

In development mode (`import.meta.env.DEV`), `window.__harnxConnection = { initialDelayMs, maxDelayMs }` compresses backoff delays for E2E tests. Production ignores this override. Tests set this via `page.addInitScript()` before page load.

### Connection Coordinator

`web/src/connection.ts` is a React-free module-level singleton implementing the retry round scheduler with frozen snapshots. React integration uses `useSyncExternalStore` in `web/src/useConnectionStatus.ts`. Do not import React in `connection.ts` — it must remain UI-agnostic for potential non-React consumers.

### assistant-ui Tool-Call Status Semantics

`@assistant-ui/core` derives tool-call status via `getAutoStatus` (`runtime/utils/auto-status.ts`). A tool call with `result === undefined` receives:

- `{ type: "running" }` only when on the **last, actively running** message
- `{ type: "requires-action", reason: "tool-calls" }` (plain pending) once no longer last — e.g., a session reconstructed in a second tab (promptless join appends a trailing message)
- `{ type: "requires-action", reason: "interrupt" }` for genuine HITL approval/interrupt

`type: "requires-action"` is overloaded: it means both "pending execution" and "needs human action." Any UI rendering tool-call status MUST inspect `status.reason`:
- `reason === "interrupt"` → genuine alert (amber icon, expanded)
- `reason !== "interrupt"` (including `"tool-calls"`) → pending (spinner, collapsed)

`toMessagePartStatus` passes `message.status` through to the part, so `reason` is available.

In this app, HITL approvals render via a separate path (`web/src/App.tsx` `useAgUiInterrupts()` → `BatchInterruptUI`) — not via `ToolCallCard`. See `toolCallPresentation.ts` (`getToolCallPresentation`) for the `isPending`/`isActionRequired` derivation. Issue #1827.

### Attachments

Use **Attach file** to select an image, PDF, or plain-text file. Pending files
appear above the message input, with **View** and **Remove attachment** controls.
View opens an accessible preview dialog; removing a file requires confirmation.
Text previews are limited to 256 KiB, while sending includes the complete file.
Unsent files belong to the local composer and are uploaded when sending.
