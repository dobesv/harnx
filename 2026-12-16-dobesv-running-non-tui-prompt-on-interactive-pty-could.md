# Reuse same terminal line for repeated progress updates in non-TUI prompt mode on interactive TTY

Issue: #3481 (`dobesv/harnx`)

## Goal
Issue #3481: When running `harnx -a agent prompt ...` (non-TUI) on an interactive terminal, repeated progress lines like `[sub-agent] running agent=... elapsed=Ns ...` and `⋯ <tool> still running (Ns)` spam many lines. When stdout/stderr is an interactive TTY, rewrite the same line in place (carriage return + clear line) when no other output came in between. Non-TTY output (pipes, logs) must keep current line-per-update behavior.

## Repository Knowledge
See note `repository-knowledge` (pytheas). Key: all non-TUI output goes through `CliSinkState` in `crates/harnx/src/cli_event_sink.rs` under one mutex; progress lines go to stderr (`tool_timer_tick`, `print_subagent_progress`/`CliSubagentReporter::progress`); stderr TTY is not currently detected in `crates/harnx`; tests use `capture_output` (nextest only). Pre-submit checklist in `docs/development/verification.md`; changeset required.

## Steps
1. (hephaestus) Implement in-place rewrite of consecutive same-key progress lines on stderr when stderr is a TTY; any other output in between breaks the chain. Unit tests + changeset.
2. Pre-submit checks, Aristarchus review, Clio delivery.

## Tasks

No tracked plan tasks.

## Decisions and learnings

### Repository research for issue #3481 (non-TUI interactive PTY progress line rewriting) (pytheas)

#### 1. Issue & Scope (#3481)
- GitHub issue #3481 ("Running non-TUI prompt on interactive PTY could reuse the same line for some updates"):
  - In non-TUI prompt mode (`harnx -a <agent> prompt ...` / `WorkingMode::Cmd`), long-running sub-agents and tools emit repeated stderr progress lines (`[sub-agent] started ...`, `[sub-agent] running ...`, `⋯ <tool> still running (10s)`).
  - Goal: when interactive TTY, rewrite the same line in-place (`\r` + clear line) for consecutive updates of the same thing when nothing else printed in between; preserve line-per-update behavior for non-TTY.

#### 2. Production Sites & Non-TUI Rendering Path
- **Entry & loop**: `crates/harnx/src/main.rs` (`dispatch_cli` -> `WorkingMode::Cmd` -> `run` -> `run_one_shot` -> `start_directive`, lines 236-244, 1040-1075, 1216-1302).
  - `run_one_shot` calls `agent_event_sink::install_cli_agent_event_sink` (`crates/harnx/src/agent_event_sink.rs:46-73`), creating `CliAgentEventSink` and returning `CliSinkHandles { tool_timer_tick, clear_tool_timers }`.
  - `start_directive` prints `one_shot_session_heading` directly to stderr (`main.rs:1264-1268`), then calls `oneshot_nats::run_turn` (`crates/harnx/src/oneshot_nats.rs:188-234, 236-300`), which runs a 1s `tokio::time::interval` ticker (`MissedTickBehavior::Skip`) calling `sink.tool_timer_tick()` and an RAII `scopeguard` calling `sink.clear_tool_timers()`.
  - `exit_session` (`main.rs:1199-1214`) prints the `Resume this session by running:` hint to stderr after `run_turn` and `finish_turn`.
  - `LocalBrokerScope::begin(broker_notice_stderr::sink())` (`main.rs:198`, `crates/harnx/src/broker_notice_stderr.rs`) writes bootstrap broker wait notices to a duplicated stderr fd outside `CliAgentEventSink`.
- **Central renderer/sink**: `CliAgentEventSink` / `CliSinkState` (`crates/harnx/src/cli_event_sink.rs:34-931`), guarded by `Arc<Mutex<CliSinkState>>`. All `AgentEvent`s and 1s timer ticks serialize through this single mutex (`emit`, `tool_timer_tick`, `clear_tool_timers`), making `CliSinkState` the natural central place to track last-printed-line state.
  - **Stdout writers**: `maybe_emit_source_heading`, `handle_chunk_text` -> `handle_segmented_chunk` / `handle_raw_chunk`, `print_notice` (`NoticeEvent::Info`).
  - **Stderr writers**: `tool_timer_tick`, `tool_update`, `print_subagent_progress` via `CliSubagentReporter::progress`, `print_tool_event`, `print_turn_event`, `print_model_event`, `print_user_event`, `print_session_event`.
  - `CliReplayEventSink` (`crates/harnx/src/cli_replay_sink.rs`) wraps `CliAgentEventSink` (with `highlight = false`) for `dump session` / `--follow`.

#### 3. Existing TTY Detection & In-Place Rewriting
- `crates/harnx-runtime/src/utils/mod.rs:47-54`: `IS_STDOUT_TERMINAL` (`std::io::stdout().is_terminal()`); `NO_COLOR`.
- `CliSinkState` cached `stdout_is_terminal`; `stderr().is_terminal()` was not checked anywhere in `crates/harnx`.
- `CliSinkState::handle_markdown_chunk` uses `\r` to overwrite partial stdout lines; `crates/harnx-spinner/src/lib.rs` uses `crossterm` on stdout.

#### 4. Relevant History
- `e28b6dcbe` (#1619): added `CliSubagentReporter` and `[sub-agent] started` / `[sub-agent] running` 10s heartbeat output to `cli_event_sink.rs`.
- `3ed20245b` (#2032): added `ToolCallTimerReporter`, `tool_timer_tick` 1s ticker in `oneshot_nats.rs`, and `⋯ <tool> still running (Ns)` + `done (Ns)` output.
- `9b131c25b` (#2131): added `ToolUpdateReporter` (`[tool] <name>: <title>`) with 2s rate-limit and title deduplication.
- `18645fb43` (#2768): added `pending_interaction` / `[sub-agent] awaiting ...` handling in `CliSubagentReporter`.

### Implementation summary (hephaestus)

Design:
- New `crates/harnx/src/cli_progress_line.rs` (child module `cli_event_sink::progress_line` via `#[path]`): `ProgressKey {SubAgent(invocation_id), ToolTimer(call_id)}`, `ProgressLines {enabled, columns: fn()->Option<usize>, last}`. `detect()` = `stderr().is_terminal() && TERM != dumb`; `rewrite_prefix(key)` returns `\x1b[{rows}A\r\x1b[J` only when last line has same key; rows = ceil(display width / columns); unknown width -> no rewrite. `record(key, plain, keep)`; `break_chain()`. `#[cfg(test)] fixed(enabled, columns)` overrides.
- `CliSinkState::print_progress_line` used by `tool_timer_tick` and `print_subagent_progress`. When starting a fresh line and both stdout and stderr are terminals, closes a pending partial stdout line first.
- Chain breaking: `emit` calls `break_chain()` for every event except `keeps_progress_chain` set (`Status`, `Turn::Started`, `SubAgentProgress`, `Model::Usage`, `Tool::Progress`, `Tool::Update`, `Session::LogSeqAssigned`). `tool_update` breaks only when it actually prints. `clear_tool_timers` breaks (main prints after the turn).
- Sub-agent: `started` and running heartbeats are rewritable; awaiting (pending interaction) and terminal (done/failed/cancelled) lines may replace the previous running line but are never overwritten themselves.
- Non-TTY: path is plain `eprintln!("{styled}")`, same bytes as before.
- Known limit: concurrent tools/sub-agents alternating keys each print new lines (no multi-line block). External stderr writes outside the sink during a turn could get overwritten by a rewrite (none known during a turn).

Tests: `crates/harnx/src/cli_progress_line_tests.rs` (unix, capture_output) + unit tests in `cli_progress_line.rs`.

### Knowledge maintenance (mnemosyne)

Reconciled repository knowledge for issue #3481 (commits `d112c4c86`, `72fe91da7`, `87e15c5db`):

1. `docs/development/rendering.md` (`### Non-TUI stderr progress-line rewriting`):
   - Sole stderr writer during a turn: `CliAgentEventSink` (`crates/harnx/src/cli_event_sink.rs`) must remain the only stderr writer while a turn runs so `\x1b[{rows}A\r\x1b[J` rewrites do not erase external output. Documents `crates/harnx/src/broker_notice_stderr.rs` (`LocalBrokerScope::begin` in `main.rs`) as the known duplicated-fd bypass and `clear_tool_timers()` breaking the chain before post-turn stderr output.
   - Deny-by-default chain breaking: `CliAgentEventSink::emit` calls `break_chain()` unless `keeps_progress_chain` matches; new `AgentEvent` variants break the chain by default, conditionally printing allowlisted variants (`ToolEvent::Update` via `tool_update`) must call `break_chain()` when emitting, and `keep = true` (`pending_interaction.is_some()` or `is_subagent_terminal`) keeps awaiting/terminal lines on screen.
   - Stderr width via `rustix::termios::tcgetwinsize`: `ProgressLines` (`crates/harnx/src/cli_progress_line.rs`) checks `stderr().is_terminal() && TERM != "dumb"` and reads stderr columns directly (`None` on non-Unix/Windows) instead of `crossterm::terminal::size()`, which queries `/dev/tty` or stdout.
2. `docs/development/progress.md`:
   - Linked CLI `tool_update` chain breaking to `docs/development/rendering.md#non-tui-stderr-progress-line-rewriting`.
3. `crates/harnx/AGENTS.md`:
   - Added concise scoped guidance for `crates/harnx` routing to `runtime.md`, `rendering.md`, `progress.md`, `processes-and-locks.md`, `verification.md`, and `testing.md`, and flagging the sole-stderr-writer and chain-breaking invariants.
