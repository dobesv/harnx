# Let agents compact their own context, with a soft threshold and resumption notes

**Summary:** Soft compaction threshold, context-size runtime notes, agent-invoked compaction tool with resumption notes, and shared Pantheon rubric prompt section.

**Issue:** https://github.com/dobesv/harnx/issues/3317

## Overview

Agents could not see how full their context was or choose when to compact. Threshold compaction fired wherever an agent happened to be, and a separate compaction agent decided what to keep.

This plan adds an agent-driven path alongside threshold compaction:
1. A per-agent soft threshold (`compact_notice_tokens`).
2. `[Runtime note]` messages telling the agent when request context crosses multiples of that threshold.
3. A built-in tool, `harnx_agent_session_compact`, that compacts with the agent's own resumption notes (`notes` or `summarize` mode).
4. A shared Pantheon rubric on when to compact and how to write notes, enabled for `iris` and `hephaestus` with a raised hard threshold (`compress_threshold: 600000`).

Threshold compaction is unchanged and remains the backstop.

## Goals and Non-Goals

### Goals
- **G1:** Per-agent setting `compact_notice_tokens` (agent config and front matter only). Unset or `0` leaves notes off.
- **G2:** Context-size runtime notes each time request context crosses a new multiple of `compact_notice_tokens` (`180K`, `360K`, `540K` for `180000`), with firmer wording from the second multiple onward.
- **G3:** Tool `harnx_agent_session_compact` with `notes` (required string) and `mode` (nullable enum `notes` | `summarize`, default `notes`).
  - `notes` mode: no compaction-agent request; the agent's notes remain in the kept compact tool call and the summary becomes a pointer to that call.
  - `summarize` mode: runs the compaction agent over everything before the compact round; the agent's `notes` follow verbatim in the kept compact call.
- **G4:** Compaction runs where preflight compaction runs today: once per tool round, after round results are persisted, before the next model request.
- **G5:** The tool rejects calls that would not help (no session, empty/oversized notes, under 50% threshold, under 20% reclaimable, shared tool round, missing `harnx_agent_session_history_read`, already compacting, or tool not selected in `use_tools`).
- **G6:** Shared Pantheon rubric section on when to compact and how to write notes; enabled for `iris` and `hephaestus`.
- **G7:** After an agent compaction, the request ends with the agent's own notes plus a tool result stating the request above was already read and to continue from the notes.

### Non-Goals
- Threshold compaction, its compaction agent, and its prompt replay stay unchanged (follow-up filed as #3324).
- No global, env, or session-level override for `compact_notice_tokens`; gate ratios and the 32,000-character notes cap are fixed.
- No separate storage carrying notes through a later threshold compaction.
- No modes beyond `notes` and `summarize`.
- `ResultRepeatGuard` / `harnx_agent_session_history_read` loop-guard gap is separate (follow-up filed as #3323).
- No Pantheon agents other than `iris` and `hephaestus` change.

## Architecture and Design

- **D1 — One compaction pipeline:** Parameterized `Config::compact_session_with` via `SummarySource` (`Summarizer { trailer }` vs `Fixed(String)`) and `protected_from: Option<usize>`, wrapped by `CompactionFlight` and `compact_on_agent_request`.
- **D2/D3 — Where notes live & post-compaction request shape:** Notes stay in the kept compact `ToolCalls` message rather than copying into `compaction_summary`. Request order: system → summary/pointer → user prompts kept by `KeepPlan` (when retained) → compact `ToolCalls` (notes) → compact tool result.
- **D4 — Trusted round-local handoff:** `SessionCompactProvider` sets a `#[serde(skip)]` `AgentCompactRequest { mode, tool_call_id }` on `ToolProviderOutput`. Engine copies it to `ToolResult` only on non-error matching calls (`normalize_outer_result` clears on error/block). `advance_tool_round` requires `call.name == session_compact_tool::TOOL_NAME` and selects it for single-call rounds onto `Input::agent_compaction`, which `preflight` `take()`s once. Cancelled rounds or restarts cannot leak a compaction into later turns. `Session::executing_tool_round` (`#[serde(skip)]`) fences live rounds via an RAII guard.
- **D5 — Gate rules:** Rejects when no session, `notes` empty/whitespace or > 32,000 chars, request tokens < 50% of soft threshold (or effective hard threshold when soft is unset), `KeepPlan` would drop nothing or < 20% of current tokens (`freed_tokens` measures request-shaped `patch_messages_quietly` + `Model::messages_tokens_with_images` before/after drop, preserving message tail status and non-vision image stripping, plus old summary savings minus replacement summary clamped to zero in `notes` mode), sibling calls share the round, middleware mutates `notes` or effective `mode`, `harnx_agent_session_compact` or `harnx_agent_session_history_read` isn't enabled, or compaction is already running.
- **D6/D6a — Result wording & durability:** Success result states compaction is scheduled (accurate even if preflight compaction later fails). Pointer text names `tool_call_id` and instructs reading it via `harnx_agent_session_history_read` if missing after partial `CompactionLog` failure.
- **D7 — Context-size notes:** Deterministic `runtime-note-v1-context-size-<epoch>-<multiple>` id where `<epoch>` is `<compaction_count>.<soft_threshold>`; `compaction_count` (`#[serde(skip)]`) advances only when the `Compress` marker is durable (or no sink is attached). Runs in `prepare_round_input` after `session_timing::prepare_notice` (timing first, context-size last), skipping `.continue` and `.regenerate`. Shared `is_executable_user_prompt` classifier ensures `is_turn_prompt`, `activation_is_covered`, `handle_watcher_entry`, `CompactionScanState::note_user_content`, and worker replay skip runtime notes while treating lookalike user prompts normally; `activation_prompt_seq` uses `latest_prompt_seq`.
- **D8/D9 — Exposure & rollout:** Registered in `BUILTIN_TOOLS`, wired in `base_provider_stack`, denied in `is_bash_inner_tool_allowed` and excluded from `base_script_shapes`. Enabled on `iris` and `hephaestus` with `compact_notice_tokens: 180000`, `compress_threshold: 600000`, and `packages/pantheon/package.yaml` `harnx_min_version: "0.37.0"`.

## Tasks

- [x] **T1:** `compact_notice_tokens` agent setting — added to `AgentConfig`, `AgentFrontMatter`, `compaction_is_empty`, `config_check`, and docs; unit/IT tests and Argus verification passed.
- [x] **T2:** Parameterize compaction for agent-requested compaction — `AgentCompactMode`, `SummarySource`, `Config::compact_session_with`, `agent_notes_pointer`/`agent_notes_summary`, `compact_on_agent_request`; Argus verified PASS.
- [x] **T3:** `harnx_agent_session_compact` tool and preflight wiring — `SessionCompactProvider`, trusted `AgentCompactRequest` handoff, `ExecutingRoundGuard`, gates (D5), strict OpenAI schema test, reload and real NATS broker tests (including partial-failure recovery); Argus verified PASS.
- [x] **T4:** Context-size runtime notes — `context_size_note_id`, `is_executable_user_prompt`, `Session.compaction_count`, `config/context_size_notice.rs`, `compact_display` contract test, watcher/daemon/compaction prompt-classifier tests; Argus verified PASS.
- [x] **T5:** Pantheon rubric and rollout to `iris` and `hephaestus` — `packages/pantheon/agents/shared/self-compaction.md`, `iris.md`, `hephaestus.md`, `package.yaml` (`harnx_min_version: "0.37.0"`), rendering tests; Argus verified PASS.
- [x] **T6:** Changeset and full verification — `.changeset/agent-self-compaction.md`, rustqual remediation, Aristarchus review fixes and doc polish, full workspace verification green.
- [x] **T7:** File follow-up GitHub issues — filed and verified `#3322`, `#3323`, `#3324` on `dobesv/harnx`.

## Decisions and learnings

- **Opt-in & exposure:** `SessionCompactProvider` stays in `base_provider_stack`, while `check_tools_selected` verifies the round's resolved `Config::select_tools` includes `harnx_agent_session_compact` (after `locate_round`, so shared-round calls fail on the shared-round check first). `offers_compact_tool` in context-size notes requires both `harnx_agent_session_compact` and `harnx_agent_session_history_read`.
- **Compaction lifecycle & busy rejection:** `compact_on_agent_request` begins `CompactionFlight` first and looks up the round under the guard. Busy rejection (`CompactionFlight::begin` returning `None`) does not emit `SessionEvent::CompactingFailed`, because the TUI monitor maps `CompactingFailed` to idle while the other compaction is still running. Failures after `CompactingStarted` (such as a missing round) emit `CompactingFailed`.
- **Overflow recovery note cleanup:** `overflow::recover` clears `input.context_size_note` after rebase so the retry request does not carry a stale pre-compaction note; the durable log row stays in history and the next round re-measures in the new epoch.
- **Epoch & replay stability:** `Session.compaction_count` replaces summary-hashing because consecutive compactions can produce identical summaries, and advances only when `Compress` is durable (`AppendedCompaction.marker_durable` or no sink). Keying the note epoch as `<compaction_count>.<soft_threshold>` avoids stale dedup when `compact_notice_tokens` changes.
- **PR #3328 bot-review fixes (rounds 1–3):**
  - `select_agent_compaction` requires `call.name == session_compact_tool::TOOL_NAME`; `check_recorded_arguments` rejects calls whose `notes` or effective `mode` were rewritten by middleware before dispatch.
  - Tool schema lists `required: ["notes"]` with nullable `mode` (`openai_strict::strict_parameters` still makes strict providers treat `mode` as required+nullable).
  - `prepare_notice` skips `.continue`/`.regenerate`; removed unsupported billing/quality claims from firmer 2×+ wording; `activation_prompt_seq` uses `harnx_core::session_reconstruct::latest_prompt_seq`.
  - Extracted `session_compact_tool_worth.rs` for size/reclaim checks; shared `Model::messages_tokens_with_images` between `estimate_request_tokens` and `freed_tokens`; `freed_tokens` measures request-shaped `patch_messages_quietly` before/after drop (preserving tail status and non-vision image stripping) and charges the replacement summary in `notes` mode, clamped to `0`.
  - Aligned `session_compact_tool.rs` declaration and `docs/agents/tools.md` so only the compact call's own round is guaranteed retained (latest user prompt and recent turns follow the keep plan).
- **Quality & shared helpers:** Extracted `harnx_core::text::group_digits` (shared with `script_usage_figures.rs`) and `CollectingSink::compaction_lifecycle()` in `overflow_tests`; annotated `Config::compact_session_with` with `qual:allow(iosp)` matching `compact_session_preserving`.
- **Testing & sandbox gotchas:**
  - `Session::runtime` is `Arc<dyn Any>` wrapping `Arc<dyn SessionAppendSink>`; test helpers must wrap the trait object (`replayed_session` / `attach_memory_log`) or appends are silently dropped.
  - `SessionHistoryProvider::load_window` calls `Config::nats_jetstream` directly, so non-broker agent-loop tests use an unregistered dummy tool (`test_ordinary_tool`) for ordinary rounds; broker-backed compaction tests run against real `nats-server` 2.15.3 via `NATS_SERVER_BIN`.
- **Follow-up issues filed:**
  - `#3322`: `harnx validate` should check package `harnx_min_version` against the running harnx version.
  - `#3323`: `ResultRepeatGuard` should account for `harnx_agent_session_history_read`.
  - `#3324`: Threshold compaction replays the original prompt as if unanswered.
