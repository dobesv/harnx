# TUI: suggest matching sessions above the agent picker

> Show a "Resume session:" section of folder/branch-matching sessions above the agent picker, and highlight matching sessions in both pickers.

## Summary
When `harnx` starts without an active agent, the TUI shows the agent picker. Users who already have sessions for the folder or git branch they are in have to pick the agent, then find the session in the session picker. This change adds a "Resume session:" section above the agent list that lists sessions matching the current folder/branch, followed by an "Or pick an agent" header and the existing agent list. Selecting a resume row switches to that agent and session in one step. Rows whose session matches the current folder/branch are also visibly marked in this section and in the regular session picker.

## Issue
https://github.com/dobesv/harnx/issues/3286

## Context

### Goals and Non-Goals
Goals:
- **R1** When the agent picker opens with an empty query and one or more matching sessions exist for agents shown in the picker, render a non-selectable "Resume session:" header, the matching sessions (newest first, at most 5), a non-selectable "Or pick an agent" header, then the agent rows as today.
- **R2** With no matching sessions (or while loading, or if every listing fails), the agent picker renders and behaves exactly as today.
- **R3** Accepting a resume row activates the session's agent (on the right cluster) and the session itself, with the same end state as picking the agent and then picking that session in the session picker. Failures leave the user in a recoverable picker with an error, never in a half-switched state without UI.
- **R4** Matching rows are highlighted in the new resume section and in the existing `SessionPicker`, using the same match rule everywhere.
- **R5** The agent picker appears and accepts input immediately. Session listing never blocks first render or keyboard input.

Examples:
- In `/work/harnx` on branch `feat-x`, with a prior `coder` session whose recorded execution context has `working_directory=/work/harnx`, startup shows:
  ```
  Resume session:
    ◆ <id>  <title>  ·  harnx @ feat-x
  Or pick an agent
    coder
    reviewer
  ```
- A session on branch `main` in an unrelated repo does not appear (branch-only and repo-only matches are excluded).
- A session for an agent that is not in the picker list does not appear.
- Typing `rev` in the picker hides the resume section and filters agents as today.
- If the listing for one cluster times out, suggestions from other clusters still appear; if all fail, the picker shows agents only, with no error row.

Non-goals:
- Web UI changes; session-picker search (#2279); the two-panel picker redesign (#485).
- Recording execution context for sessions that never ran a bash/fs tool. Such sessions carry no context and won't match; this is accepted.
- New session metadata fields, a session index/cache, or reading transcripts.

### Repository Knowledge
Verified on branch `dobesv/tui-streamline-session-resumption` at `cbe8c020f`:
- Startup: `Tui::resolve_initial_modal` (`crates/harnx-tui/src/lifecycle.rs`) returns `ModalState::AgentPicker { agents, selected, query }` immediately when no agent is active, without listing sessions; it awaits `Tui::picker_sessions` only for the `SessionPicker` case. It is skipped under `cfg!(test)`.
- Agent list: `list_assistant_agents_for_display` (`crates/harnx-runtime/src/config/agent.rs`). Display names are bare for local agents (or default-cluster remote agents in cluster-client mode) and `name@cluster` otherwise. Listed sessions (`listed_session_to_meta`) carry the stored agent name without a cluster suffix, and `use_agent_by_name` resolves a bare name through the configured default route.
- Agent picker: state in `crates/harnx-tui/src/types.rs` (`ModalState::AgentPicker`, `filtered_agents`); render via `render_agent_picker` -> `render_list_modal` (`render.rs`); keys and accept in `input_modal.rs`. Picker entry points: startup (`resolve_initial_modal`), `check_picker_modal`, and `open_agent_picker` (used by `.agent` and by Esc back from the session picker).
- Session picker: state in `types.rs` (`ModalState::SessionPicker`); row 0 is "✦ New session", an optional error row shifts indices. Background load: `spawn_picker_sessions_refresh` (`history_work.rs`) -> `Tui::picker_sessions` -> `TuiEvent::PickerSessionsLoaded`, fenced by `(seq, picker_incarnation, PickerTarget)`.
- Session accept: `accept_session_picker` (`input_modal.rs`) runs `use_session`, updates `current_session_unread`, refreshes input chrome, retires pending work and calls `reconcile_transcript_after_command` against the agent/session captured before the switch.
- Row labels: `SessionMeta::picker_label()` (`crates/harnx-runtime/src/config/session_meta.rs`) produces `● id  title  ·  repo @ branch  +N repos`; `●` is the unread marker.
- Matching: `sort_sessions_for_picker_with_context` in `session_meta.rs` uses context match tiers: 0 = exact `working_directory` match (Local mode only) or same primary repo and same branch; 1 = same repo only; 2 = same branch only; 3 = none. `sort_sessions_for_picker` sorts by recency. Current context: `PickerQueryContext::observe_current(mode)` (runs git in `spawn_blocking`). Mode is `Remote` when `cfg.remote_agent.is_some()` (`lifecycle.rs`).
- Session context data: `SessionMeta.contexts`, decoded from the `dev.harnx.execution_context` extension (`session_ops_split.rs`, `harnx-core/src/execution_context.rs`), recorded only when bash/fs tools run (`docs/nats/tool-context.md`).
- Listing cost: `list_remote_sessions_with_abort(&cluster, …)` (`session_ops_split.rs`) takes one KV snapshot of all sessions for all agents on a cluster (no transcripts, 10s timeout). Touching `__local__` may start or wait on the managed local broker, which can take longer than the 10s listing timeout.

### Decisions and Design
All design choices are within issue scope:

**Match rule.** A session matches when its tier is 0 (exact working directory in Local mode, or same primary repo and same branch). Tiers 1 and 2 (repo-only, branch-only such as `main`) are excluded for resume suggestions. Expose the existing tier calculation and `session_matches_context` and use it for the resume filter and both highlights without changing sort order.

**Context reaches the session picker (T1).** The listing paths in `lifecycle.rs` that already observe `PickerQueryContext` return it alongside the sessions (`PickerSessions`). `ModalState::SessionPicker` stores `match_context`; `PickerSessionsLoaded` and `NewSessionReservationFailed` carry it; picker restoration after a failed reservation keeps it. Rendering calls the predicate with the stored context and never runs git.

**Cluster identity and mode (T2).** Candidates are joined by `(cluster, stored agent name)`, never by display string alone. For each picker agent, `Config::agent_route` resolves the same route `use_agent_by_name(display)` activates (cluster + canonical name); sessions are kept only if their `(cluster, agent name)` matches one of those routes, carrying the picker display name for rendering and activation. Match mode per candidate equals what the session picker would use after activating that agent.

**Listing.** One `list_remote_sessions_with_abort` snapshot per distinct cluster of the picker's agents, run concurrently. A failed or timed-out cluster contributes no candidates; others still show. Observe the current context once per mode per load. Filter to matching sessions, order by recency (`sort_sessions_for_picker`), cap at 5.

**Load entry points and lifetime.** Loads start on startup (`resolve_initial_modal`), `check_picker_modal`, and `open_agent_picker`. Other `AgentPicker` reconstructions carry the existing `resume` state forward. The background load is cancelled when the agent picker closes, a new load supersedes it, or the TUI exits. Results publish incrementally per cluster via fenced `TuiEvent` updates, merging, re-sorting, re-capping at 5, and preserving selection by identity (keeping a highlighted resume row even if it would be evicted by newer arrivals).

**Selection and query rules.**
- Resume rows show only while the query is empty. Typing any character hides the section and filters agents as today; clearing the query restores it.
- Selection is preserved by `(cluster, agent, session_id)` or `Agent(display)` across updates using a single row-mapping helper in `types.rs`.
- When results arrive: if the user hasn't interacted since opening and no resume row is highlighted yet, select the first resume row; otherwise preserve the highlighted item by identity.

**One-step activation.** Accepting a resume row captures pre-switch state, runs `use_agent_by_name(display)` (on failure, keeps the agent picker open with a fixed non-selectable error notice), then `use_session(id)` (on failure, opens the session picker with pre-switch origin and a persistent activation error that survives refresh), and on success runs the shared post-switch helper (`finish_picker_session_switch`).

**Highlight.** Prefix marker `◆` (`SESSION_MATCH_MARKER`, distinct from `●` unread marker) on matching rows in both the resume section and `SessionPicker`.

## Tasks
- [x] **T1: Public match predicate, session-picker context plumbing and highlight** (`completed`)
  - Exposed `session_matches_context` (and `pub(crate)` `session_match_tier`) in `crates/harnx-runtime/src/config/session_meta.rs` with unit tests.
  - Added `PickerSessions { sessions, error, match_context }` in `crates/harnx-tui/src/lifecycle.rs`, plumbed through `ModalState::SessionPicker`, `PickerSessionsLoaded`, `NewSessionReservationFailed`, and `NewSessionSelection`.
  - Rendered `SESSION_MATCH_MARKER = "◆"` in `crates/harnx-tui/src/render.rs` and added baseline agent-picker and session-picker match snapshots.
- [x] **T2: Resume section in the agent picker** (`completed`)
  - Added `Config::agent_route` / `AgentRoute` in `crates/harnx-runtime/src/config/agent_ops_split.rs`.
  - Added `crates/harnx-tui/src/resume_candidates.rs` for concurrent per-cluster listing, route matching, recency sort/cap, bounded timeout, and cancellation.
  - Updated `types.rs`, `render.rs`, `input_modal.rs`, `history_work.rs`, `lifecycle.rs`, `session_activity.rs`, tests, snapshots, `.changeset/tui-agent-picker-resume-section.md`, and docs.

## Decisions and learnings

### Design & Implementation Decisions
- **Match rule & shared API**: `harnx_runtime::config::session_matches_context(&SessionMeta, &PickerQueryContext) -> bool` returns `true` only for tier 0 (`session_match_tier == 0`: exact `working_directory` in Local mode, or same primary repo and branch). `session_match_tier` is `pub(crate)` and shared with `sort_sessions_for_picker_with_context`. `PickerQueryContext` derives `PartialEq`.
- **No git on render**: `Tui::sort_picker_sessions` (`lifecycle.rs`) is the single call site for `PickerQueryContext::observe_current` in the session picker. `PickerSessions::sorted` observes nothing, and `render.rs` uses stored `match_context`.
- **Cluster & route identity**: `Config::agent_route` reuses `use_agent_by_name` routing to resolve `(cluster, canonical_agent, mode)`, ensuring bare default-cluster agents and duplicate agent names across clusters map and activate accurately. Candidates are keyed by `(cluster, agent, session_id)`.
- **Incremental loading, bounded wait & exit cleanup**: `spawn_resume_load` runs concurrent per-cluster listings with sequence fencing and abort-signal cancellation. `ClusterTask::run` wraps each listing in `tokio::time::timeout(CLUSTER_LIST_TIMEOUT = 20s)` so waiting on managed-local readiness cannot hang indefinitely; timed-out or failed clusters log a warning and contribute no candidates. `ResumeLoad { abort, seq, tasks }` tracks spawned `JoinHandle`s, and `retire_resume_load` sets the abort flag and aborts tasks on picker close, supersession, `Tui::run` exit, and `Drop for Tui`.
- **Merge efficiency & eviction**: `merge_candidates` deduplicates via a `HashMap<AgentPickerItem, usize>` index (`AgentPickerItem` derives `Hash`, `ResumeCandidate::is` compares without cloning), replacing matching identities in place, sorting stably, and truncating to `RESUME_LIMIT` while keeping a highlighted row if it sorts past the cap.
- **Modal row windowing**: `render_list_modal` computes row capacity from the clamped modal height via `list_modal_row_capacity` (`modal_height - LIST_MODAL_CHROME_ROWS - header_rows`, clamped to `1..=LIST_MODAL_VISIBLE_ROWS`) and uses that same capacity in `list_modal_window_start` and the draw loop, keeping both the selected row and footer visible on short terminals.
- **Selection stability**: `ModalState::agent_picker_rows` and `agent_picker_index` skip headers; `resume.touched` tracks user interaction/acceptance. Once a resume row is highlighted (including via initial auto-select), later cluster arrivals preserve it by identity.
- **Activation & error handling**: `finish_picker_session_switch` shares post-switch state reconciliation between `accept_session_picker` and `accept_resume_candidate`. Agent-activation failures render as a fixed notice via `ListModalOpts.notice` between the search box and scrolled list. Session-activation failures open `SessionPicker` with `picker_activation_error` tagged by `picker_incarnation` so background refreshes keep the error visible.

### Testing, Quality & Verification Learnings
- **Test seams & deterministic async sync**: Under `cfg(test)`, `resume_load_override`, context overrides, timeout overrides (`TestResumeLoader.timeout`), and `resume_session_failure` prevent tests from implicitly starting local brokers. `LoadProbe` uses a drop guard (`EndGuard`) to count completed or cancelled listings, gated-load tests wait on explicit state (`resume_count`, `probe.finished()`, `probe.listed()`), and `agent_picker_without_suggestions_matches_baseline` awaits `Tui::join_resume_load_for_test()` instead of sleeping.
- **PR review fixes**:
  - Round 1 (`bounds.rs`): bounded cluster readiness waits, retired resume tasks on every TUI exit path including Ctrl+D and `Drop`, and replaced sleep sync in the baseline snapshot test.
  - Round 2: fixed `render_list_modal` row capacity/windowing on short terminals (`short_terminal_keeps_last_agent_visible`, `list_modal_window_fits_clamped_height`, updated `agent_picker_with_resume_section` snapshot) and replaced quadratic merge deduplication with `HashMap` indexing.
- **Quality gate refinements**: Kept `render_modal`, `ModalState::eq`, `Tui::assemble`, and `ListModalOpts` within `cargo xtask quality` limits by extracting helpers (`session_picker_key`, `session_picker_items`, `render_agent_picker`, `render_list_modal`, `ResumeLoad`, `LIST_MODAL_CHROME_ROWS`); split activation/bounds tests into `crates/harnx-tui/src/tests/resume_section_tests/{activation,bounds}.rs`.
- **Verification**: Workspace build, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, affected nextest runs (7030/7030 passed, 8 skipped across 14 packages), 20x stress runs over 33 resume/session-picker/window tests, `cargo xtask quality` (0 added findings, 10 resolved), and `python3 scripts/check_changesets.py` all passed. Manual run with real config/LLM credentials could not be run in the agent environment.
- **Documentation**: Reconciled `docs/tui-guide.md`, `docs/development/tui.md`, `docs/development/testing.md`, `docs/development/README.md`, and `crates/harnx-tui/AGENTS.md` to document the resume section, `◆` marker, tool-context prerequisite, and TUI picker/test-seam contracts.
