# Web and HTTP frontend contracts

[Documentation](../README.md) · [Contributor guide](README.md)

Verify the Web UI and preserve live state, modal, and tool-update behavior.

### Web/Frontend Verification

**Run all web/frontend commands from `web/`, never the repo root.** The root has no
`package.json`, so corepack cannot resolve the pnpm version and attempts to download
into a read-only cache, failing with `EROFS: read-only file system`. The `web/`
directory has `web/package.json` with the pnpm version pinned in `packageManager`.

```sh
cd web
pnpm exec tsc -b                                    # Typecheck (NOT tsc --noEmit — root tsconfig has files: [] so it always exits 0)
pnpm exec oxlint                                    # Lint
pnpm exec vitest run                                # Unit tests
pnpm test:e2e                                       # Playwright end-to-end tests
```

**Use `tsc -b`, not `tsc --noEmit`.** The root tsconfig sets `files: []` so
`--noEmit` is hollow and always exits 0; `-b` builds the actual project references.

### Session status vs the `/events` wake-up channel

The SSE `/events` endpoint (`session_routes.rs:173`) carries only lossy wake-ups
(`session-updated {after_seq}`, `read-updated`), NOT the authoritative run lifecycle.
Run status flows through the AG-UI run stream:

- **RUN_STARTED/RUN_FINISHED/RUN_ERROR**: emitted by the assistant-ui POST to
  `/v1/agents/{agent}/sessions/{session}` (`ag_ui.rs:1219`). The server derives
  `RUN_FINISHED` from durable completion (`TurnEnd` or `Cancel`); `RUN_ERROR`
  signals worker loss or task failure.
- **turn_interrupted / hitl_pending_approval**: reconstructed from the durable
  log and sent as AG-UI `CUSTOM` events during promptless attach (`ag_ui.rs:1640`).

The Web UI NO LONGER polls JSON-RPC `session/get` for status. Sub-agent rows
derive `running`/`done`/`failed`/`cancelled`/`awaiting_approval` from AG-UI events
on the child stream (`SubAgentSessionNotes.tsx:81`); foreground interruption uses
local optimistic state cleared by the run terminal. When status appears stale,
reload re-hydrates from the authoritative log.

### `session/get` state is derived per read, never cached

`state` in `session/get` (`session_state_json` in `ag_ui_rpc.rs`) is a pure
derivation from one durable read — log entries plus the lease sample
(`load_nats_session_state` in `harnx-serve/src/lib.rs` → `derive_state_from_read`
in `session_actor.rs`). Every replica, and this actor after a failed follow,
derives the same answer, so the actor never assigns a terminal state itself:
`fail_run` (`session_actor.rs`) only closes the stream segment and broadcasts
`RUN_ERROR`, leaving `self.state` to the next read (regression test
`failed_follow_keeps_derived_state_and_broadcasts_run_error`). A read samples
the lease once and cannot poll, so stall detection (`stalled_turn.rs`) proves a
stall from what that single read has and reports `running` whenever it can't.
Prompt rows aren't reliably timestamped: an unclaimed prompt ages from its
admission record's `admitted_at` (`prompt_admission()`), and `worker_lost`
ages from the worker's last timestamped write, within
`harnx_runtime::nats_session::WORKER_LOST_GRACE` (the follower watchdog's
window — don't duplicate it). Wire shapes: [JSON-RPC control plane](../../crates/harnx-serve/docs/control-plane.md#2-json-rpc-20-control-plane)
(`session/get`); background: [busy-state reflection](../nats/clients.md#busy-state-reflection-for-remote-workers)
("stalled" paragraphs).

### Modal and overlay patterns in web

Archived history browse-back (`ArchivedHistoryViewer`) and other modal overlays follow these
invariants:

1. **Focus trap** — `useHistoryDialog` traps Tab/Shift+Tab within the dialog using
   `FOCUSABLE_SELECTOR` (`web/src/useHistoryDialog.ts`). Focus moves to the close button
   on mount and restores the previously-focused element on unmount (ESC or close button).

2. **Background inert** — The opening effect sets `inert` and `aria-hidden="true"` on
   `.app-container` and `overflow: hidden` on `document.body`. The cleanup effect removes both
   attributes and restores the previous scroll state, even on unexpected unmount (session
   switch, provider unmount, navigation).

3. **Stale fetch guard** — `executeFetch` in `web/src/useHistoryPageLoader.ts` combines a generation counter (`activeRequestIdRef`) and
   `AbortController` to abort superseded requests. State updates check the current generation
   before applying. The abort signal is passed to `getSessionHistory`.

4. **Read-only transcript** — Archived history rendering uses the same markdown components as the
   main transcript (`MarkdownCode` with `SyntaxHighlighter`, accessible table wrapper). No
   composer, execution actions, or context injection.

See `web/src/ArchivedHistoryViewer.tsx`, `web/src/ArchivedHistoryMessages.tsx`,
`web/src/useHistoryDialog.ts`, `web/src/useHistoryNavigation.ts`,
`web/src/useHistoryPageLoader.ts`, and `web/src/__tests__/archivedHistory.spec.tsx` for
implementation and test coverage.

Wire contract for `session/get` and live snapshots (AG-UI `MESSAGES_SNAPSHOT` /
CUSTOM `session_compaction`): the synthetic summary message is an AG-UI **assistant** role with
string `content`. External consumers (e.g. workflow-bot) read only `role` + string content and
ignore new fields. New metadata fields (`compaction.*`, optional) are additive; do not change
the shape of existing `history_snapshot` rows.

### Web `tool_update` SSE event and client reducer

The web client (`harnx-serve`) emits `tool_update` custom SSE events for `ToolEvent::Update`, carrying `{ tool_call_id, markdown?, status?, title?, kind?, locations?, usage? }`. Only present fields are included; omitted fields mean "no change".

The client-side reducer (`web/src/toolUpdates.ts`) applies patch semantics matching the Rust side:

- Omitted/undefined fields leave current state unchanged
- `locations: []` explicitly clears locations (empty array is meaningful)
- Terminal status (`Completed`, `Failed`) from live updates is ignored — UI status comes from the tool result, not from patches

The `ToolCallCard` component uses live fields when present: `title` overrides `toolName`, `markdown` takes precedence over `toolSummary`, `kind` maps to icons, and `locations` display as `file:line` pairs. Presentation logic (`web/src/toolCallPresentation.ts`) enforces precedence: error/action-required icons and border colors never get masked by live `kind` or `status`.
