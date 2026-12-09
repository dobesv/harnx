# Session history: search earlier tool results and index compaction sources

**Summary:** Add body view (plain text, grep+context, line paging) to `harnx_agent_session_history_read` `call_id` mode; add `call_id`/`bytes` to compaction transcript tool results and a "sources worth reloading" section in compaction prompts.

## Summary
`harnx_agent_session_history_read` can already return one earlier call or result by `call_id` (#3097/#3138) and navigate it structurally (#3186). An agent still can't search inside a large earlier result, or read lines N–M of it, without several round-trips through the YAML rendering. Compaction summaries also can't point back at the results the session relied on, because the summarizer's transcript has no call ids. This plan adds a plain-text **body view** with `grep`/`context`/line paging to the reader (part 1). It then exposes call ids and sizes to the summarizer and asks it to keep a short, bounded index of sources worth reloading (part 2). Both parts work for every agent, with or without script mode, and store nothing new.

This plan also reduces how much a single history read can put into the context. Previously a read could return 128–300 KiB (more after JSON wrapping), and post-compaction notes pointed agents at whole earlier results. Agents then reloaded the same large blob right after compaction and compacted again soon after. Phase 0 makes every history read fit its byte budget as actually returned, lowers the default budget, shrinks reads that would eat the room left before the next compaction, and changes the post-compaction notes to suggest searching a result rather than loading it whole. Loop-breaking guards (counting history reads toward the no-progress stop, refusing rapid compactions) stay in #3317.

## Issue
https://github.com/dobesv/harnx/issues/3140. Related: #3097 (closed by #3138), #3186, #3189, open #3095, #3126, #3127, #3128.

## Context

### Goals and Non-Goals
Goals:
- **R1 Body text.** With `call_id` and `view: "body"`, the reader returns the text the tool returned (definition in D3), not the YAML log wrapper. Line numbers refer to this text.
- **R2 Grep with context.** `grep` (regex) plus optional `context` returns matching lines with 1-indexed body line numbers and surrounding lines, held to `max_output_bytes`.
- **R3 Line paging.** `offset`/`limit` select a range of body lines, as `fs_read` and `attachments_attachment_read` do.
- **R4 Long lines.** A single very long line (e.g. minified JSON) stays usable: grep rows show a character window around the match, and whole-body reads continue by byte position.
- **R5 Pointers mention grep.** The #3097 repeat-guard pointer and the earlier-results footer tell the agent how to grep a result's body, where a call id is available.
- **R6 Summarizer handles.** Typed `<tool_result>` elements (full and stub) in the compaction transcript carry the call id when one exists and the result's body size in bytes.
- **R7 Sources index in summaries.** The default compaction prompt and every shipped compaction agent prompt ask for a bounded "sources worth reloading" section: what each source is (URL/path, revision when known), what it established, and its call id; entries carried from an earlier summary are merged or pruned.
- **R8 Whole-response budget.** Every `harnx_agent_session_history_read` path (sequential, `jaq`, `entry_index`/`byte_offset` continuation, navigation, body view; plain and script mode) returns a serialized provider response no larger than the effective byte budget.
- **R9 Smaller default.** The history tool's default `max_output_bytes` drops from 128 KiB to 32 KiB; callers can still request up to 300 KiB.
- **R10 Headroom clamp.** A read is shrunk so it uses at most a fixed share of the room left before the session's compaction threshold, and the response says when and why it was shrunk.
- **R11 Search-first nudges.** The post-compaction recovery note, the earlier-results list and the repeat-guard pointer suggest searching a result (`view: "body"` + `grep`) before loading it whole.

Non-goals:
- Loop-breaking from #3317: counting history reads toward the repeat guard's no-progress stop, detecting or refusing rapid compactions, agent-initiated compaction.
- Changing budgets of `<agent>_session_load` tools or other tools (only the history tool's own defaults change).
- Grep across many results without `call_id`, grouped by call.
- Runtime validation of call ids written in summaries; model-written per-result digests.
- Moving bodies into attachments (#3128) or exposing the log as script-VM files.
- Any change to output of existing (non-body) reads or to `<agent>_session_load` tool schemas.
- Adding `context`/numbering to `attachments_attachment_read` or changing `fs_grep`/`fs_read`.

### Decisions and Design

**D1 Explicit `view: "body"`.** `view` switches modes and `offset` changes meaning under `view=outline`, so under `view=body`, `offset`/`limit` mean body lines. Body mode is never implied: `grep` or `context` without `view=body` is an error, so `{index_min, limit:2, call_id}` keeps meaning "two events, YAML".

**D2 Parameters and validation.**
- New on the history tool only: `grep` (regex string), `context` (integer 0–100, default 0), and `"body"` in the `view` enum. Under `view=body`: `offset` (body line >= 1, default 1), `limit` (lines, 1–100,000 enforced in body parsing while the shared JSON schema keeps `maximum: 500` for non-body reads), `byte_offset` (body byte position), `byte_limit` (bytes), and `open_round` (carried positional pairing context across capped scans, verified against the logged entry at its index and replayed forward to `index_min - 1`).
- Shared `session_read::read_properties()`, `ReadOptions` and `read_object_schema()` stay unchanged.
- Body view is dispatched before navigation and legacy continuation validation. It requires `call_id`. `index_min`/`index_max` are allowed. Rejected with an error naming the conflicting field: `jaq`, `select`, `content_pointer`, `section`, `language`, `max_depth`, `entry_index`, `text_regex`, `types`, `tool_name`, `head_lines`, `tail_lines`. Line selectors (`offset`, `limit`, `grep`, `context`) and byte selectors (`byte_offset`, `byte_limit`) are mutually exclusive.

**D3 Body definition and lookup.**
- Lookup: scan the normal window (forward from `index_min`, or from the log start). The first `ToolResults` entry in scan order containing a result matching `call_id` (or positional round pairing for id-less legacy results) wins.
- Not found: capped window returns `status: "scanning"` with continuation args (`index_min: scanned_through + 1`, plus `open_round` if a legacy round is open). Uncapped window errors.
- Body text (`tool_result_body(&ToolOutput) -> String`, shared by reader and compaction):
  1. Walk `output.content` array keeping items whose audience is absent or includes `"assistant"`; text items contribute text, other kept items contribute a one-line marker. If at least one text item was kept, join with `\n`.
  2. Otherwise, pretty-printed `structuredContent`.
  3. Otherwise, string `output`, or pretty-printed JSON of `output` when not an MCP envelope (non-array `content` is treated as non-envelope JSON, omitting `_meta`).
  4. Otherwise, markers from step 1.
- Base64 `data:` URLs are stripped with size markers. `user_surfaces`, `_meta` and `markdown` are excluded.

**D4 Output shape.**
- Plain text in `content[0].text` with header (call id, tool name, entry index, total lines, total bytes, range shown), rows, and continuation JSON note when paged/truncated.
- In script mode (`origin.structured_result`), `structuredContent` carries `{status: "found", call_id, tool, entry_index, total_lines, total_bytes, ...}` or `{status: "scanning", ...}`.
- Budget: the entire serialized provider response (including `structuredContent` and JSON escaping) must fit `max_output_bytes`.

**D5 Paging and continuation.**
Every `next` is a complete argument object that can be submitted unchanged.
- *Line mode*: `n: text` rows, budget cuts at a line boundary; if the first requested line doesn't fit, switches to `byte_offset`.
- *Byte mode*: raw text slice `[byte_offset, byte_offset+byte_limit)` on UTF-8 boundaries, mirroring `BytePage::new`.
- *Grep mode*: `n: text` for matches, `n- text` for context, `--` between non-adjacent blocks; overlapping/adjacent ranges merge. Long lines clip to 500 chars with elision markers. Always emits at least one match row; never skips or repeats a match, and sets `context_truncated` when the cut begins after leading context.

**D6 Implementation locality.** Implemented locally in `harnx-runtime` (`session_history/body.rs` and submodules); `harnx-fs-tools` stays untouched.

**D7 Pointer/footer text.** `read_arguments` JSON stays unchanged. Where a call id exists, pointers and earlier-results rows present the search form (`view: "body"`, `grep`) first and bounded log read second. Footer stays within 6 KiB and 40 items.

**D8 Compaction handles.** Typed `<tool_result>` (full and stub) gets `bytes="N"` and `call_id="..."` (when matching `^[A-Za-z0-9_.:@-]{1,200}$` and non-synthetic). `<tool_call>` gets `call_id`. Generic tool-role `<tool_result>` gets no handles.

**D9 Sources section.** `DEFAULT_COMPACT_SYSTEM_PROMPT` and all 10 compaction prompt files ask for a bounded "Sources worth reloading" section (<= 15 entries, `call_id` copied from `<tool_result>` attributes or carried summary, optional entry index/`index_min` when obtained from an earlier summary or history read, merged/pruned, no invented ids, and text-mode continuation guidance).

**D10 Delivery.** Changesets added for `harnx`, `pantheon`, and `coding`.

**D11 Whole-response budget.** Budget checked against the final serialized provider output (`session_json_output` / `ToolProviderOutput`). Sequential/continuation pages refit from the unannotated page size until the annotated response fits.

**D12 Default budget and headroom clamp.** History tool default `max_output_bytes` is 32 KiB (`32_768`); shared `session_load` stays 128 KiB. Effective budget is `min(requested or default, max(4 KiB, 25% * headroom_bytes))`, matching `count.session_model == model.id()` in usage counts. Stays a per-read heuristic (no cross-call ledger). Errors when clamped advise narrowing the read.

**D13 Recovery note.** `compaction_summary::append_recovery_note` advises summary-first, search-not-reload. `display_summary` strips both the current and legacy note endings.

## Tasks and Statuses

- **T0 (completed):** Whole-response budget, 32 KiB default, headroom clamp (`session_history/budget.rs`, `read.rs`, `navigation.rs`, `provider.rs`).
- **T1 (closed):** `view: "body"` in `harnx_agent_session_history_read` (`session_history/body.rs` and submodules, `provider.rs`, `navigation.rs`).
- **T2 (completed):** Search-first pointer, earlier-results list, and recovery note (`loop_guard/result_repeat.rs`, `config/session/earlier_results.rs`, `compaction_summary.rs`).
- **T3 (completed):** `call_id` and `bytes` handles in compaction transcript (`config/compaction/transcript.rs`).
- **T4 (completed):** "Sources worth reloading" in compaction prompts (`config/compaction.rs`, 10 agent prompt files, `docs/agents/prompts.md`).

## Decisions and learnings

- **Budget & clamped refit:** `HistoryRead::fit` shrinks from the unannotated page size because `HistoryBudget::annotate` adds a ~72 B `budget` object that the shared reader does not account for. Continuations preserve the caller's original `supplied` `max_output_bytes`, not the clamped value. Headroom count lookup filters `count.session_model == model.id()` to match `Session::update_tokens`.
- **Strict-mode null handling & provider binding:** `HistoryRead::parse` drops `null` arguments before dispatching so body-only schema fields sent as `null` do not trigger `deny_unknown_fields` in `ReadOptions`. `SessionHistoryProvider::bind_active_session` takes one config read guard for headroom clamp, `agent_instructions`, and active log target (`ActiveLog`).
- **Legacy positional pairing & replay parity:** `body.rs::Lookup` shares `config/session/replay/ordering.rs` (`Ordering` + `classify`), resets open rounds on `Action::Clear`, and sets `ignore_system` from `!session.agent_instructions.is_empty()`. Capped scans carry pending open rounds only when paired by position with a calls entry before the window, and `RoundCheck` replays `Ordering` page-by-page via `replay_round` from the calls entry through `index_min - 1` to reject closed rounds.
- **Regex safety, blocking execution & grep fitting:** Body extraction, grep, and fitting run inside `spawn_blocking`. Body grep uses `fancy_regex::RegexBuilder` with a 100k backtrack limit, 2 MiB size/DFA limits, and a deadline checked after each regex call and per row while building rows (`search_by`). `Found::largest` probes the final step starts and binary-searches the remainder while checking actual serialized output size.
- **Navigation error handling:** `harnx-structure` `OUTLINE_ENTRY_TOO_LARGE` routes through `context.too_small` so headroom-clamped reads receive narrowing advice.
- **Test grouping:** `.config/nextest.toml` places `bash_script_mode::(attachments|session_tools)::` in the broker-e2e groups for both default and ci profiles.
- **Documentation & PR review follow-up:** `docs/script-tools.md`, `docs/development/runtime.md`, `docs/development/sessions.md`, `docs/configuration/behavior.md`, and `docs/agents/prompts.md` were updated; CodeRabbit findings on `d2a7e5403` resolved.
