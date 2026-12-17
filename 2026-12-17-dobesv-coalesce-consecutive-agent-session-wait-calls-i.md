# Coalesce consecutive tool calls via tool-declared rules (TUI, Web, external clients)

**Summary:** Display-level coalescing of consecutive subagent `session_wait` tool calls, via a reusable facility shared by TUI, Web and other clients (Slack).

**Issue:** https://github.com/dobesv/harnx/issues/3483

## Summary
Agents often call `<agent>_session_wait` (and similar polling tools such as `bash_wait`) several times in a row on the same target, so the TUI, Web UI and Slack show a stack of near-identical tool rows. This plan adds a small, generic facility: a tool declares a coalescing rule in its metadata (`ToolSpec.meta["harnx:coalesce"]`), the Rust runtime computes an opaque `coalesce_key` for each call from that rule when the call starts and persists it with the result, the key travels live and in history to every renderer, and each renderer folds consecutive calls with the same key into one row that shows the latest call plus a count. The owner asked that the logic be reusable by other clients (e.g. the Slack workflow-bot), so the key is computed once in Rust and the grouping rule is documented for external clients; clients only compare strings.

## Context

### Goals and Non-Goals
Goals:
- G1: Tools declare a coalescing rule declaratively in tool metadata; the facility is not specific to waits. Rust toolsets set it with a builder; third-party MCP tools can set it through MCP `_meta` (which already passes through `harnx-mcp-bridge` unchanged).
- G2: One shared Rust function computes the key for a call from the tool's rule and the call's parsed arguments. No renderer evaluates rules itself.
- G3: The key is available to renderers both live and when a session is reloaded from history, and live and reload produce the same runs for settled calls (single documented exception: live Web across a refused-before-start call, see Examples).
- G4: TUI folds runs of consecutive same-key calls into one row.
- G5: Web UI folds runs, including runs that span several assistant messages.
- G6: harnx-serve exposes the key additively and the grouping rule is documented in `crates/harnx-serve/docs/clients.md` so external clients (Slack workflow-bot) can implement the same folding (e.g. by editing one Slack message per run with `chat.update`).
- G7: v1 rules are declared on: `session_wait` (key args `session_id`, `prompt_id`), `session_load` (`session_id`), `bash_wait` (`execution_id`), `bash_status` (`execution_id`), `bash_read_exec_log` (`execution_id`, `stream`), plus `harnx_agent_session_history_read` with empty `key_args`.

Grouping rule (identical for every renderer; visible text splits a run):
1. Bind every row that belongs to a tool call (its result, failure, link rows, sub-agent session/progress rows, child notes) to that call by tool-call ID, never by adjacency. Owned rows never open, join or close runs, wherever they appear in the observed order. Exception: a result-like row whose call has no call row in the view is treated as an unkeyed call at its position and closes the run (defensive; the TUI shows refused calls as call rows, and serve's live stream drops such orphan results).
2. Walk the remaining (unowned) rows in transcript order. A run is a maximal sequence of tool calls with the same non-empty `coalesce_key`.
3. Reasoning/thinking rows don't close a run.
4. Any other unowned visible row closes the run: assistant text, user messages, runtime notes, and tool calls with a different or missing key.
5. Calls in the same parallel round with the same key are consecutive and join the same run.
6. A run of length 1 renders exactly as today.
7. Collapsed display of a run of N > 1: the latest member's own row renders where it normally would, with its summary and status (spinner/timer for a running call) plus a count marker `×N`; its owned rows render as usual (e.g. its final `SubAgentSession` row or result summary). Earlier members and their owned rows render nothing in place and are reachable by expanding (Web) or via the detail view (TUI).

Examples:
- wait, wait, wait (same session/prompt) -> one row `... wait a3661ff4 ×3`.
- wait, assistant "Still waiting...", wait -> two plain rows.
- wait, runtime note, wait -> two plain rows.
- wait on child A, wait on child B, wait on child A -> three separate rows.
- wait, thinking, wait -> one row `×2`.
- Parallel round `A(key x), B(key y)` whose result A arrives after B starts, followed by `C(key y)` -> B and C fold (`×2`), A stays separate; same in live and reload.
- wait(x), a call refused before start, wait(x) -> two plain wait rows plus the refusal wherever the refusal is visible: TUI live and on reload, Web and external clients on reload. Known limitation: harnx-serve's live AG-UI stream drops results for never-started calls, so live Web folds the two waits (`×2`) until the next snapshot; documented in `clients.md`.
- `bash_status X`, `bash_wait X` -> two rows (different tools; cross-tool merging is not in v1).

Non-goals:
- No change to `ToolCall`, no `SessionLogEntry` change beyond one optional field on persisted tool output, and no merging or dropping of stored transcript items, AG-UI messages, or snapshot/history rows.
- No user configuration, plugin/hook registry, or per-tool display modes in v1.
- Rule support for YAML bash command templates, config script tools and OpenAPI `x-harnx-*` extensions is deferred.
- No CLI (stderr) folding (`cli_progress_line.rs` already handles in-place progress there).
- No change to the external Slack workflow-bot repository; this repo only documents the contract.
- Web archived-history pages don't render tool calls today, so nothing to fold there.
- Sessions recorded before this change have no persisted keys and won't fold on reload (live folding works for new calls).

### Decisions and Design
Visual: [Mockup of TUI and Web folded rows, plus fold-rule flow diagram (rev 2)](visual-4e35f32c69f6730a09896527656942bea4dda8d3b15e1582cdcd60d3696b4404.html)

Rule format (D1): `ToolSpec.meta["harnx:coalesce"] = {"key_args": ["session_id", "prompt_id"], "group": "optional-name"}`.
- `key_args`: list of top-level argument names. Empty list means "all consecutive calls of this tool fold together". Names starting with `__harnx_` and blank entries are rejected.
- `group` (optional): replaces the tool name in the key so different tools could share runs (blank/non-string rejected; `null` treated as absent). No v1 tool sets it.
- Invalid shapes are ignored with a `warn!` at registration (without echoing malformed values) and the tool doesn't coalesce; registration does not fail.

Key (D2): `harnx_core::tool::coalesce_key(rule: Option<&CoalesceRule>, tool_name: &str, args: &Value) -> Option<String>`.
- `args` is always the parsed argument object passed to `ToolEvent::Started`.
- Returns `None` when there's no rule or any listed argument is absent/null.
- Otherwise computes the first 16 bytes of SHA-256 (32 lowercase hex chars) over compact JSON `[group_or_tool_name, arg1, ...]` after `Value::sort_all_objects()`.

Key lifecycle (D2b):
- A call gets a key only if it reached `ToolEvent::Started`. The key is computed when emitting `Started` (`emit_tool_call_with_template`) and stored on that call's `ToolResult` / `ToolOutput`.
- Calls that started and then failed, errored, were blocked by middleware after start, or were stopped by the loop guard keep their key.
- Calls refused before `Started` (`screen_round_with_saved_denials` / loop guard -> `Blocked`), calls whose arguments failed to parse, interrupted outputs, and legacy sessions have no key, live or on reload, and are never re-keyed.
- Replay and history never recompute keys from current declarations; the persisted key on the call's result is the only source for settled calls.

Run folding (D3): `harnx_core::coalesce::fold_runs(&[RowClass]) -> Vec<Run>` with `RowClass::{ToolCall { call_id, key }, Owned { call_id }, Neutral, Break}`. Owned rows bind to their calls first and are excluded from boundary detection. Empty `""` keys are treated as unkeyed; duplicate call IDs become unkeyed boundaries.

Transport (D4):
- Live: `ToolEvent::Started.coalesce_key: Option<String>`.
- Durable: `ToolResult.coalesce_key` and `ToolOutput.coalesce_key` (`#[serde(default, skip_serializing_if = "Option::is_none")]`), copied via `From<ToolResult>` / `From<&ToolResult>` for `ToolOutput`.
- Replay (`nats_session.rs`): builds a per-round key map from `ToolResults` in the replay slice (pairing each result with the latest earlier `ToolCalls` entry holding its call ID) and sets `Started.coalesce_key` from that map.
- harnx-serve live: `CUSTOM tool_summary { tool_call_id, markdown?, coalesce_key? }`, emitted when either `markdown` or `coalesce_key` is present.
- harnx-serve history: `history_tool_coalesce: { <tool_call_id>: <key> }` in `session/get` and `session/history` JSON, and as SSE `CUSTOM history_tool_coalesce` after `MESSAGES_SNAPSHOT` -> `history_reasoning` (if enabled) -> `history_tool_coalesce` within the same output unit when `x-harnx-snapshot-features` includes `tool-coalesce`.
- ACP: `_meta["harnx:coalesce_key"]` on `tool_call` (live and `session/load` replay).

TUI design (D5): `app.transcript` stays unmodified; `ToolResultMarkdown`, new `ToolFailure`, `SubAgentSession`, and `MarkdownLink` carry `tool_call_id`. `TranscriptFold::compute` builds the fold; folded-away rows render zero-height and are non-navigable. The latest member's `ToolCall` row appends magenta ` ×N`. Focus/selection remap to the latest member when a run grows (including in the root detail view); detail view shows `── call i of N ──` per member with its own rows; delete/rewind target the latest member's `seq`.

Web design (D6): Folds at the React view layer via `ToolFoldContext` and `web/src/toolCoalescing.ts` without mutating `agent.messages`. Two key layers fenced by snapshot tool-result IDs (`historyResultIds`): calls with a result in the latest snapshot use only `history_tool_coalesce`; other calls use live `tool_summary.coalesce_key`. The `history_tool_coalesce` SSE companion stays outside the `history_reasoning` pairing buffer and is not forwarded to assistant-ui. `FoldableToolCallCard` renders `ToolCallCard` with an accessible `×N` pill, preserves group expansion across new calls, and moves earlier members' sub-agent notes into the expanded group.

## Tasks
- [x] T1: Coalescing rule, key function and run-fold helper (`completed`)
  - Implemented `CoalesceRule`, `COALESCE_META_KEY`, `parse_coalesce_rule`, `ToolSpec::with_coalesce`, `ToolDeclaration.coalesce`, `coalesce_key`, `fold_runs`, `tool_declaration_value` support, docs, and `.changeset/coalesce-consecutive-tool-calls.md`.
- [x] T2: Compute, emit and persist keys; annotate v1 tools (`completed`)
  - Added `coalesce_key` across `ToolEvent::Started`, `ToolResult`, `ToolOutput`, pending slots, compaction/replay/recovery paths, and annotated `session_wait`, `session_load`, `bash_wait`, `bash_status`, `bash_read_exec_log`, and `harnx_agent_session_history_read`.
  - Replay round-text reorder criterion was dropped after verification showed it changed `harnx dump session`, ACP `session/load`, and TUI session overlay ordering (documented in `nats_session.rs` and `clients.md`).
- [x] T3: TUI folding (`completed`)
  - Implemented `TranscriptFold`, `ToolFailure`, owner tracking (`ToolResultMarkdown`, `ToolFailure`, `SubAgentSession`, `MarkdownLink`), live child row relocation to the latest watcher, ` ×N` rendering, focus/detail refold, and 13 insta snapshots.
- [x] T4: harnx-serve and ACP wire contract (`completed`)
  - Implemented key-only `tool_summary`, `history_tool_coalesce` in `session/get` and `session/history`, `tool-coalesce` SSE companion framing and remote follow, ACP `_meta["harnx:coalesce_key"]`, and client/history/control-plane/web docs.
- [x] T5: Web folding (`completed`)
  - Implemented `toolCoalescing.ts`, `ToolFoldContext.ts`, `FoldableToolCallCard.tsx`, snapshot result-ID fencing in `ChatProvider.tsx`, `subAgentNotes.ts` later-watcher updates, unit specs, and Playwright e2e spec.

## Decisions and learnings
- **Replay order decision:** `render_tool_calls_entry` in `crates/harnx-runtime/src/nats_session.rs` continues emitting `ToolEvent::Started` before round text because reordering broke 7 existing tests across `harnx dump session`, ACP `session/load`, and the TUI session overlay. TUI history (`lifecycle.rs`) and `harnx-serve` (`history_projection.rs`) read the log directly, so v1 folding parity is unaffected; `crates/harnx-serve/docs/clients.md` documents the ACP `session/load` ordering caveat.
- **Journal recovery limitation:** Replied invocations recovered solely from the tool-server journal (`wind_up.rs::tool_output_from_reply`, journaled deadline/orphan recovery) stay unkeyed rather than changing `RecordedInvocation` or recomputing from declarations, while checkpointed completions (`CallRecovery::Completed`) preserve their persisted key via `public_output`. Documented in `docs/development/tool-servers.md`.
- **Key conversion & preservation:** Added `From<ToolResult>` and `From<&ToolResult>` for `ToolOutput` in `crates/harnx-core/src/session.rs` so copy, compaction relog, budget degradation, and recovery paths preserve `coalesce_key` without field-by-field duplication (aligning with `BP-008` in `docs/development/quality.md`).
- **Live child row & sub-agent note ownership:** Both TUI (`subagent_rows.rs::update_invocation`) and Web (`subAgentNotes.ts::applyProgress`) relocate/rebind active child status rows to the latest watching call (without moving back to an earlier call on late progress), matching history rebuild layout (`[call ×N, reply, child row]`). Launcher calls (`session_send` / timed-out `session_prompt`) followed by waits fold identically in runs, while reload preserves the launcher's own `SubAgentSession` row.
- **Key normalization parity:** Rule validation rejects blank `key_args` entries and blank/non-string `group` (`null` allowed) without echoing server values in warnings; runtime `fold_runs` and Web `toolCoalescing.ts` treat only empty `""` keys as unkeyed and compare keys exact and untrimmed.
- **Reused call ID key clearing (PR #3524 feedback):** Updated `StartedCoalesceKeys::record(call_id, Option<String>)` in `crates/harnx-engine/src/tool.rs` and `emit_tool_call_with_template` in `crates/harnx-runtime/src/tool.rs` to clear stale entries when an unkeyed call reuses an earlier call ID.
- **Verification:** Reviewed across 4 review cycles and PR feedback follow-up; workspace `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings`, `cargo xtask quality` (0 added), `check_changesets.py`, `cargo nextest` (`harnx-engine` + `harnx-runtime`: 4,419 passed, 2 skipped), and Web `tsc -b`, Vitest (785 passed), `oxlint` (0 errors), `pnpm build`, and Playwright e2e (78/78) all passed.
