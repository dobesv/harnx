# Title regeneration triggers Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the time-based mid-loop title trigger with event triggers: the first title after 1,000 conversation tokens, every final reply, after compaction, and on `title_update_threshold` growth.

**Architecture:** The trigger decisions live on `Session` (`harnx-core`) as two pure predicates, one for tool rounds and one for turn end. `Config` (`harnx-runtime`) claims the `titling` flag through those predicates. A compaction sets an in-memory `title_refresh_pending` flag and then tries a claim, so a compaction that lands while a title is being generated gets picked up at the next tool round or turn end.

**Tech Stack:** Rust, Tokio, cargo nextest.

**Spec:** `docs/superpowers/specs/2026-12-11-title-regeneration-triggers-design.md`

## Global Constraints

- `title_update_threshold: 0` disables every trigger.
- A manual title (`title_last_updated_tokens == usize::MAX`) disables every trigger.
- Only one generation runs per session at a time (`titling`).
- First-title minimum: `FIRST_TITLE_MIN_TOKENS: usize = 1_000`, counted on `session.messages` only, excluding the system prompt and tool definitions.
- `title_update_interval_secs` is removed from `ConfigData`. Old configs must still load; `harnx validate` reports it as an unknown key through the existing `unknown_keys` check.
- No issue numbers in code comments. Use Conventional Commits and add a changeset.

## Review Focus

- A waiting agent (title set, tiny growth, no pending flag) must not claim after a tool round. Covered by Task 1 and Task 2 tests.
- A manual title must survive a final reply and a compaction. Covered by Task 1 tests.
- A compaction while `titling` is true must not be lost: the pending flag stays set until a later claim. Covered by Task 2 tests.
- A session that ends its first turn under 1,000 tokens still gets a title at turn end. Covered by a Task 1 test.
- A config that still contains `title_update_interval_secs` loads without error. Covered by a Task 3 test.

---

### Task 1: Session trigger predicates

**Files:**
- Modify: `crates/harnx-core/src/session.rs`: the `title_last_updated_at` field (~533), `need_generate_title` (~782), the `title_last_updated_at` accessors and `mid_loop_title_interval_elapsed` (~824-851), and tests (~1535, ~1606).

**Interfaces:**
- Produces:
  - `pub const FIRST_TITLE_MIN_TOKENS: usize = 1_000;`
  - `#[serde(skip)] pub title_refresh_pending: bool`, which replaces `title_last_updated_at`.
  - `pub fn set_title_refresh_pending(&mut self, v: bool)` and `pub fn title_refresh_pending(&self) -> bool`.
  - `pub fn need_title_after_tool_round(&self, threshold: usize) -> bool`
  - `pub fn need_title_at_turn_end(&self, threshold: usize) -> bool`
  - Remove `need_generate_title`, `title_last_updated_at`, `set_title_last_updated_at` and `mid_loop_title_interval_elapsed`.

Both predicates return false when `titling`, when `threshold == 0`, when frozen (`title_last_updated_tokens == usize::MAX`), or when `tokens == 0`.

- `need_title_after_tool_round` returns true when any of these holds:
  - `title_refresh_pending`;
  - there is no title and `self.model().total_tokens(&self.messages) >= FIRST_TITLE_MIN_TOKENS` (compute this only while there is no title);
  - a title exists and `tokens - title_last_updated_tokens >= threshold`, using saturating subtraction.
- `need_title_at_turn_end` returns true whenever the shared guards pass.

- [ ] **Step 1: Write failing tests** `title_after_tool_round_triggers` and `title_at_turn_end_triggers`:
  - Untitled with fewer than 1,000 message tokens returns false after a tool round. Build messages with a user text of about 200 characters.
  - Untitled at 1,000 or more message tokens returns true. Use a user text of about 8,000 characters.
  - Titled, `tokens = 10_100`, `last = 10_000`, threshold 50,000 returns false: the waiting-agent case.
  - Titled with growth of at least the threshold returns true.
  - Titled with tiny growth and `title_refresh_pending = true` returns true.
  - Frozen (`usize::MAX`) with pending set returns false for both predicates.
  - `titling` returns false for both. Threshold 0 returns false for both.
  - Turn end: titled with tiny growth returns true; untitled at 200 tokens returns true; `tokens == 0` returns false.
- [ ] **Step 2:** Run `cargo nextest run -p harnx-core title_` and expect a compile failure or test failures.
- [ ] **Step 3:** Implement the predicates and the field. Delete the old functions and the `mid_loop_title_interval_elapsed_gates_on_time` and `need_generate_title_uses_titling_threshold_and_token_delta` tests, and carry over their still-valid cases.
- [ ] **Step 4:** Run `cargo nextest run -p harnx-core title_` and expect it to pass.
- [ ] **Step 5:** Commit: `refactor(core): event-based session title predicates`.

### Task 2: Runtime claims and compaction trigger

**Files:**
- Modify: `crates/harnx-runtime/src/config/session_ops_title.rs`: `maybe_generate_title`, `claim_titling`, `claim_titling_mid_loop` and its tests (~657-765), and the module doc comment.
- Modify: `crates/harnx-runtime/src/config/session_ops_compaction.rs`: `apply_compaction_summary` (~455) and `compact_session_with` (~326-360).

**Interfaces:**
- Consumes: the Task 1 predicates and `set_title_refresh_pending`.
- Produces:
  - `Config::maybe_generate_title(config)`: turn end, using `need_title_at_turn_end`.
  - `Config::maybe_generate_title_mid_loop(config)`: unchanged signature, using `need_title_after_tool_round`.
  - Both claim functions call `set_title_refresh_pending(false)` when they set `titling`.
  - `apply_compaction_summary` calls `set_title_refresh_pending(true)` after `appended.apply(session)`.
  - After `apply_compaction_summary` returns true, `compact_session_with` calls `Self::maybe_generate_title_mid_loop(config.clone())`.

- [ ] **Step 1: Write failing tests** in `session_ops_title.rs`, replacing `claim_titling_mid_loop_gates`:
  - `claim_after_tool_round_skips_waiting_agent`: titled, growth of 10 with threshold 50,000, so no claim.
  - `claim_after_tool_round_on_pending_clears_flag`: pending, so it claims, `titling` becomes true and pending becomes false.
  - `claim_after_tool_round_keeps_pending_while_titling`: `titling` is true and pending is set, so no claim and pending stays true.
  - `claim_at_turn_end_retitles_titled_session`: titled with tiny growth, so it claims.
  - `claim_at_turn_end_respects_manual_title`: frozen, so no claim.
- [ ] **Step 2:** Run `cargo nextest run -p harnx-runtime session_ops_title` and expect it to fail.
- [ ] **Step 3:** Implement the claims. `claim_titling_mid_loop` becomes a write lock, then the predicate, then setting the flags. Wire up the compaction calls and update the doc comments: no time trigger, the four triggers listed.
- [ ] **Step 4:** Run `cargo nextest run -p harnx-runtime session_ops_title session_ops_compaction` and expect it to pass.
- [ ] **Step 5:** Commit: `fix(runtime): regenerate titles on events instead of a timer`.

### Task 3: Config, docs and changeset

**Files:**
- Modify: `crates/harnx-core/src/config_data.rs`: remove `title_update_interval_secs` (~311-314, ~388) and update the `title_update_threshold` doc comment.
- Modify: `docs/configuration/behavior.md` (~201-240) and `example_config/config.yaml` (~16-25).
- Create: `.changeset/title-event-triggers.md`, matching the existing changeset format.
- Test: `crates/harnx-core/src/config_data.rs` tests.

- [ ] **Step 1: Write failing test** `legacy_title_update_interval_secs_still_loads`: YAML `title_update_interval_secs: 30\ntitle_update_threshold: 25000` parses, and the threshold is 25,000.
- [ ] **Step 2:** Remove the field. Run `cargo nextest run -p harnx-core config_data` and expect it to pass. Run `cargo build --workspace` and fix any leftover references.
- [ ] **Step 3:** Docs: describe the four triggers and the 1,000-token first title, remove the interval setting, and state that a running loop updates its title only on threshold growth or after compaction.
- [ ] **Step 4:** Changeset: a patch for `harnx`. Behavior: titles no longer regenerate on a timer, and `title_update_interval_secs` is removed and reported by `harnx validate`.
- [ ] **Step 5:** Commit: `docs: describe event-based title triggers`.

### Task 4: Verify

- [ ] Run the full pipeline in `docs/development/verification.md`: build, fmt, clippy, affected nextest packages (including `harnx-tui`'s `nats_title_responsiveness_tests`), the quality gate and the changeset check.

## Decisions and learnings

Written from the conversation (including the research on other harnesses), the branch diff, the verification runs and the independent review.

### Decisions

- **Remove the time trigger instead of damping it.** Two damped versions were considered first: a timer gated by minimum growth, and a timer with backoff when the title comes back unchanged. The developer questioned whether time made sense at all, and research on eleven other harnesses found none that retitle on a timer, on token growth or after tool rounds. The developer chose event triggers.
- **Keep tool output in the title input and wait for 1,000 conversation tokens before the first title.** The alternatives were first-message-only titles (Codex, Crush, OpenCode), re-titling after tool rounds until the title stops changing, and letting the agent set its own title through a tool. The developer rejected first-message-only titles because their prompts are often a bare GitHub or Jira URL, which gives a useless title. The 1,000-token threshold was the developer's proposal.
- **Retitle at every final reply, after compaction and on `title_update_threshold` growth.** The four triggers were the developer's design. The agent added that compaction should reset the growth baseline, because a session that compacts before growing a full threshold past its last title would otherwise never be retitled.
- **A compaction during an in-flight title leaves a pending flag.** The agent chose an in-memory `title_refresh_pending` flag, consumed by the next claim, over spawning a second generation, because single-flight titling would drop the compaction trigger.
- **Remove `title_update_interval_secs` outright, with no deprecation path.** Decided by the agent, in line with the developer's preference for clean layouts. Old configs still load because `ConfigData` ignores unknown keys, and `harnx validate` already reports them. The developer's own config was updated to drop the key.
- **The 1,000-token threshold is a constant, and `title_update_threshold` keeps its 50,000 default.** Decided by the agent. The developer had mentioned 100,000 in passing but didn't keep it in the final design.
- **Departure from the plan: no accessors for `title_refresh_pending`.** The plan specified a getter and a setter. The rustqual gate flagged them as trivial accessors on a public field (BP-003), so the code uses the field directly. Decided by the agent.

### Learnings

- `Session::tokens` is the provider-counted context once the first response arrives, so it includes the system prompt and tool definitions (often 20K+ tokens). A "small amount of conversation" threshold has to be measured on `session.messages`; checked against `tokens`, it would pass at once.
- The timer in practice: with `title_update_interval_secs: 30`, every sub-agent wait round that ends 30 s after the last title starts a title request with up to ~8,000 characters of transcript, almost always for an unchanged title.
- Every live compaction (automatic, the `/compact` command, the NATS worker and the agent's compact tool) goes through `apply_compaction_summary`, so a single hook there covers them all.
- The Gemini independent review (`gemini-4-hydrogen`) of the code files found no issues. It skips Markdown and test files.
