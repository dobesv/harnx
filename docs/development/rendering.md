# Transcript rendering and usage accounting

[Documentation](../README.md) · [Contributor guide](README.md)

Preserve think tags, compaction views, transcript identity, and token accounting.

### Think-tag rendering contract (issues #2437, #2488, #2858)

Thinking text is persisted and streamed wrapped in literal `<think>\n…\n</think>`
tags: session persistence (`harnx-runtime/src/config/session.rs::add_assistant_text`;
the legacy REST view `harnx-serve/src/lib.rs::history_message_content` folds
tool-call thoughts the same way), the streaming bracket
helpers in `harnx-client` (`SseHandler::thought`, `claude_transition_reasoning`,
`openai_transition_reasoning`), the non-streaming `format!`s in `claude.rs`,
`openai.rs`, and `bedrock.rs`, and inline-thinking models emitting tags inside
normal text. Persistence and the live stream keep the tags as the wire format
(issue #2858 changed only what history snapshots emit): the server strips
leading wrappers from snapshot assistant content and returns the reasoning in
a side-channel `history_reasoning` map; frontends split live inline tags for
display.

- Display splitting uses `harnx_core::text::THINK_TAG_PAIRS` (`<think>` and
  `<thinking>`; case-sensitive, no nesting, no code-fence special-casing).
  Consumers: the TUI (`assistant_render.rs`), the CLI
  (`streaming_think_segmenter.rs`, which must run at the `cli_event_sink`
  boundary because the sink's partial-line raw writes bypass `MarkdownRender`),
  and the web port `web/src/lib/thinkBlocks.ts` (legacy fallback only — see the
  history-snapshot bullet below). The TS port must stay
  semantically identical to `split_think_blocks` — its vitest cases mirror the
  Rust unit tests, including the single-newline trim at tag boundaries.
- `strip_think_tag` (`harnx-core/src/text.rs`) is LLM-facing: it removes a
  leading think block before replaying history to providers, and must stay
  leading-only. It also strips sub-agent delegation results returned to the
  parent (`subagent_toolset/termination.rs::result_value` and
  `terminated_result/public_progress.rs::from_entries`, issue #2634); raw turn
  results, CLI termination synthesis, and child session logs keep thinking. In
  `synthesize_termination`, a durable progress read of `Some(empty)` is
  authoritative — only `None` (failed/timed-out read) may fall back to the raw
  live sink (`sanitized_empty_durable_progress_does_not_expose_later_live_reasoning`).
  `split_think_blocks` is display-facing (any position, ordered
  segments). Keep the contracts separate.
- History snapshots strip thinking server-side (issue #2858).
  `crates/harnx-serve/src/history_projection.rs::split_history_reasoning` is
  snapshot-facing and has its own semantics: it removes only *leading,
  writer-shaped* wrappers — `<think>\n…\n</think>` followed by `\n\n` (model
  adapters), one `\n` (session storage) or end-of-string — looping over
  consecutive wrappers and coalescing adjacent duplicates. Mid-text, fenced,
  `<thinking>` and unclosed tags stay verbatim, and the answer is never
  trimmed. It runs on assistant `Text` and `ToolCalls.text` (tool-call turns
  can be stored with role `Tool`) only; user/system/tool-result rows are
  untouched and a reasoning-only row keeps `content: ""`. Callers:
  `history_projection::project_message`, which feeds `HistorySnapshot`
  (`transcript_snapshot.rs`: the MESSAGES_SNAPSHOT payload and `session/get`)
  and `session_history/{groups,projection}.rs` (`session/history` and HTTP
  history pages). The `ModelEvent::Final` fallback
  `ag_ui.rs::emit_final_content` calls `split_history_reasoning` directly
  (thoughts re-emitted only when none were streamed as THINKING events). Stripped
  reasoning is returned as a `history_reasoning` map keyed by the emitted
  assistant row ID: a sibling of `history_snapshot` in RPC/HTTP responses, and —
  when an SSE request opts in via `x-harnx-snapshot-features`
  (`history-reasoning`) — a `CUSTOM history_reasoning` companion event
  (`transcript_snapshot.rs::SnapshotFeatures`). Without `runtime-notes`,
  `history_reasoning` follows each `MESSAGES_SNAPSHOT` immediately; when
  `runtime-notes` is also negotiated, `session_compaction` precedes
  `history_reasoning` inside the explicit snapshot unit (see
  [`harnx-serve` history docs](../../crates/harnx-serve/docs/history.md#runtime-note-display-companions)).
  The web client consumes the structured map (`ChatProvider.tsx` injects
  synthetic `role: "reasoning"` rows and exposes committed snapshot state via
  `useAgUiDisplayExtras().hasHistoryReasoning`, falling back to
  `historyReasoningSupport.ts` only when the sidecar is absent —
  `MessageTextPart.tsx`), so `thinkBlocks.ts` inline splitting is an
  assistant-only legacy fallback for older servers.
- CLI raw/non-TTY output keeps literal tags byte-for-byte — scripts may parse it
  (`raw_and_non_tty_output_remain_byte_identical` in `cli_thought_tests.rs`).
  TTY output instead prints a dim `Thinking` label plus DarkGray DIM+ITALIC
  text, the same styles the TUI uses in `assistant_render.rs`.

### Non-TUI stderr progress-line rewriting

On an interactive terminal, repeated stderr progress updates for the same
sub-agent or tool timer overwrite the previous update in place instead of
scrolling the screen. Each rewrite moves the cursor up over the wrapped rows
of the last progress line and clears everything below it with
`\x1b[{rows}A\r\x1b[J`.

- Code: `CliAgentEventSink` in `crates/harnx/src/cli_event_sink.rs`;
  `ProgressLines` and `ProgressKey` in `crates/harnx/src/cli_progress_line.rs`.

Three rules keep cursor movement from erasing unrelated output or miscounting
wrapped rows:

- **Write to stderr during a turn through the sink, or count the write.**
  Every rewrite clears from the previous progress line to the bottom of the
  screen. Output that goes through the sink breaks the chain first. Code that
  must write to stderr directly wraps the write in
  `stderr_guard::write_external_stderr`, which counts it under a lock the
  sink also holds while printing a progress line; the next progress line sees
  the count changed and starts a new line. Any other direct write to stderr
  will be erased by the next same-key update.
  - The lock is process-wide and not reentrant. The wrapped closure must be
    one short write straight to stderr: no printing through the sink and no
    nested `write_external_stderr` call, or the process deadlocks.
  - The sink takes the lock only when a rewrite is possible (rewriting
    enabled and terminal width known), and flushes any partial stdout line
    before taking it, so a stalled stdout can't hold up broker notices.
  - `stderr_guard` is compiled into both the `harnx` library and binary, so
    each has its own counter. The binary's sink and broker notices share one;
    the library has no broker notices.
  - At turn exit, `clear_tool_timers()` calls `break_chain()` so post-turn
    stderr output from `main.rs` is preserved. An RAII guard in
    `oneshot_nats::run_turn_select_loop` ensures this runs on every exit path.
  - `broker_notice_stderr` writes broker notices on a dedicated thread to a
    duplicated stderr fd, wired by `LocalBrokerScope::begin`, and uses
    `write_external_stderr`, so a broker relaunch notice mid-turn stays
    visible. It checks that stderr is writable inside the lock.
  - Code: `crates/harnx/src/cli_event_sink.rs`,
    `crates/harnx/src/cli_progress_line.rs`,
    `crates/harnx/src/stderr_guard.rs`,
    `crates/harnx/src/oneshot_nats.rs`, `crates/harnx/src/main.rs`, and
    `crates/harnx/src/broker_notice_stderr.rs`.

- **Break the rewrite chain on every event by default.**
  `CliAgentEventSink::emit` calls `break_chain()` for every event unless
  `keeps_progress_chain` explicitly allows it. New `AgentEvent` variants
  therefore break the chain automatically instead of risking erased output.
  - Allowed events that print conditionally must call `break_chain()` whenever
    they emit. Currently this is `ToolEvent::Update` in
    `CliSinkState::tool_update`.
  - Progress lines that must stay visible pass `keep = true`, which ends the
    chain so the next update starts on a new line. This applies when
    `pending_interaction.is_some()` or `is_subagent_terminal` is true
    (`Done`, `Failed`, `Cancelled`).
  - Code: `keeps_progress_chain`, `CliSinkState::tool_update`,
    `CliSinkState::print_progress_line`, and `is_subagent_terminal` in
    `crates/harnx/src/cli_event_sink.rs`.

- **Read terminal width from stderr with `rustix`, never `crossterm::terminal::size()`.**
  Rewriting turns on only when `std::io::stderr().is_terminal()` is true and
  `TERM != "dumb"`. `crossterm::terminal::size()` queries `/dev/tty` or stdout,
  or falls back to `tput` defaults when redirected. Those targets can belong
  to a different terminal or a pipe and miscount wrapped rows.
  - On Unix, `stderr_columns` reads columns from stderr itself with
    `rustix::termios::tcgetwinsize`. On non-Unix targets such as Windows, it
    returns `None` and keeps one line per update.
  - Unknown width, zero width, or a width change since the recorded line
    suppresses rewriting for that update.
  - `ProgressLines::begin` samples the width before printing and
    `ProgressLines::finish` samples it again after. If the terminal was
    resized in between, the line isn't recorded, since its row count depends
    on which width it wrapped at.
  - Rows are counted per newline-separated part of the line, each wrapping
    on its own. A line with any other control character (carriage return,
    tab, escape) isn't recorded, since its rows can't be counted from the
    text.
  - Code: `ProgressLines::detect`, `ProgressLines::begin`,
    `ProgressLines::finish`, `rows`, and `stderr_columns` in
    `crates/harnx/src/cli_progress_line.rs`.

Tests live in `crates/harnx/src/cli_progress_line.rs` for unit logic and Unix
`fd_columns_reads_a_pty_and_rejects_a_pipe`, and in
`crates/harnx/src/cli_progress_line_tests.rs` for Unix `capture_output`
tests, which require `cargo nextest`.

### TUI transcript items are TUI-local

`TranscriptItem` (`harnx-tui/src/types.rs`) derives only `Clone + Debug` — it is **not** serialized to
NATS. Adding a field or variant is a local TUI change, not a transcript-protocol change. Contrast
with [durable `SessionLogEntry` variants](sessions.md#session-log-entries-and-transcript-protocol), which are protocol-versioned.

New `TranscriptItem::ToolCall` fields (`start_anchor`, `final_elapsed_ms`, `id`) support tool-call
timer display and completion correlation. These are TUI-local; no protocol change.

`coalesce_key` on `ToolCall` and `tool_call_id` on result, failure and sub-agent rows drive
render-time folding of same-key tool-call runs; see
[TUI tool-call run folding](tui.md#tui-tool-call-run-folding).

### Runtime notes: id-based identity, content-based display

Runtime notes are user-role rows the runtime injects (timing notices, replayed
sub-agent starts/cancels, compaction summaries). Identity stays id-based: the
reserved id prefixes (`runtime-note-v1-`, `timing-v1-`, `is_reserved_message_id`
in `harnx_core::runtime_note`) protect admission and execution, and the
`[Runtime note] ` text prefix is never trusted there. Content-prefix matching is
display-only: `runtime_note::compact_display` /
`timing_identity::compact_timing_display` collapse a note to a dim one-liner
for TUI and CLI, and the TUI classifies id-first (`push_user_role_item`,
`harnx-tui/src/lifecycle.rs`) so an admitted prompt that merely mimics the
prefix still renders as `UserText`; id-less callers (live `UserEvent::Message`
carries only content) fall back to content matching.

Adding a runtime-note kind requires updating both TUI/CLI and Web formatting
and tests:

1. Add a `compact_display` arm in `crates/harnx-core/src/runtime_note.rs` (for
   TUI/CLI) **and** a `known_summary` arm (`compact_known_prose` plus any format
   validation in `crates/harnx-core/src/runtime_note.rs`, or
   `known_timing_display` in `timing_identity.rs` for timing notices) for Web.
   Without `known_summary`, Web degrades to the generic `"Runtime note"`
   fallback instead of `compact_display`'s truncated-first-line fallback.
2. Add producer contract tests in `harnx-runtime` that run the producer's exact
   output through both `compact_display` and `known_summary` (see
   `config/session/replay/runtime_note.rs`, `timing_notice.rs`, and
   `config/context_size_notice_tests.rs`, plus the compaction summary check in
   `config/session.rs`), along with Web label tests in
   `crates/harnx-core/src/runtime_note/web_tests.rs` (and
   `crates/harnx-serve/src/snapshot_source/tests/runtime_notes.rs` / `web/` if
   Web rendering or snapshot transport changes). Without contract tests,
   producer wording drift silently degrades the note to fallback labels.

In the Web UI (`web/`), when the client opts in via
`x-harnx-snapshot-features: runtime-notes` (and on `session/get`,
`session/history`, and `GET .../history`), the server emits
`history_runtime_notes` (bounded to 120 Unicode scalars with `"Runtime note"`
generic fallback for unknown, malformed, or receipt-only legacy notices via
`crates/harnx-serve/src/history_projection.rs` and
`harnx-core::runtime_note::known_summary`). `ChatProvider.tsx` commits those
labels atomically with `MESSAGES_SNAPSHOT` via `__harnx_display` user-row metadata
(stripped before SDK assignment and outbound serialization in
`web/src/runtimeNoteDisplay.ts` / `toAgUiMessages`),
and `App.tsx::ChatMessage` and `ArchivedHistoryMessages.tsx::MessageRow` branch
classified rows before user-bubble/Markdown rendering into the shared native
disclosure `web/src/components/RuntimeNoteBlock.tsx`. Disclosures start closed,
preserve open state across unrelated updates for stable `(sessionKey, wireId)`
identities, render complete literal text without Markdown/link/asset evaluation
or live-region announcements, isolate disclosure row layout via `.aui-runtime-note-message`
`contain: layout style` without altering ordinary `.aui-message` rows, preserve
component identities (`MESSAGE_CONTENT_COMPONENTS` in `App.tsx`, unchanged empty
snapshots in `subAgentNotes.ts`, memoized `PendingContext`/`UsageContext` in
`ChatProvider.tsx`) so post-snapshot state commits do not remount ordinary Markdown
rows, and keep `ThreadPrimitive.Viewport` `scrollToBottomOnRunStart={false}` so background
snapshot refreshes and passive hydration do not pull scrolled-up readers to the bottom
(only an accepted explicit user `session/prompt` in `App.tsx` restores bottom-follow via
`viewportStore?.getState().scrollToBottom()` inside `ThreadPrimitive.ViewportProvider`). Explicit
`runtime-notes` snapshot commits in `applyCommittedExplicitUnit` also forward
`MESSAGES_SNAPSHOT` to `onSubAgentEvent` so sub-agent tool-call parent mappings
stay populated.

### TUI browse actions never silently no-op

Transcript browse actions (`e`/`d`/`r`/`c`/`i` on a focused row, `crates/harnx-tui/src/input.rs`)
must show feedback when they cannot apply: call `App::show_footer_notice` (3 s TTL, `types.rs`),
rendered in place of the shortcut hints by the browse and detail footers. A silent `return` on
an inapplicable item is a regression (#2557). Navigation keys and `Esc`/`Enter` clear the notice.

### Compaction-aware transcript rendering

Compacted sessions show a default view: marker (display-safe summary) → kept messages → later
activity. Archived messages are **never** rendered inline.

All interfaces that display session history must use one of two paths:

1. **`harnx_core::transcript_view::default_view`** — returns `TranscriptView { compaction, entries }`
   for frontend projection (`crates/harnx-core/src/transcript_view.rs`). Web and serve use this
   directly; D1 fixture parity tests import
   `crates/harnx-core/tests/fixtures/compaction-history.json`.

2. **`harnx_runtime::replay_default_view_to_sink`** — replays the default view through an
   `AgentEventSink` as `NoticeEvent::Info` for the marker, then entries via the existing renderer
   (`crates/harnx-runtime/src/nats_session.rs`). CLI dump, ACP `load_session`, and TUI
   `.dump session` use this shared adapter.

When adding a new history interface, call one of these and add a parity test against the shared
fixture. Do not introduce a third view model or bypass the shared compaction logic.

For browse-back UI (D4), clients call `session/history` via JSON-RPC or HTTP GET. This API is
read-only, uses the same guards as `session/get`, and returns pages with frozen cursors that
survive cache eviction or server switches. See `crates/harnx-serve/README.md#history-paging`.

### Entry rendering for text output

`replay_entries_to_sink()` (`nats_session.rs`) renders `SessionLogEntry` tuples through a
frontend's `AgentEventSink`. Callers must first apply log mutations (edits/rewinds) if they need
an effective snapshot — the helper renders entries in the supplied order without resolution.
Control entries (`TurnEnd`, `HandoffCommitted`, `HitlApproval*`) are silent
in text rendering because their state hydrates separately from human transcript output.
Legacy `SubAgentStarted` entries are silent too and hydrate no frontend state;
they still render a runtime note into model context.

For compacted sessions, prefer `replay_default_view_to_sink()` instead — it emits the marker
first, then the default-view entries. Use `replay_entries_to_sink` only when rendering a specific
explicitly-sliced window (e.g. D3 browse-back pages).

`MessageContent::to_text()` (`harnx-core/src/message.rs`) extracts text only and drops image
parts — it's for LLM-facing contexts. Human-readable transcripts (CLI dump/`--follow`, TUI
history, REST `/history`, session-history search) must use `to_transcript_text()` instead,
which renders `ImageUrl` parts as `[image attachment: <cid>]` markers. This ensures image-only
messages produce non-empty output. Render sites: `nats_session.rs:render_message_entry`,
`harnx-tui/src/lifecycle.rs:messages_to_transcript_items_for_cluster`,
`harnx-serve/src/lib.rs:history_message_content`, and
`harnx-runtime/src/session_history.rs:entry_searchable_text`.

### Metadata rendering requires session reconstruction

Text-format session metadata (`.info session` or `harnx info session`) uses `session::render()`
(`config/session.rs:80`) which requires a reconstructed `Session` with model resolution and
token counts. The helper `load_session_for_render()` (`session_format.rs:190`) loads KV metadata,
resolves the model via `overrides.model` or the named agent's config (falling back to the
recorded override ID or an unknown model when local configuration is unavailable), reconstructs
transcript-derived fields (`turns`, `tokens`), and calls `update_tokens()`. Do NOT pass the raw
`SessionMetadata` KV record to `session::render()` — it lacks resolved model and transcript state.

## Usage Accounting Semantics

`ModelEvent::Final.usage` (`harnx-core/src/event.rs:66-71`) is a **display-only per-turn total** that
sums every model completion in that turn's tool loop. Session cumulative totals and status-bar
metrics use a **separate mechanism**: `record_completion_usage` in `config/mod.rs:1082-1085` writes to
`Session.completion_usage` per model call. These mechanisms are independent. Anyone modifying usage
display must keep them separate or they'll double-count.

The durable `SessionLogEntry::TurnEnd.usage` is the in-memory session's `completion_usage` when the
turn ends (`record_turn_end` in `nats_worker/session_turn.rs`). It is a per-turn figure only because
each agent-loop run loads a fresh `Session` from the log (`run_agent_loop_with_nats_outcome`), and
`completion_usage` is never restored from earlier entries, so it starts at zero. `harnx info
script-usage` reports tokens per turn from this field. Keeping a session in memory across turns
would make the entry cumulative and that report wrong without any test failing.

Trace spans are a third, independent record. Each provider request's `llm_request` span
(`harnx-engine/src/request_span.rs`) carries that request's own reported usage and cost, including
failed and cancelled attempts; the `llm_call` span around a call's retries carries none, so totals
come from summing `llm_request` spans only. Prometheus token and cost metrics are recorded once per
successful call at the retry wrapper (`record_llm_metrics` in `harnx-runtime/src/client/retry.rs`)
and don't include failed attempts.

Per-tool-call display usage in `ToolEvent::Update.usage` is also display-only and non-cumulative; it
replaces on each update and is stored in ACP `_meta.harnx:usage` (`harnx-acp-server/src/event_map.rs:254`,
`event_map.rs:354-357` for subagent projection).
