# TUI implementation contracts

[Documentation](../README.md) · [Contributor guide](README.md)

Change terminal status, transcript links, live rows, or confirmation modals.

### Terminal Agent Status Semantics

The TUI emits OSC 9999 (Orca) and OSC 9;4 (kitty/JetBrains) sequences to signal agent state to
compatible terminals. Implementation in `crates/harnx-tui/src/terminal_status.rs` with process-global
`TERMINAL_STATUS` state (`LazyLock<TerminalStatusState>`).

Key invariants (verified by tests in `terminal_status.rs`):

1. **Sticky-failure rule** — `Error` and `Interrupted` states are sticky: they cannot be downgraded to
   `Done` by the shared turn-end path. Only a new `Working` status resets and allows progression to
   `Done`. This prevents a successful completion from overwriting a failure the user should see.

2. **Wire protocol constraint** — Orca discards an OSC 9999 payload whose `state` isn't `working`,
   `blocked`, `waiting` or `done`, and reads `interrupted` only next to `done`. So `Interrupted` and
   `Error` both send `{"state":"done","interrupted":true}`. ConEmu progress (OSC 9;4) still tells them
   apart: `Error` uses state=2 (red bar).

3. **Cancellation ordering** — when settling an interrupted prompt (`cancellation.rs`), `llm_busy` must
   be set to `false` **before** calling `cancel_tool_confirm()`. If reversed, `cancel_tool_confirm()`
   sees `llm_busy == true` with an active modal and emits a transient `Working`, producing a flicker.
   The emission at prompt-interrupted must be `Interrupted`, not `Working`.

4. **Modal resolve emission** — resolving a tool confirmation modal emits `Working` only when both:
   - `was_confirm_modal`: a `ConfirmToolUse` modal was actually open
   - `llm_busy`: the LLM is still processing in the tool loop

   If the modal was dismissed or `llm_busy` is false (e.g., cancellation already cleared it), no
   `Working` emission occurs from the modal-close path.

5. **Teardown and editor suspend** — `force_clear()` emits `Clear` but preserves `last` in the state
   so `restore()` can re-emit the active status when resuming from `$EDITOR`. This allows a transient
   clear during external-editor suspend without losing the semantic state.

Configuration: `terminal_status: bool` in `config.yaml` (default `true`) or `HARNX_TERMINAL_STATUS=0`.
Auto-disabled when stdout is not a TTY, `TERM=dumb`, or `CI` is set. User-facing docs in
`docs/configuration-guide.md` under "Terminal Status".

### TUI Markdown link extraction and transcript order

Markdown links in tool bodies and results are extracted into `TranscriptItem::MarkdownLink` rows for keyboard accessibility. Bare `http://` and `https://` URLs in prose count as links too: pulldown-cmark has no GFM autolink-literal extension, so `markdown_render.rs::find_bare_urls` finds them in merged `Text` events (not in code, and not inside an existing link). The parser applies emphasis before the renderer sees text, so `pkg/__init__.py` arrives as `pkg/`, a strong `init` and `.py`. `SplitUrl` follows a URL that reaches the end of its text event through an emphasis that opens right after it, the text inside and the closing delimiter, and puts the delimiters back into the target (escapes and entities stay decoded). Any other event ends the URL, as do whitespace, a control character, `<`, `>` or trailing punctuation that the URL drops (`https://x.test.**Next**` links only `https://x.test`). Closing delimiters of emphasis opened inside the URL are never trimmed, so `pkg/__init__` keeps its `__`, and the target is never shorter than the visible URL. Link openers treat the scheme case-insensitively (`is_web_url`). Wrapping keeps a URL token on one row when it fits; a wider one starts on its own row and continues from column 0 without list or quote prefixes, so no whitespace lands inside it. Key invariants:

1. **Call-owned links sit between body and result** — `detail_view.rs:323-330` skips `MarkdownLink` items when pairing a `ToolCall` with its result. Updates must not assume `index+1` is the result.

2. **Reply+link blocks are atomic and owned** — `subagent_sessions.rs::insert_reply_before_status_row` splices `ToolResultMarkdown` followed by its `MarkdownLink` rows in a single operation. Re-delivery replaces only rows tagged with the same session key and invocation in `subagent_reply_owner`. Text equality isn't ownership: an adjacent ordinary result can have identical text.

3. **Live/history parity via shared constructor** — `tool_transcript.rs::tool_completed_to_transcript_items` extracts from the untruncated Markdown template when provided, otherwise falls back to full output. Main/child live events and history rebuild (`lifecycle.rs`) delegate to this helper. Preview regression fixtures must put links outside both the terminal-sized head and the non-TTY default tail (75 lines); placing them at the end doesn't prove truncation in CI.

4. **`ToolResultMarkdown` is non-navigable by design** — `types.rs:1003-1007` excludes it from `is_navigable()`. Keyboard focus goes to the preceding `ToolCall`; link rows provide URL visibility and selection.

5. **Intermediate assistant text closes at tool boundaries** — `assistant_transcript.rs` projects links from the complete streamed Markdown before tool rows, thoughts, source changes and turn end. `Started`/`Blocked` end the model response and retire its final-replacement target. Notices, thoughts and child source changes close aggregation but preserve the parent's canonical `Final` target. `streamed_text_idx` tracks the displayed source separately from `main_streamed_text_idx`. Refresh only the contiguous owned link block and rebase focus, selection anchor and tracked stream indices; surviving URLs retain their targets when a canonical final changes link order. Direct cancellation and task-error handlers must close the stream before resetting trackers; event preprocessing doesn't cover those calls. Actual `ThoughtText` stays plain text, with no link extraction.

6. **Web links are OSC 8 hyperlinks, carried in `underline_color`** — `hyperlink.rs::web_link_style` registers an `http` or `https` target and returns a style whose `underline_color` is its ID; `HyperlinkBackend` turns the ID back into an escape sequence as cells are drawn. The TUI can't use `underline_color` for anything else. Other schemes, paths, targets with control characters and targets over 2083 bytes (as given or encoded) get no hyperlink. A popup drawn over the transcript must render `Clear` first, or its cells keep the link underneath.

7. **Resolve the target before wrapping** — each wrapped row links to whatever its spans carry, so the complete target must be in the style before `hard_wrap_long_url` or a table layout splits the text. `SplitUrl` learns the target of a bare URL only when the URL ends, so `finish_split_url` patches the URL's spans at that point, while they're still in `active_spans`. The registry never drops an entry. `extract_markdown_links` therefore registers nothing, and streaming text (`render_streaming_markdown`) leaves a bare URL unlinked until whitespace follows it or the message is complete, and a reference link (`[text][ref]`) until the message is complete; otherwise every chunk would register another prefix of the URL, and a click could open one. Tool approval dialogs show text the model wrote, where a label could hide its target, so they use `render_unlinked_markdown`: no hyperlinks, and nothing registered.

8. **`→` rows show the whole URL** — `render_markdown_link` fills each row and continues at column 0 (no truncation, indentation or word breaks), so terminals that detect URLs in the text see all of it. In the document viewer these rows ignore the margins, and the scrollbar leaves out every cell they take (`ScrollState::render_in_areas` with content that includes the scrollbar's column). They can be taller than the screen, so views call `ScrollState::lay_out` with the exact height of every entry before rendering; heights learned while rendering cover only what was drawn. Heights are `u16`, so a single row shows at most 65,535 lines; the rest of it is cut off.

See tests in `clickable_links_tests.rs` and its `documents.rs`, `hyperlink/tests/escape_bytes/markdown.rs`, `markdown_link_accessibility_tests.rs`, `intermediate_assistant_links.rs` and `subagent_session_tests.rs`.


### TUI tool-call row in-place updates

Live tool progress updates (`ToolEvent::Update`) mutate the active `TranscriptItem::ToolCall` row in-place instead of appending detached `StatusLine` items. Shared reducer logic in `crates/harnx-tui/src/tool_render.rs` (`apply_tool_event_update`, `complete_tool_call`, `fail_tool_call`) handles both main transcript (`agent_events.rs`) and subagent child transcripts (`subagent_transcript.rs`).

Key invariants (verified by `test_inplace_tool_call_update_sequence`, `test_tool_update_fallback_late_update_after_completed_ignored`, and related tests in `tool_live_updates_tests.rs`):

1. **Late update rejection** — `apply_tool_update` checks `final_elapsed_ms.is_some()` and returns `false` if set. Updates after completion/failed state are ignored, preventing stale late arrivals from corrupting a frozen row.

2. **Terminal status guard** — `apply_tool_update` rejects `ToolStatus::Completed` and `ToolStatus::Failed` in the patch. Only `complete_tool_call` and `fail_tool_call` can set terminal status, ensuring timer freeze, cache invalidation, and result item attachment happen atomically.

3. **Fallback synthesis uses `"tool"` sentinel** — when `apply_tool_event_update` finds no matching running row, it synthesizes a minimal row with `tool_name: "tool"`. This prevents duplicate title rendering (P-DUPTITLE): the renderer suppresses the title suffix when `tool_name == title`.

4. **Render cache bypass for running tools** — running rows (`final_elapsed_ms.is_none()`) bypass `rendered_cache` on every render pass to show ticking timer and spinner frame updates. Only completed rows (`!is_running`) populate the cache.

### TUI tool-call run folding

Consecutive tool calls that share a coalescing key (repeated `*_session_wait` on one prompt, issue #3483) render as one row. `crates/harnx-tui/src/tool_fold.rs` classifies the transcript for `harnx_core::coalesce::fold_runs` on every render; `app.transcript` keeps every call, so seq numbers, delete and rewind still address real log items.

- **Key source.** Live rows take `coalesce_key` from `ToolEvent::Started`. History rows (`lifecycle.rs`) copy the key persisted on the call's `ToolResult`; the TUI never recomputes it.
- **Ownership is explicit.** `ToolResultMarkdown`, `ToolFailure` (what `ToolEvent::Failed` now produces) and `SubAgentSession` carry the `tool_call_id` they belong to, so a late or out-of-order result stays with its own call. A `SubAgentSession` without one falls back to `progress.snapshot.tool_call_id`; a live child row moves to the end of the newest watching call's block when a later call (the next `session_wait`, or a wait after a timed-out `session_prompt`) reports progress, so within the folded run it and the child's reply render after the folded row, as the history rebuild places them. A late snapshot from an earlier call never pulls it back up (`subagent_rows.rs::update_invocation`). A settled row still moves when a later wait on the same child reports its terminal snapshot. The launcher is different: live, its status row has moved down to the waits, while a reload rebuilds one status row per result that names the child, so the `session_send` or `session_prompt` that started the child keeps its own row (`launcher_then_waits_fold_alike_but_place_the_launcher_row_differently` pins this). Each call keeps its own reply (`subagent_sessions.rs::reply_position`): the reply goes before the status row when that call owns the row, otherwise at the end of the call's own block, so an earlier wait settling late never replaces the later wait's reply. A `MarkdownLink` takes the owner of the row it follows.
- **What splits a run.** Assistant text, runtime notes, user rows, unkeyed calls (including blocked/refused calls) and rows with no owner. `ThoughtText` is neutral: it doesn't split a run and stays visible.
- **What renders.** A run of N > 1 shows the latest member's own row with a magenta ` ×N`, followed by that member's owned rows. Earlier members and their owned rows render at zero height and aren't navigable (`TranscriptFold::is_navigable`), so Up/Down, scroll-to-focus and the browsing footer count skip them. Folded rows bypass the render cache because the marker changes as the run grows.
- **Detail view.** Opening the folded row lists every member as `── call i of N ──` with that call's own rows.
- **Actions.** Focus sits on the latest member's row, so rewind and delete target its seq. When a run grows while browsing, `Tui::refold_transcript` (run once per frame and at the start of every browsing key) moves a focus or selection anchor on a now-hidden row to the folded row. The root detail view also refolds when it draws and at the start of each of its keys, because under a pending interaction it renders alone and the main transcript frame never runs. A range selection lists a folded run once.
- **Scope.** Only the root transcript folds. A monitored child-session view (`subagent_transcript.rs`) renders every call unfolded.

Tests: `tool_fold/tests.rs` (classification) and `tests/tool_fold_tests.rs` (snapshots, navigation, detail, rewind/delete).

### Sub-agent rows after a transcript rebuild

A rebuild (compaction, session switch, turn boundary) replaces live rows with rows built from the session log, and must link each call to the same child the live events did.

- **Unsuccessful calls.** Only a successful result has a top-level `sub_agent` marker. A failed or interrupted call names its child in `partial_result.sub_agent`, so `subagent_rebuild.rs::unsuccessful_subagent_item` adds a `Failed` or `Cancelled` row after the call's error. The child's monitor doesn't repaint that row (`subagent_transcript.rs::update_row`): the child's log can be empty or hold a later prompt that succeeded.
- **Restored rows have no invocation.** A marker names the child session, not the prompt. The first progress snapshot from the owning call claims the row (`subagent_rows.rs::claim_restored_row`) instead of adding a second one.
- **Running calls have no row.** Their next heartbeat opens one again, so a new row doesn't mean a new prompt. `MonitoredSessionState::invocation_starts` survives the rebuild, and `follow_if_newer` moves the child's monitor only to a prompt that started later.

Tests: `tests/subagent_session_tests/rebuild.rs`.

### Tool confirmation modal ordering and delivery

Worker-side tool-use confirmation — a middleware `confirm` interaction after durable suspension, or a saved legacy approval from a pre-middleware session — opens the TUI modal. A message-bearing decision queues the optional user message via a durable JetStream append, and the decision reply is sent only after that append commits.

Key invariants (verified by `tool_confirmation_waits_for_commit_and_uses_captured_origin`, `whitespace_confirmation_message_resolves_without_enqueue`, `tool_confirmation_enqueue_failure_keeps_reply_and_draft_for_retry`, and `stale_tool_confirmation_enqueue_completion_cannot_resolve_reply` in `crates/harnx-tui/src/tests.rs`):

1. **Order-barrier** — `submit_tool_confirm` (`harnx-tui/src/tool_confirmation.rs`) resolves the reply only on `ConfirmationEnqueueResult::Committed`; the worker receives the decision only after the message is durable. A stale enqueue completion for another modal cannot resolve the current reply.
2. **Origin capture** — modal state captures `(session_id, cluster)` at open; enqueue targets that origin, not the currently-active session.
3. **Idempotent dedup** — stable `submission_id` (UUID generated at modal open) becomes the appended row's message id and is reused on retry; duplicate appends under the same id are safe.
4. **Fail-closed paths** — append failure keeps modal open with draft; route closure, dismissal, and Ctrl+C all resolve false without enqueue. Ctrl+C and dismissal restore the modal draft to the main composer.

The 2-second keyboard-idle gate on approval (`TOOL_CONFIRM_IDLE_GATE` in `harnx-tui/src/tool_confirmation.rs`) resets on every keypress and paste into the message textarea. Ctrl+J is a newline fallback when Shift+Enter is unavailable.

### TUI printable-character keybindings with SHIFT-tolerant matching

Crossterm may report shifted printable characters (`<`, `>`, `G`) with `KeyModifiers::SHIFT` set on
some terminals. Binding these characters with strict `KeyModifiers::NONE` causes the match arm to
silently never fire.

Pattern for shift-sensitive char bindings:
```rust
(KeyCode::Char('g' | '<') | KeyCode::Home, KeyModifiers::NONE | KeyModifiers::SHIFT) => { ... }
```

Accept `NONE | SHIFT` on char arms (not CONTROL/ALT combinations). Home/End keycodes don't need
SHIFT tolerance — they're not char keys. See AgentPicker in `input_modal.rs` for the `||` guard variant,
and jump-key handlers in `detail_view.rs`/`input.rs`/`subagent_sessions.rs` for the or-pattern form.

### Agent and session pickers

`ModalState::AgentPicker` shows a `"Resume session:"` section above `"Or pick an agent"` when the query is empty and matching sessions exist, and both pickers mark matching rows with `◆` (`SESSION_MATCH_MARKER`). Key invariants:

1. **Shared tier-0 match rule and no-git-on-render boundary** — Both `SessionPicker` highlighting (`crates/harnx-tui/src/render.rs::session_row_label`) and resume suggestions use `harnx_runtime::config::session_matches_context` (tier 0 of `session_match_tier`: exact `working_directory` in `PickerMatchMode::Local`, or same primary repository and branch in either mode; repo-only and branch-only matches are excluded). `PickerSessions` (`crates/harnx-tui/src/lifecycle.rs`) carries the `PickerQueryContext` observed during listing into `ModalState::SessionPicker.match_context` so rendering never runs git; `LoadContexts` (`crates/harnx-tui/src/resume_candidates.rs`) observes at most once per `PickerMatchMode` per load.
2. **Route-based cluster identity** — `agents_by_cluster` resolves every picker entry through `Config::agent_route` (`crates/harnx-runtime/src/config/agent_ops_split.rs`), matching `use_agent_by_name`. Candidates join on `(cluster, stored agent, session id)` rather than display names, because default-cluster remote agents display bare while other clusters carry `@cluster` and session IDs are unique only per `(agent, cluster)`. Match mode per candidate follows `route.remote` so resume suggestions agree with `SessionPicker`.
3. **Single row mapping and selection stability** — `ModalState::agent_picker_rows` / `agent_picker_index` (`crates/harnx-tui/src/types.rs`) is the sole mapping between display rows and `AgentPickerItem` identities (headers skipped; resume section hidden while `query` is non-empty). Once `resume.touched` is set (navigation, query edit, or accept) or any `Resume` row is already highlighted—including by initial auto-select—`apply_resume_candidates` keeps the highlighted item by identity across later cluster arrivals, and `merge_candidates` preserves a selected `Resume` row past `RESUME_LIMIT` (5) by evicting the oldest unselected candidate.
4. **Fenced background loads and test gating** — `spawn_resume_load` lists distinct routed clusters concurrently, fenced by `resume_load_seq` + `supersede_abort_slot`, and `retire_resume_load` cancels in-flight tasks when the picker closes or transitions to `SessionPicker`. Under `cfg(test)`, `spawn_resume_load` skips real listing unless `resume_load_override` is set so tests never implicitly touch `__local__`. Tests asserting cancellation on `tokio::select!`-aborted mock listings count completion via a drop guard (`EndGuard` / `LoadProbe::ended()` in `crates/harnx-tui/src/tests/resume_section_tests.rs`) and wait on observed state rather than sleeping.
5. **One-step activation and failure fallbacks** — `accept_resume_candidate` and `accept_session_picker` (`crates/harnx-tui/src/input_modal.rs`) share `finish_picker_session_switch` for post-switch cleanup and transcript reconciliation against `picker_origin()`. If `use_agent_by_name` fails, `AgentPicker` stays open with the error in `ListModalOpts.notice` (pinned above scrolled rows, cleared on the next move, edit, or accept). If `use_session` fails after agent activation, `SessionPicker` opens with the pre-switch origin and `picker_activation_error` tagged by `picker_incarnation` so refreshes preserve the error until the picker closes or accepts a row.
6. **Active agent checks must include `remote_agent`** — `Config::set_remote_agent` (`crates/harnx-runtime/src/config/agent_ops_split.rs`) intentionally clears `cfg.agent` (`None`) and sets `cfg.remote_agent` for both explicit `agent@cluster` selections and cluster-routed (`NatsRouting::Cluster`) remote agents. TUI picker, submit-gate (`Tui::check_picker_modal` in `crates/harnx-tui/src/input_modal.rs`), command-follow-up, and cancel checks must inspect `cfg.active_agent_ref()` instead of `cfg.agent`, reserving `cfg.agent` for local-definition-only features such as conversation starters. Verified by the `idle_enter_*` tests in `crates/harnx-tui/src/tests/agent_display.rs`.
