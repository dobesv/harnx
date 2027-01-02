# Runtime execution and cancellation

[Documentation](../README.md) · [Contributor guide](README.md)

Change tool admission, loop guards, invocation deadlines, interruption, or compaction.

### Session transcript and middleware argument mutation

Persisted `ToolCalls` entries hold the arguments as received from the LLM, before
tool middleware runs, except that `null`s for omitted optional parameters are
already gone (see [Tool parameter schemas](providers.md#tool-parameter-schemas)). `execute_tool_round_with_persistence`
(`crates/harnx-runtime/src/tool.rs`) appends calls before middleware modifies
arguments before `next`. To assert middleware-injected env or args, read `ToolResults`
or process output instead.

When a round fails, `persist_failed_tool_results` closes it with one result per
call. A call whose `ToolCallCompleted` entry is already durable keeps its
recorded result, because its side effects happened; the rest get the round's
error. A recorded handoff gets the error too: the failure ends the turn before
control transfers, and a result that selects a handoff makes recovery dispatch it.

### Model tool admission and round snapshots

See [Agent tools](../agents/tools.md#tools) for user-facing `use_tools` and `bash_tools` behavior. At runtime, enforcement splits admission, snapshot capture, and inner/operator paths:

- **Exact model admission.** `prepare_tool_call` (`crates/harnx-engine/src/tool.rs`)
  checks `ctx.allowed_tool_names.contains(&call.name)` when
  `origin == ToolMiddlewareOrigin::Model` before `work_boundary`, argument
  parsing, UI emission, middleware, or provider dispatch, returning a recoverable
  `ToolAdmission::Immediate` error. `ToolCallNext(Value)` rewrites arguments only
  and `normalize_outer_result` restores the admitted `call`, so one initial gate
  holds across middleware. `ToolEvalRenderContext::decl_map` keeps broader
  rendering/provider declarations and is not the admission authority.
- **Completion snapshots vs. `None` fallback.** `prepare_completion_data`
  (`crates/harnx-runtime/src/config/input.rs`) stores
  `Some(select_tools(...).unwrap_or_default())` in `input.resolved_tools`.
  `model_tool_selection` (`crates/harnx-runtime/src/tool.rs`) takes `Some(...)`
  verbatim—including `Some(vec![])`, which yields an empty
  `allowed_tool_names` even if config or NATS discovery changed. Only `None`
  (HITL resume, orphan repair, or contexts without `model_input`) falls back to
  `fallback_model_tool_selection`, which reselects against
  `model_tool_selection_agent` over an isolated `model_tool_selection_catalog`
  snapshot (provider route names exclude colliding local tools there without
  authorizing undeclared raw aliases).
- **Independent `Inner`, `Operator`, and replay paths.** `Inner` calls
  (`eval_inner_tool_call`) bypass the `Model` gate in `prepare_tool_call`
  because their callers enforce their own inner allowlists first. `Operator`
  calls (`eval_operator_tool_call`) enforce `ctx.allowed_tool_names` at entry.
  In `interaction::evaluate_round` (`crates/harnx-engine/src/tool/interaction.rs`),
  supplied `completed` results skip `prepare_tool_call`. Journal replay is a
  separate recovery path: `repair_single_orphan`
  (`crates/harnx-runtime/src/nats_worker/agent_loop/tool_recovery.rs`) calls
  `replay_tool_call` directly, outside `evaluate_round`. Unjournaled orphan
  reruns go through model admission.
- **Synthetic `bash` slot reservation.** When `model_tools` includes the
  synthesized `bash` declaration (`synthesized_bash_inner_tools` in
  `crates/harnx-runtime/src/config/bash_declaration.rs`),
  `assemble_tool_eval_context` populates `model_bash` so `build_tool_providers`
  places `BashProvider` active and first ahead of NATS, including on cold
  resume before live helper discovery. Contexts without a `BashEvalContextSlot`
  (such as orphan repair) still keep that reservation and fail closed in
  `BashProvider::context_slot` instead of falling through to a raw `bash` alias.
- **Captured local Bash helpers fail closed on discovery drift.**
  `reconcile_captured_bash_helpers` (`crates/harnx-runtime/src/tool.rs`)
  matches captured helpers against local script declarations and the round's
  accepted `script_tools` view, without removing distinct base tools whose
  names already collided with disabled local scripts at preparation. If
  discovery displaces a local helper with a same-name NATS route, that helper
  is removed from Bash's inner catalog, so
  it cannot pass inner admission and silently invoke the replacement alias.
  Surviving local helpers stay callable. The reconciled catalog remains
  `Some(...)` even when empty, so synthetic outer `bash` stays reserved.

### Agent skills

See [Skills](../agents/tools.md#skills) for the user-facing format.

- **Resolve before rendering.** `retrieve_agent` leaves skills unread, `patches` clears `resolved_skills`, and `AgentConfig::resolved_skills` fails while they're unread. Call `Config::resolve_agent_skills` (`crates/harnx-runtime/src/config/skills.rs`) after `patches` in activation (`apply_session_agent_treatment`) and explicitly on every other path that renders an agent (`render_agent_dump`, `config_check/agent_specs.rs`, compaction/title agents, and `build_local_input` in `crates/harnx-serve/src/ag_ui.rs`). Frontends (`use_agent_by_name`, `use_local_agent`) call `Config::preview_agent_skills` instead because they don't run `patches`.
- **Keep selectors out of `use_tools`.** Skill selectors are never written into `agent.use_tools()`. Code asking what an agent selected must call `Config::agent_tool_selectors` (`crates/harnx-runtime/src/config/tool_selection.rs`), because `agent.use_tools()` misses skills.
- **One package-matching rule.** Tool selection, unmatched-selector warnings, and `configured_worker_services` all go through `skill_tool_selectors` (`crates/harnx-runtime/src/config/tool_selection.rs`). Pass `None` for `matches` before tool servers start so both spellings count.

### Loop protection

Models, Gemini in particular, fall into loops. Two guards in
`harnx_core::loop_guard` catch them. `ToolRepeatGuard` catches a model that
repeats the same tool call with the same result hundreds of times. The output
guard, described below, catches a model that streams the same text over and
over.

`ToolRepeatGuard` counts identical calls within the current tool loop and
escalates:

- A call is identified by its name plus its arguments compared as JSON values,
  and it counts only when its result is also identical. Gemini sends the same
  arguments with the keys in different orders, so hashing the raw argument
  text misses its loops; comparing results leaves polls whose output changes
  alone.
- A failed call's result is compared without the
  [partial result](tool-servers.md#partial-results) its tool recorded
  (`comparable` in `digest.rs`); every other field still counts. That value names what the attempt
  started, such as a child session or a job, so it differs on every attempt
  and would hide a call that keeps failing the same way. The exception is a
  partial result with an `exit_code`, which failed `bash` scripts and script
  tools return: it holds the script's own output, and the error may give only
  the exit code, so it still counts as part of the result.
- The 2nd to 4th identical call within 10 minutes runs and gets a `[harnx]`
  note in its result. The 5th is refused with an error saying when it may run
  again. A refusal ends the turn with a `RepetitionStop` instead when the
  model's previous response contained a refusal, or when it would be the same
  call's third refusal. A model sends a response's calls before it sees any
  of their results, so two refusals within one response do not end the turn
  (`ToolRepeatGuard::begin_batch`).
- The guard lives on `AgentLoopContext`, one per turn. A user or parent message
  arriving mid-loop (`input.injected_user_text()`) resets all of it. A
  compaction (the length of `compressed_messages` changes) resets the count of
  identical calls only (`ToolRepeatGuard::compacted`); the record of results
  described under "Results repeated across compactions" carries on. It never
  reads the log.
- A call refused in a round that also defers for human (HITL) approval is not
  persisted as refused, and the continuation starts with a fresh guard, so
  that call can run. That is acceptable because a person is in the loop.
- A stop persists as the turn's `Error` entry: a sentence plus a
  `harnx:repetition {...}` marker. Match the marker only with
  `harnx_core::loop_guard::parse_repetition_terminal`. To classify any failed
  turn, call `harnx_runtime::parse_worker_terminal`, which tries timeout,
  budget, compaction-limit and repetition markers in that order. The sub-agent
  tool and the CLI one-shot turn a repetition stop into
  `TerminationKind::Repetition`.
- `loop_detection.tool_calls` (global or agent front matter) and
  `HARNX_LOOP_DETECTION=0` turn it off. The variable sets all three global
  values, `tool_calls`, `output` and `repeated_results`, and an agent's front
  matter can override each,
  so an agent whose front matter sets `tool_calls: true` still has this guard
  on. `harnx dump session <agent> <id> --check-loop-detection` replays a stored
  session through the same guard, and also reports the saved replies the
  output guard (below) would have stopped.
- Tools that poll should return something that changes between calls
  (`time_wait` and `time_wait_until` return their start and end times;
  `bash_wait` reports total runtime), or the guard treats an unchanged poll as
  a repeat. Conversely, a result that always changes hides a loop from the
  guard: every `bash_exec` result for a command that ran embeds a fresh
  `execution_id` and log paths, so no two of them match and the guard never
  counts them, however often a model repeats the command. A `bash_exec` that
  fails before its command starts (an empty command, an invalid `env` key or an
  unusable `working_dir`) returns the same error each time with no id, and
  those repeats do count. The `bash` tool's result also carries the change
  summary in its stderr section, with fresh snapshot ids, so a repeated script
  that changes files no longer returns identical results and the guard does
  not count it. An agent whose job is polling can turn the guard
  off in its front matter.
- Tests that drive a mock model through repeated tool calls meet the guard
  too: a fifth identical call with an identical result in one turn is
  refused. Give the mock tool a result that changes per call (the
  bounded-growth interruption test's `counter_ping` answers `pong 1`,
  `pong 2`, …), or
  turn the guard off in the test's config
  (`loop_detection.tool_calls = false`). A mock model that streams 2,000 or
  more characters of one repeated unit trips the output guard, described
  below, in the same way: vary the text, or set
  `loop_detection.output = false` in the test's config.

#### Results repeated across compactions

A summary keeps little of a large tool result, so an agent asks for it again
after compaction, the context fills, and the session compacts again. Librarian
sessions did this 6 to 14 times in ten minutes. The count of identical calls
cannot see it, because it starts over at each compaction. `ResultRepeatGuard`
(`harnx_core::loop_guard::result_repeat`), a field of `ToolRepeatGuard`, keeps
its state through a compaction instead. `loop_detection.repeated_results`
switches it and the list below.

- Ordinary results are compared by content alone (`fingerprint_sized` of the
  output), not by call. The repeats in real sessions used different arguments
  for the same content, such as another `max_length` on the same URL.
- `harnx_agent_session_history_read` results are compared by delivered content
  (`history_read::history_fingerprint`), using `normalize_history_output` to
  strip only the top-level envelope fields that drift between identical reads:
  `scanned_through`, `effective_index_max`, and `budget`. It strips them from
  a page envelope in a `content[].text` JSON object; nested payload keys with
  those names are kept, and `next_index`/`truncated`/`omitted_ranges`/source
  fields stay so a read offering new entries is fresh. `structuredContent`,
  the copy a script's call also gets, is dropped whenever a text block is
  present (and stripped the same way when it's the only representation), so
  the same read from a script and from the model hash alike. Plain-text
  outputs (`view: "body"`) are hashed as they are, except that a header's
  `; held to N of M bytes to leave room before compaction` budget note is
  removed; the body, the rest of the header and the continuation stay.
  History fingerprints use a separate hash domain
  (`fingerprint_sized_in("harnx-history-read", ...)`), so a history read never
  shares ladder state with an ordinary tool result holding the same bytes.
  `ToolRepeatGuard` still receives `fingerprint_sized` of the raw output,
  unchanged, so drifting metadata keeps unpinned history reads distinct to the
  call guard.
- Only results of `RESULT_REPEAT_MIN_BYTES` (8 KiB) or more are tracked (using
  the normalized size for history reads), at most `RESULT_REPEAT_MAX_TRACKED` per
  turn, so status polls and small reads are never touched. A result this turn has
  not seen since the last compaction is `Fresh`, even when it repeats: that is
  the call guard's business. History reads under 8 KiB — including 4 KiB
  (`HEADROOM_FLOOR_BYTES`) clamped reads in sessions near or past their
  compaction threshold — stay `Untracked`. An accepted miss: when the headroom
  clamp (`session_history/budget.rs`) cuts a page differently (most often just
  before compaction), the normalized output differs and counts as `Fresh`;
  post-compaction re-reads normally run with headroom (default 32 KiB pages),
  so cut points after each compaction match.
- For ordinary tools, the first time content from before a compaction comes
  back, it is returned in full with a note (`ResultVerdict::Reread`). After
  that it is replaced by a pointer (`EarlierResult::pointer_output`,
  `"loop_guard": "unchanged"`) carrying the arguments that read the earlier
  result with `harnx_agent_session_history_read`. `tool_loop_guard::begin_round`
  allows pointers only when that tool is in the round's `allowed_tool_names`;
  an agent without it always gets the body, because a pointer it cannot follow
  is a refusal.
- `harnx_agent_session_history_read` follows a modified ladder
  (`ResultRepeatGuard::record_history`): `Fresh` (full result) ->
  `ResultVerdict::Reread` (full result plus a history-specific re-read note
  starting with `HISTORY_REREAD_NOTE_PREFIX`, which a replay's `strip_note`
  removes only from history-read results) ->
  `ResultVerdict::Withheld` (`EarlierResult::withheld_output`, `"loop_guard":
  "withheld"`). History reads are withheld rather than replaced with a pointer,
  regardless of `pointers` mode. A pointer to a history read would name another
  history read whose result wraps the first one in a log entry, so pointers
  would only nest (PR #3189; the earlier exclusion hid history loops—in one
  Pytheas session the history tool returned 5.2 MB over 288 calls). The withheld
  marker carries no `read_arguments` or `search_arguments`, and no
  `earlier_call_id` or `earlier_entry`: reading that entry back returns the
  content in a new envelope, which counts as fresh and starts the nesting
  again. The note tells the model to rely on its notes or narrow with
  `view: "body"` + `grep`, `offset`, `index_min`, or `select`.
  `record_history` skips `by_call` `Changed` tracking because the same
  arguments can legitimately read different rows as the log grows.
- Three responses in a row that only ask again for results already pointed to
  or history reads already withheld end the turn (`POINTER_ROUNDS_BEFORE_STOP`,
  `RepetitionSource::RepeatedResults`). A first pointer and a first
  withholding of a given history item both count as other work (`round.others`,
  resetting the streak); only subsequent requests for an already pointed or
  already withheld item increment `round.repeat_pointers`. Counting every first
  pointer ended a replayed review session after three first-time pointers to
  three different notes, before the agent had been told anything twice. The stop
  is raised after the round's results are persisted (`FinishedRound::stop` in
  `execute_tool_round_with_persistence`), so the transcript holds the pointers
  and withheld markers it follows.
- A stored pointer carries `sha256` and `bytes` so the replay knows which
  content the tool returned, plus `call_sha256` when the call guard compared
  the output by a different digest (a failure with a recorded partial result).
  A withheld history marker carries `sha256` and
  `bytes` for the normalized history content plus `raw_sha256` and `raw_bytes`
  for the raw output the call guard saw (`history_read::stored_content`). Keep
  these fields when changing either marker's shape.
- Each request after a compaction lists the large archived results after the
  summary (`config/session/earlier_results.rs`, called from
  `config::input::build_messages`). The list is derived from
  `compressed_messages` on every request and never written to the log. It must
  come out the same for every request of a turn, or the provider's prompt
  cache breaks at the summary: it dedupes by call id, because a round one
  compaction keeps is archived again by the next, and `lists_earlier_results`
  answers "has the history tool" from the same tool selection each time.
- `harnx_agent_session_history_read` reads through the reader `session_load`
  uses for a child session (`session_history/read.rs` over
  `nats_worker::session_read`), so one call returns a page that fits
  `max_output_bytes` and scans one capped window of the log. It used to cap
  rows only and return every matching entry in full: 250 to 830 KB a call,
  which forced the next compaction, whose note then sent the agent back to the
  same tool. Its `call_id` parameter is a pre-pass that reduces each matching
  entry to one call or result before the fit, so byte ranges and continuation
  offsets refer to the reduced text. The tool's parameters come from
  `session_read::read_properties()`, plus `call_id` and `jaq`
  (`session_history/provider.rs`), the navigation options
  (`properties()` in `session_history/navigation.rs`) and the body view's
  (`properties()` in `session_history/body/args.rs`). Keep every parameter a scalar or an array
  of scalars (strict mode and script flags need it; the body view's
  `open_round` is JSON text for that reason), and keep any new way of
  returning log text behind the same byte budget.
- The history tool's budget (`session_history/budget.rs`) defaults to 32 KiB,
  not the reader's 128 KiB, and is held to 25% of the room left before
  compaction with a 4 KiB floor. Every read path measures its final provider
  response, the text block plus `structuredContent` in script mode, against
  that budget. The clamp is per read: parallel reads in one round each get 25%
  of the same snapshot, a deliberate choice over sharing one allowance across
  the round, which would need state between calls. Continuations repeat the caller's
  `max_output_bytes`, never the clamped value. The provider skips measuring the
  session when the request is at or under the floor, because counting tokens
  serializes the whole live history under the config lock.
- `view: "body"` (`session_history/body/`) returns one result's text by line,
  grep or byte. Found pages pin `index_max` to the result's entry so following
  `next` doesn't rescan the log. Only a result found by its id pins `index_min`
  there too. A legacy id-less result paired with its call by position needs the
  call's round to pair again, so its pages start at the call's entry, or at the
  scanned window's start with `open_round` when the call's entry came before it.
  Scanning pages advance `index_min` only, carrying `open_round` while the
  call's round is open; the provider replays the log from that round's calls
  entry up to `index_min` and refuses an `open_round` whose round has closed.
  Body extraction, grep and fitting run in `spawn_blocking`; the regex has
  backtrack and size limits, and the search stops after 10 seconds with advice
  to narrow it.
- Own-history outline navigation (`session_history/navigation/`) uses those same
  physical scan bounds and filters. Its IDs bind the captured cluster/session,
  durable index and `call_id` projection. Hash and read the same sorted-key JSON
  projection: typed entries such as `DataUrls` contain randomized `HashMap`s, so
  serializing a freshly loaded typed entry cannot define stable continuation
  bytes. Original string fields remain unchanged; embedded fields require an
  explicit JSON Pointer. Navigation fits `session_json_output` itself, including
  JSON escaping and the duplicate structured/script envelope. Its selected-source
  offsets are distinct from legacy canonical-YAML `entry_index` continuation.
- The arguments a pointer or list line gives start one entry before
  `Message::log_seq` (`read_arguments`), and select by `call_id`. A live
  message records the log's entry count before its own append.
- The replay (`--check-loop-detection`) runs the same guard and has to start
  over only where a live turn does. It skips `ToolCalls` entries whose call ids
  were all seen, because compaction logs kept rounds again and every kept
  round would otherwise read as a repeat after its own compaction. Of the
  user-role rows only a new prompt resets it: a re-logged prompt and a
  runtime-note row (reserved id) are ignored, as the live guard never sees
  them as messages. `Compress` is the compaction; a manual compaction's
  `CompactRequest` and `CompactResult` restart only the count of identical
  calls. A stored pointer or withheld marker counts as an execution of its call
  with the digests it names (`record_stored_pointer` via
  `history_read::stored_content`: pointers pass `sha256` to both guards, or
  `call_sha256` to the call guard when they carry one,
  while withheld markers pass `raw_sha256` to the call guard and
  `sha256`/`bytes` to the result guard; a withheld marker is decoded only on a
  history-read call, since on any other tool those fields came from the
  tool, and such a result is hashed as that tool's ordinary output, as the
  live guard does; `history_read::is_harnx_marker`). A withheld read's
  `withheld_bytes` adds the raw output's size (`raw_bytes` on a stored
  marker, the serialized output otherwise), the bytes the live run left out;
  its event's `bytes` is the normalized content size the marker's note names.
  A result that got a pointer,
  withheld marker, or repeated-result note reports no call-repeat note, matching
  `note_repeats`.
- The guard sees the model's own tool calls. A fetch inside a `bash` script
  is an inner call it never sees, and the script's result differs every time,
  so re-fetching through scripts is not caught.
- A mock tool in a test that returns the same 8 KiB or more across a
  compaction gets a note and then pointers. Vary the result or set
  `loop_detection.repeated_results = false`.

#### Output guard

- The output guard (`harnx_core::loop_guard::output_repeat`) watches the
  streamed answer and thinking separately. A channel whose last 2,000 or more
  characters are at least four back-to-back copies of one unit (up to 2,000
  characters) fails the stream with `RepetitiveOutput`. `SseHandler` runs it
  for every provider, and `call_chat_completions` checks non-streamed replies
  the same way. `run_chat_completion_streaming` must never return a stopped
  stream as a partial reply, as it does after other stream errors.
- Clients that read an OpenAI chat-completions stream, such as
  `openai-compatible` and `llama-server`, usually send reasoning through the answer
  channel inside `<think>` tags (`openai_transition_reasoning` in
  `crates/harnx-client/src/openai.rs`), so it shares the answer's detector. A
  reasoning loop on those providers is still caught, but it is reported as
  `answer`, both in the retry note's wording and as the stop's `source`.
  GLM 5.3 and MiniMax M3.1 Flash use `handler.thought` instead, preserving raw
  reasoning for tool continuation and using the separate thinking detector.
- The retry layer (`harnx_engine::retry`) retries that model once,
  immediately, with `Input.transient_note`, a user message added to requests
  but never persisted, then tries the next fallback with the note and without
  a cooldown, and finally ends the turn with `RepetitionStop` (`source`
  `answer` or `thinking`). A model gets that one retry per call, however many
  backoff attempts it has. A cooldown would take the model away from every
  other turn over one request's loop. The text streamed before a stop stays in
  the live view; only the finished reply is saved.
- The usage of a reply the output guard stopped is missing from session token
  totals, token budgets, and the token and cost metrics (`record_llm_metrics`:
  `harnx_llm_tokens_total`, `harnx_llm_cost_dollars`), which take only a
  completed call's usage. All three undercount by the discarded replies.
- Only exact repetition counts: a loop whose copies differ slightly (an
  incrementing counter) is not caught, and neither is repetition inside
  tool-call arguments. `loop_detection.output` turns this guard off.

### Run-deadline cancellation is invocation-fenced

Worker deadline timeouts use `interrupt_invocation_stop_steered` (in
`nats_session/interrupt.rs`), binding the cancellation to the specific
admission's prompt sequence. Unlike
session-level `interrupt_session`, which targets the current turn, invocation-fenced
cancellation checks the terminal boundary before appending a `Cancel`. If the
invocation already completed or an earlier cancellation won, the fenced call
returns without appending. Late timer callbacks cannot cancel a subsequent
independent run in the same session.

A first `TurnEnd` is not proof the invocation settled: steering (issue #2774) can
extend an invocation past its first terminator while steered rows are still
outstanding. Only a stop naming the invocation that currently holds the session's
admission head may end that extended drain — deadline callbacks pass the expired
invocation, `interrupt_prompt` and `interrupt_admitted_invocation` pass their own
binding — while a headless stop (`interrupt_invocation`, `owning_head: None`) stays
scoped to the prompt's own turn and reports `Idle` at its terminator. Ownership is
re-derived from the head on every CAS attempt — once a successor's prompt row is
appended, the log's `steered_rows_outstanding` view cannot attribute rows to an
invocation, so the head is the only authority that keeps a stale owner's `Cancel`
off a successor's work.

This fencing is distinct from lease loss or worker failover, which set a
nonterminal abort flag without publishing a cancellation.

When running turns across multiple sessions, each `NatsSession` needs its own
`AbortSignal`. `NatsSession::interrupt` calls `abort_signal.set_ctrlc()`, so a shared
abort flag poisons every later turn in unrelated sessions. Process-wide abort belongs
only on the supervisor. A session handle used for orphan reconciliation also cannot be
reused; its abort flag is now set, and a replacement turn must create a fresh handle.

### Interrupt acceptance

Interruption is established by one durable `Cancel` entry in the session log and
by nothing else. Acceptance is that append landing, not a tool acknowledgement,
a lease disappearing or a process exiting. TUI, one-shot and followers return on
it; don't reintroduce a wait for tools to die before the editor comes back.

Tool protocol v5 carries `CancelAcceptance::{Accepted, AlreadyFinished, Rejected,
Unknown}` and nothing else for cancels. The same control channel also carries
`ControlKind::NewMessage`, which is not a cancel: it ends an opted-in wait and
records nothing. There is no cleanup status to report and no physical
shutdown to confirm — a cancel is best effort and its acknowledgement is for
logging. Cancels are idempotent, so resending one is always allowed and is how
wind-up and resume reach a call whose original invocation is gone. Don't add a
parallel cleanup flag, and don't read missing metadata as proof anything stopped.

Resource owners keep cleanup handles outside turn/reply futures. A dropped
`JoinHandle` detaches its task, and started `spawn_blocking` work can't be aborted.
MCP cancellation closes only the request waiter; never restart shared
infrastructure to cancel a call. See [Interruption](../nats/interruption.md#interruption).

A detached task also dies with its runtime, so cleanup a process must finish
before it exits can't be left to one. harnx-mcp-server returns from `main` as
soon as its aborted calls return at stdio EOF, and the tool cancel used to go
out from a spawned task that had often not run yet. An aborted call now waits
for its first cancel publish to be flushed (`send_cancel` in
`nats_tool_provider/cancellation.rs`); the resends stay detached.

The TUI runs broker requests as spawned tasks and only checks their join
handles from its render loop (`pending_exit_cancel` in `harnx-tui/src/types.rs`).
That loop blocks in the terminal poll for up to one 80 ms tick and looks at a
pending request with `now_or_never`, so a bare future polled from the loop
advances one await per tick. An interrupt request awaits one JetStream round
trip per session log entry; driven from the loop, a 300-entry session's Ctrl+C
spent 22 seconds attaching and then timed out inside its two-second append
budget on every retry. Don't hand the loop a bare future to poll.

Initial reads on the session-wide interrupt path stay at one retained entry.
`interrupt_session`, the worker's hint check and fenced-append tail lookups use
`NatsSessionLog::last_entry_async`. Serve's `interrupt_observed_session` instead
captures an incarnation-pinned `ObserverCut` from metadata and reads its retained
tail directly, without discovering a `ReplayPlan`. The append fences on the
cut's physical upper sequence, which can exceed the retained tail after deletes.
A CAS conflict reads only newer rows; the observer path folds bounded windows
into terminal/user-message state instead of retaining the suffix. The original
cancellation ID survives retries and identifies a lost-ack receipt. Capture,
classification and append share the existing two-second deadline. A whole-log
read there grows with the log and puts long sessions past that budget;
unreadable historical rows must not block a healthy-tail stop.
The known cost is a stray `Cancel` when an idle session's last entry is a
mutation or control entry. Invocation-scoped stops still need their prompt's
replay for ownership checks, but advance that same plan on conflict instead of
restarting full discovery. A compaction marker's archive bounds are recorded
once, when the scan reaches the marker (`ReplayMetadata::archives`), so
`ReplayPlan::advance` on a compacted session reads only rows after the previous
cut. Polls, frontier refreshes and interrupt conflicts never reread the
pre-compaction archive.

### One-shot timeout/abort select loop purity

The CLI one-shot `run_turn_select_loop` (`crates/harnx/src/oneshot_nats.rs:188-234`)
uses a pure-race pattern: each `tokio::select!` arm returns a `TurnLoopOutcome`
variant without side effects. The `session.interrupt()` call that sets
`abort_signal.set_ctrlc()` runs *after* the select completes, in the
`run_turn` match block (`oneshot_nats.rs:275-292`). This prevents a race where
a biased re-poll could see the signal set by an in-arm interrupt and select
the wrong branch (#1743). When adding arms or modifying this loop, keep them
pure signal checks — no `.await` calls, no shared-state mutations inside select
arms.

Build the workspace before cross-process tests after changing tool wire
types. Those tests launch workspace sidecars as well as linked test code; a stale
tool binary can fail decoding even when a per-crate build succeeds.

## CLI Flag Constraints

The root `Cli.file: Vec<String>` has `#[clap(short, long, global = true, hide = true)]` at
`crates/harnx/src/cli.rs:42`. This reserves `-f` globally for `--file`. New format flags (e.g.
`--format`) MUST NOT define a short form — use long-only. See `sessionFormat` in
`harnx-runtime/src/config/session_format.rs` and the `--format` flag in `harnx/src/cli.rs`
for the precedent (PR #1448).

### Compaction snapshots during streaming

Mid-turn compaction fires once per tool round, before preparing the next model request (`agent_loop/compaction.rs`). It never fires for fresh user input or sessionless inputs. The timing matters: compacting after input preparation would invalidate `session_input_start`, which the next request's cursor depends on.

Preflight compaction is best-effort: after a summarizer failure, keep the failed lifecycle event and attempt the uncompacted request. `check_generation("compaction-failed")` checks both the abort signal and the run-context deadline before continuing; retain the after-compaction check too. Failed summary generation leaves history unchanged, and `CompactionFlight::drop` clears the single-flight flag. Provider-overflow recovery remains strict, even after a failed preflight attempt.

Threshold, overflow, and agent-requested compaction all share `CompactionFlight` (`agent_loop/compaction.rs`), `Config::compact_session_with`, and `SummarySource` (`config/session_ops_compaction.rs`). When `session.compressing()` is already true, `CompactionFlight::begin` returns `None` without emitting `CompactingStarted`; callers rejecting a busy request (`compact_on_agent_request`) must not emit `SessionEvent::CompactingFailed`, because `harnx-tui/src/session_activity/monitor.rs::event_activity` maps `CompactingFailed` to idle (`Some(false)`) while the running compaction is still active. Once `CompactingStarted` is emitted, any later exit—such as a compact call disappearing before preflight—must go through `CompactionFlight::fail` so lifecycle events stay paired. `SummarySource::Fixed` (`notes` mode) skips rendering the dropped transcript (`build_compaction_snapshot(..., render = false)`) and skips the summarizer request, while reusing the compaction agent's keep budget, `plan_compaction(...).protect_suffix(...)` (so `compaction_reclaim` matches `compact_session_with`), `append_recovery_note`, and `Compress` → re-logged kept-messages order.

Agent-requested compaction uses a typed, `#[serde(skip)]` handoff (`ToolProviderOutput.agent_compact` / `ToolResult.agent_compact: Option<AgentCompactRequest>`, cleared by `harnx-engine`'s `normalize_outer_result` on error, hook block, or call-id mismatch, and by `Input::merge_tool_results`) rather than serialized tool output. `tool.rs::record_executing_round` tracks the live `Session::executing_tool_round` (durable `ToolCalls` sequence and call IDs) in an RAII guard because `Message::log_seq` doesn't hold that sequence, so replayed or orphan-repaired calls outside a live round are refused.

The NATS worker inherits this behavior through the shared `run_agent_loop_inner` (`nats_worker/agent_loop/mod.rs`). No duplicate worker path exists.

`through_seq` capture in `TurnEventSender::emit` (`session_actor/snapshot.rs`) is synchronous: it reads `session.next_seq()` before the runtime resumes, fencing the snapshot to the compaction event's sequence boundary. This prevents mid-turn history snapshots from including entries whose streaming events haven't arrived yet.

Context accounting anchors to the **latest response**, using its `input_tokens + output_tokens` plus estimated new tool outputs. Provider input usage already includes cache reads and writes; never add those again or substitute cumulative turn/session usage. `agent_loop/context_tokens.rs` records the count after response persistence, with message and assembled-request estimates at the same boundary. Later checks estimate only growth beyond those baselines, so old signatures and thinking aren't counted twice. Preflight and the request-size guard use the answering model's identity, including fallbacks; session status and post-turn compaction use the same count.

After a fallback, the turn's `Input` holds the model that answered, and the next request in the turn goes to it first, while `Session::model()` stays the configured model. Every per-round check is measured against the `Input`'s model: the preflight threshold, the context-size note, the keep plan (`compact_session_with` takes the model) and the count recorded after a response. Tools can't see the `Input`, so `Session::executing_tool_round` carries its model while the round runs; the compact tool and the history-read budget get it from `Session::answering_model()`, which returns the configured model outside a round. Session status and compaction between turns use the configured model, since the next turn starts from it.

`TurnEnd.context_tokens` is optional and older readers ignore it. Replay restores that baseline for context status before the next response. Compaction and clear discard it; changing the configured model also invalidates it. Missing input usage, legacy transcripts and a request on a different model use the fallback estimate. Keep this separate from `TurnEnd.usage`, which is cumulative usage for the turn.

The fallback estimator (`Model::estimate_request_tokens`) uses about 3.3 UTF-8 bytes per token and covers messages, thinking, tool definitions, images (1500 tokens each, without tokenizing image data), and a 10% margin. Thinking is conservatively included because replay rules belong to the provider clients. It is not a tokenizer bound; the threshold still caps at 90% of the model's `max_input_tokens`. The default remains 150,000 actual tokens, so automatic compaction happens earlier than with the former word-based estimate. The threshold a session uses is its own override, else the active agent's `compress_threshold` front matter (`Config::default_compress_threshold`, or `input.agent()` in the preflight check), else the global setting; `effective_compress_threshold` then caps it.

`compact_notice_tokens` is a separate per-agent soft threshold, set only in agent config or front matter (`AgentConfig::compact_notice_tokens()`, which returns `None` for unset or `0`). When set, context-size runtime notes fire each time the request context crosses a new multiple of it. It's independent of `compress_threshold`: it doesn't change when threshold compaction runs, and the notes don't depend on the hard threshold being non-zero. There is no global, environment or session override.

#### Context-size runtime notes

`config/context_size_notice.rs::prepare_notice` runs in `agent_loop::prepare_round_input` on every round, fresh prompts included, right after `session_timing::prepare_notice`. It comes after preflight compaction, so it measures the request that will actually be sent, using preflight's accounting (`compaction::measure_request`: the latest-response anchor plus estimated growth, on a copy of the input with tools resolved). When the count crosses a multiple of `compact_notice_tokens` above the highest already noted, it persists a user message to the session log and sets `Input.context_size_note`; `config/input/request_context.rs` appends that note after the timing note, at the very end of the request, so the cached prefix is untouched. `begin_agent_loop` and `clear_persisted_round_context` clear it like `timing_context`. Overflow recovery (`agent_loop/overflow.rs::recover`) also clears it after its forced compaction, so the retry doesn't report the size that overflowed; the next round measures again.

The note gives the token count, the notice and hard thresholds (or says automatic compaction is off), the approximate tool-result share of the request, the three largest tool results (name, call id, approximate tokens) and a suggestion to compact at the next natural boundary. Per-result sizes and the share come from byte estimates, so the text labels them approximate. From the second multiple on, the wording says the context is at least twice the notice threshold and asks the agent to compact rather than suggesting it. No note is added to `.continue` or `.regenerate` inputs, which edit the session's last message in place. It names `harnx_agent_session_compact` only when both that tool and `harnx_agent_session_history_read` are in the round's resolved tools, since the compact tool refuses every call without history_read. The compact tool also refuses calls from an agent whose tool selection leaves it out, even though its provider is registered for every agent.

The id is `runtime-note-v1-context-size-<epoch>-<multiple>` (`harnx_core::runtime_note::context_size_note_id` and `parse_context_size_note_id`). It sits inside the runtime-note namespace, so `is_runtime_context_id` and `is_reserved_message_id` cover it. The epoch is `<compaction_count>.<compact_notice_tokens>`. `Session.compaction_count` advances when a compaction's `Compress` marker is durably appended (or the session has no log), clear resets it, and replay rebuilds it by counting `Compress` entries since the last `Clear`, so it survives reload and is not serialized. The threshold is in the epoch so notes counted against an old `compact_notice_tokens` don't hold back crossings of a changed one. Dedup reads the highest multiple among the session's notes with the current epoch. Notes kept across a compaction carry the old epoch and don't hold back the new one. A summary hash wouldn't work as the epoch, because two compactions can produce the same summary.

Code that reacts to new user input must not treat these notes as prompts. `harnx_core::runtime_note::is_executable_user_prompt` is the shared classifier: a user-role row that has no runtime-context id and isn't a valid timing notice. `config/compaction.rs` (`is_turn_prompt`), `nats_worker/daemon_runtime.rs` (`activation_is_covered`), `nats_worker/session_watcher.rs` (`handle_watcher_entry`), `nats_worker/session_turn.rs` (`CompactionScanState::note_user_content`) and `nats_worker/agent_loop/mod.rs` use it. A user prompt whose text merely looks like `[Runtime note] Context size: ...` but has no reserved id is still a prompt. `compact_display` renders the note as `Context ~190,000 tokens · 1× notice threshold`; the producer contract test in `context_size_notice_tests.rs` keeps that arm in sync with the text the producer writes (see [rendering](rendering.md)).

The summarizer runs inside the turn, under the turn's event sink, and frontends take every top-level `MessageChunk` for the agent's reply. `config/compaction/completion.rs` therefore streams with `SseHandler::without_live_output` and doesn't print the summary when it isn't streamed. Usage, warnings, model fallbacks and the `Compacting*` events still reach the sink. Clients read the summary from the `Compress` entry once the compaction is done.

Summary requests use the same byte-based estimates for messages and tool definitions. The transcript fitter retains its own word-based heuristic; `config/compaction/request.rs` rechecks the assembled request and reduces its budget until the byte estimate fits, or sends the irreducible minimum with a warning. Keep those two budgeting layers distinct.

A summary is the only place a tool result survives compaction, so `render_tool_output` gives the summarizer the text the model received (`extract_assistant_text`: every text block except those whose `annotations.audience` leaves out `assistant`), cut to `DEFAULT_TOOL_OUTPUT_MAX_CHARS` (32,000). The user-audience line is a fallback for results whose model-addressed text is missing or blank. Until this changed, the summarizer saw only that line, such as `Found 100+ matches` or `exit_code: 0, 33 lines, 22.0KB`, capped at 2,000 characters. Its summaries could list files read but not what they said, so agents read them again after every compaction: Gemini Hydrogen researchers and reviewers re-read 50 to 80% of their results each cycle, over 14 to 33 compactions. Let the transcript fitter drop results when the summarizer's window is the limit, rather than lowering the cap.

To recognize a compaction loop, read the stored summaries (`harnx dump session`): a loop's summaries name files without what they say. `--check-loop-detection` undercounts one, because most re-reads are whole files under `RESULT_REPEAT_MIN_BYTES`. A clearer measure is the share of each compaction cycle's result bytes whose content an earlier cycle already returned: 55 to 80% in looping sessions, near 0% in healthy ones.

Compaction trace rendering is separate from live summarizer media handling. Capture settings must not change summarizer prompts; apply named tool exclusions to the trace copy before flattening. See [tracing](tracing.md).

### Compaction limit (`max_compactions_without_input`)

User-facing behavior is in [Compaction limit](../configuration/behavior.md#compaction-limit). This section covers the mechanism.

**Count.** `Session::compactions_since_prompt` adds one each time a compaction's `Compress` marker is appended, for every compaction kind (threshold, overflow recovery, `CompactRequest`, post-turn maintenance, agent self-compaction). It resets when new outside input reaches the model. Replay rebuilds it (`config/session/replay.rs::ReplayState::count_compactions_since_prompt`), in log order and before row ordering:

- a first-seen executable user prompt with an id sets it to 0;
- `Compress` adds one;
- `Clear` sets it to 0 and forgets the seen ids;
- a prompt id seen before doesn't reset it, because `CompactionLog::append` re-logs kept prompts with their original ids;
- a prompt without an id doesn't reset it, because legacy and re-logged rows carry none.

**Turn-resume ids.** A stop-hook or pending-context resume logs a user row for its new round. The live count doesn't reset there, so replay mustn't either, or a crash would grant a fresh allowance. `agent_loop/compaction_limit.rs::resume_input` sets `Input::turn_resume`, and `append_user_turn_message` (`config/session/input_append.rs`) then logs the row with the id `turn-resume-v1-<uuid>` (`harnx_core::runtime_note::{TURN_RESUME_ID_PREFIX, new_turn_resume_message_id, is_turn_resume_message_id}`). Replay skips the reset for that prefix. The prefix is deliberately not in `is_runtime_context_id` or `is_reserved_message_id`, so every other consumer still sees an executable prompt. A client that forges the prefix can only stop a replay reset, which makes the rebuilt count higher than the live one. `clear_persisted_round_context` clears `turn_resume`, so later rounds don't inherit it.

**Delivery rounds.** `Input::outside_input` says whether a round delivers new outside input: `None` infers it from the input's shape (a fresh local prompt, folded steering with durable ids, or injected local text), `Some(true)` marks a worker turn derived from newly admitted messages (`nats_worker/daemon_turn_input.rs`), and `Some(false)` marks tool rounds, approval continuations and hook resumes (`compaction_limit::continuation`). Delivery rounds skip all three checks, but compactions inside them still count. Folded steering resets the live count at the start of the round (`begin_round`), because the worker logged those rows before this round's preflight could append a `Compress`. Injected local text and a fresh local prompt are logged only after preflight, so the reset happens where their row is appended (`restart_compaction_count_at_logged_prompt` in `config/session/input_append.rs`, same rule as replay). A preflight compaction in that round counts toward the earlier input, live and in replay alike. A worker delivery round doesn't reset the count in memory. Replay at activation restarts the count at the new prompt, but compactions logged after that prompt (for example, ones a previous turn ran while the prompt waited in the queue) still count, so the restored count can be above 0; the delivery round's exemption is what lets that prompt reach the model.

**Check points.** `compaction_limit::enforce` runs (1) in `begin_round`, from `prepare_round_input`, before preflight compaction can call the summarizer, (2) in `pre_model_call_boundary_passes`, before each model call, and (3) in `agent_loop/overflow.rs::recover`, after the forced compaction and before the retry. It stops when the count reaches the limit (`Config::compaction_limit_for`: agent value, else global, `0` means off).

**Unfolded input.** Worker turns set `AgentLoopContext::pending_input_probe` (`nats_worker/agent_loop`), which reads the durable log for admitted input the turn hasn't folded. When it reports some, `enforce` lets the call through. The next round folds the input and resets the count. The probe uses the same fold as mid-turn steering (`fold_new_user_messages_since` in `nats_worker/agent_loop/selected_input.rs`), which skips the turn's own resume row: a `turn-resume-v1-` id on a row with a fence token, which only the worker's fenced append writes. Without that, a stop-hook or pending-context resume round would look like it had input waiting and skip the stop. An unfenced client row with the same prefix still counts as input. If the probe can't read the log, it reports no pending input and the turn stops. Local modes set no probe, because they fold pending input at the start of the next round.

**Stop.** `terminated_result::compaction_limit_error` returns an `anyhow` error whose text ends with `harnx:compaction_limit {"limit":N,"compactions":M}`. `parse_compaction_limit_terminal` finds the marker with `rfind`, so it survives context wrapping such as the one `overflow::call` adds. `parse_worker_terminal` (`terminated_result/worker_terminal.rs`) maps it to `TerminationKind::CompactionLimit`, serialized as `compaction_limit`. `synthesize_terminated_result` builds the result, and the CLI (`oneshot_nats.rs`) and the sync child path (`subagent_toolset/termination.rs`) map it to exit code 2 and `Done` progress. Asynchronous `session_send`/`session_wait` doesn't go through that parse, so it reports the raw error text as `failure`.

**Known edges.** A crash before any response of a turn can grant at most one extra delivery round, and a test pins that bound. Tests (`agent_loop/tests/compaction_limit_tests.rs`, `tests/it/nats_worker/compaction_limit.rs`) use synthesized crashed logs.

### Context overflow recovery

When a provider rejects a request with a context-overflow error (HTTP 400/413 with recognized error phrases), the retry layer first tries configured fallbacks without a model cooldown for request incompatibility. If none succeeds and overflow is retained, `retry/failure.rs` restores the overflowing model on `Input` so the shared agent loop can force compaction and retry the chain once (`agent_loop/overflow.rs`). Threshold is ignored — this runs even when `compress_threshold: 0`. Missing credentials and incompatible fallbacks preserve that overflow; malformed requests and exhausted transport/server failures keep their own errors.

`LlmError::is_context_overflow` (`harnx-core/src/error.rs`) matches provider-specific phrases for OpenAI, Anthropic, Gemini, and Bedrock. Adding a new provider requires extending this classifier and the streaming parser's error mapping.

First-request handling: NATS loads selected input before the turn starts, so overflow on the first request preserves those rows. Local mode finds the prompt via `prompt_start`. New user input is never appended twice — the retry uses the same `Input` with its request-only patch intact.

Recovery failure says "compaction was tried" in the error chain. If there's nothing older to compact without losing the new prompt, recovery fails rather than summarizing that prompt away.
