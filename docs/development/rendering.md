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
  (thoughts re-emitted only when none were streamed as THINKING events). Stripped reasoning is returned as a
  `history_reasoning` map keyed by the emitted assistant row ID: a sibling of
  `history_snapshot` in RPC/HTTP responses, and — only when an SSE request
  opts in via `x-harnx-snapshot-features: history-reasoning` — a
  `CUSTOM history_reasoning` event immediately after each MESSAGES_SNAPSHOT
  (`transcript_snapshot.rs::SnapshotFeatures`). The web client consumes the
  structured map (`ChatProvider.tsx` injects synthetic `role: "reasoning"`
  rows; `historyReasoningSupport.ts` flags support), so `thinkBlocks.ts`
  inline splitting is an assistant-only legacy fallback for older servers.
- CLI raw/non-TTY output keeps literal tags byte-for-byte — scripts may parse it
  (`raw_and_non_tty_output_remain_byte_identical` in `cli_thought_tests.rs`).
  TTY output instead prints a dim `Thinking` label plus DarkGray DIM+ITALIC
  text, the same styles the TUI uses in `assistant_render.rs`.

### TUI transcript items are TUI-local

`TranscriptItem` (`harnx-tui/src/types.rs`) derives only `Clone + Debug` — it is **not** serialized to
NATS. Adding a field or variant is a local TUI change, not a transcript-protocol change. Contrast
with [durable `SessionLogEntry` variants](sessions.md#session-log-entries-and-transcript-protocol), which are protocol-versioned.

New `TranscriptItem::ToolCall` fields (`start_anchor`, `final_elapsed_ms`, `id`) support tool-call
timer display and completion correlation. These are TUI-local; no protocol change.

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

Adding a runtime-note kind requires two changes: a `compact_display` arm in
`harnx-core/src/runtime_note.rs` and a producer contract test in `harnx-runtime`
that runs the producer's exact output through `compact_display` (see
`config/session/replay/runtime_note.rs`, `timing_notice.rs`, the compaction
summary test in `config/session.rs`, and the context-size note test in
`config/context_size_notice_tests.rs`). Without the contract test, producer wording
drift silently degrades the note to the truncated-first-line fallback.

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
