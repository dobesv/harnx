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

2. **Wire protocol constraint** — orcatui rejects JSON `"failed"` in OSC 9999 payloads. Error state
   uses `"interrupted"` for compatibility: `{"state":"interrupted"}`. ConEmu progress (OSC 9;4) uses
   state=2 (red bar).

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

Markdown links in tool bodies and results are extracted into `TranscriptItem::MarkdownLink` rows for keyboard accessibility. Key invariants:

1. **Call-owned links sit between body and result** — `detail_view.rs:323-330` skips `MarkdownLink` items when pairing a `ToolCall` with its result. Updates must not assume `index+1` is the result.

2. **Reply+link blocks are atomic and owned** — `subagent_sessions.rs::insert_reply_before_status_row` splices `ToolResultMarkdown` followed by its `MarkdownLink` rows in a single operation. Re-delivery replaces only rows tagged with the same session key and invocation in `subagent_reply_owner`. Text equality isn't ownership: an adjacent ordinary result can have identical text.

3. **Live/history parity via shared constructor** — `tool_transcript.rs::tool_completed_to_transcript_items` extracts from the untruncated Markdown template when provided, otherwise falls back to full output. Main/child live events and history rebuild (`lifecycle.rs`) delegate to this helper. Preview regression fixtures must put links outside both the terminal-sized head and the non-TTY default tail (75 lines); placing them at the end doesn't prove truncation in CI.

4. **`ToolResultMarkdown` is non-navigable by design** — `types.rs:1003-1007` excludes it from `is_navigable()`. Keyboard focus goes to the preceding `ToolCall`; link rows provide URL visibility and selection.

5. **Intermediate assistant text closes at tool boundaries** — `assistant_transcript.rs` projects links from the complete streamed Markdown before tool rows, thoughts, source changes and turn end. `Started`/`Blocked` end the model response and retire its final-replacement target. Notices, thoughts and child source changes close aggregation but preserve the parent's canonical `Final` target. `streamed_text_idx` tracks the displayed source separately from `main_streamed_text_idx`. Refresh only the contiguous owned link block and rebase focus, selection anchor and tracked stream indices; surviving URLs retain their targets when a canonical final changes link order. Direct cancellation and task-error handlers must close the stream before resetting trackers; event preprocessing doesn't cover those calls. Actual `ThoughtText` stays plain text, with no link extraction.

See tests in `markdown_link_accessibility_tests.rs`, `intermediate_assistant_links.rs` and `subagent_session_tests.rs`.


### TUI tool-call row in-place updates

Live tool progress updates (`ToolEvent::Update`) mutate the active `TranscriptItem::ToolCall` row in-place instead of appending detached `StatusLine` items. Shared reducer logic in `crates/harnx-tui/src/tool_render.rs` (`apply_tool_event_update`, `complete_tool_call`, `fail_tool_call`) handles both main transcript (`agent_events.rs`) and subagent child transcripts (`subagent_transcript.rs`).

Key invariants (verified by `test_inplace_tool_call_update_sequence`, `test_tool_update_fallback_late_update_after_completed_ignored`, and related tests in `tool_live_updates_tests.rs`):

1. **Late update rejection** — `apply_tool_update` checks `final_elapsed_ms.is_some()` and returns `false` if set. Updates after completion/failed state are ignored, preventing stale late arrivals from corrupting a frozen row.

2. **Terminal status guard** — `apply_tool_update` rejects `ToolStatus::Completed` and `ToolStatus::Failed` in the patch. Only `complete_tool_call` and `fail_tool_call` can set terminal status, ensuring timer freeze, cache invalidation, and result item attachment happen atomically.

3. **Fallback synthesis uses `"tool"` sentinel** — when `apply_tool_event_update` finds no matching running row, it synthesizes a minimal row with `tool_name: "tool"`. This prevents duplicate title rendering (P-DUPTITLE): the renderer suppresses the title suffix when `tool_name == title`.

4. **Render cache bypass for running tools** — running rows (`final_elapsed_ms.is_none()`) bypass `rendered_cache` on every render pass to show ticking timer and spinner frame updates. Only completed rows (`!is_running`) populate the cache.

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
