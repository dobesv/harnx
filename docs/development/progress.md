# Tool progress protocol

[Documentation](../README.md) · [Contributor guide](README.md)

Implement patch merges, progress publication, and ACP or Web projection.

## Tool Progress Patch Semantics

`ToolUpdatePatch` and `ToolDisplayState` (`harnx-core/src/tool.rs:270-368`) implement pure merge:

- `None`/omitted = unchanged
- `Some(vec![])` for collections = clear
- Collections **replace** (never append)
- Usage snapshots **replace** (never sum)
- Terminal status (`Completed`, `Failed`) cannot be set by patches; runtime owns that truth

Surfaces (TUI/Web/CLI) and the ACP mapper must apply these semantics. Tests enforce terminal-status
guard (`display_state_terminal_status_ignored` in `tool.rs:1443`).

### `title` vs `markdown` in `ToolEvent::Update`

`title` is a concise activity label; `markdown` is rendered body content. Historical lesson `5960f7d0a`
(PR #418) split them after overloading caused confusion. Don't merge them.

### `call_tool_with_progress` is opt-in

`ToolProvider::call_tool_with_progress` (`harnx-core/src/tool.rs:243-253`) delegates to `call_tool_with_id`
by default. Provider decorators/wrappers that forward only legacy methods silently swallow updates.
Engine dispatch must call the `_with_progress` variant to enable progress.

### Tool-call ID assignment

Tool calls receive stable UUID IDs via `ensure_tool_call_ids` (`harnx-engine/src/tool.rs:201-207`) before
session transcript persistence and provider dispatch. The runtime calls the same helper. Empty or missing
IDs are replaced with fresh UUIDs; existing non-empty IDs are preserved. Legacy orphan repair assigns
IDs before cloning calls so recovery position matching remains valid.

### Progress emission and sink capture

`RuntimeToolProgress` (`harnx-engine/src/progress.rs`) coalesces rapid updates with a 250ms budget. First
meaningful update emits immediately; subsequent updates merge into pending state and flush after the
interval or synchronously in `finalize()`. Abort and terminal states reject later updates. The runtime
captures `current_agent_event_sink()` when building `emit_tool_update_fn` (`harnx-runtime/src/tool.rs:279-282`);
tools emitting from `tokio::spawn` see the originating turn sink, not a stale task-local or global fallback.

CLI sink rate-limits streamed tool-update notices (`TOOL_UPDATE_THROTTLE_MS = 2000` in `cli_event_sink.rs`)
and deduplicates on title. A notice prints only when the title changes and at least 2 seconds have passed
since the prior emission for that call. Entries initialize on `ToolEvent::Started`, clean up on terminal
events (`Completed`, `Failed`, `Blocked`) or `clear_tool_timers()` at turn end. The throttle is per-call,
not global, so concurrent tools emit independently. When a notice prints, `tool_update` breaks any active
stderr progress-line rewrite chain (see [Non-TUI stderr progress-line rewriting](rendering.md#non-tui-stderr-progress-line-rewriting)).

### Native toolset progress handle

`ToolInvocationContext.progress` (`harnx-toolset/src/lib.rs:196`) is a cloneable `ToolProgressHandle`
passed to `Toolset::invoke_with_context`. Defaults to a no-op sink when the request lacks the
`harnx:tool_progress` capability. Tools call `progress.update(patch)` to emit live state; the handle
is call-bound and safe to clone into spawned tasks. Implementations that forward only `Toolset::invoke`
will not receive the handle.

Bash command templates reach the handle through the script's stdout instead: a template that
declares `protocol: jsonl` writes `{"progress": {"title", "markdown"}}` lines there, and its stderr
becomes the tool result (`crates/harnx-bash-tools/README.md`, "Structured protocol"). The bash
toolset keeps the invocation context in a task-local, so code that needs the handle reads it
(`invocation_progress()`) before any `tokio::spawn`.

The server-side `ProgressPublisher` (`harnx-toolset-server/src/progress.rs`) coalesces on a 250ms
interval, mirroring the engine's `RuntimeToolProgress`. First update publishes promptly; subsequent
updates merge pending state; `finish()` yields the final bounded snapshot.

### Wire capability and producer bounds

Clients enable tool progress by including `CAPABILITY_TOOL_PROGRESS = "harnx:tool_progress"`
(`harnx-toolset/src/progress.rs:10`) in `ToolRequest.capabilities`. Absent capability: no NATS
progress messages publish, no `final_progress` snapshot attached.

Producer-side bounds are UTF-8-safe and enforced before publication
(`ToolProgressPatch::bounded()`):

- `TOOL_PROGRESS_MAX_STRING_BYTES = 4 KiB` — title, path-like fields
- `TOOL_PROGRESS_MAX_MARKDOWN_BYTES = 64 KiB` — rendered markdown body
- `TOOL_PROGRESS_MAX_LOCATIONS = 64` — location blocks
- `TOOL_PROGRESS_MAX_CONTENT_BLOCKS = 64` — structured content blocks
- `TOOL_PROGRESS_MAX_CONTENT_BYTES = 64 KiB` — aggregate serialized content
- `TOOL_PROGRESS_MAX_IMAGE_BYTES = 16 KiB` — single image data block

Terminal status values (`Completed`, `Failed`) are removed before publication; runtime owns terminal
truth. Tests verify: `terminal_status_is_removed_before_publication` (`progress.rs:390-396`).

### Final progress snapshot on ToolReply

`ToolReply.final_progress` (`harnx-toolset/src/lib.rs:381-382`) carries the last bounded snapshot
outside `result`, so it never enters model-facing tool output. Journal, reply cache, and replay
preserve the field. Fast completion (e.g., cache hit) still carries the snapshot because the
publisher flushes before awaiting the reply.

### Subagent progress projection into tool updates

`TurnEvent::SubAgentProgress` projects into `ToolCallUpdate` for ACP and Web clients, bridging
the legacy poll-based reporter with the shared tool-call rendering path. Key invariants:

1. **Correlation key** — Use `SubAgentProgress.tool_call_id` when present to key updates
   to the parent's transcript tool call. Fall back to `invocation_id` when absent for legacy
   and top-level events; never key on the child session.

2. **ACP status mapping** — `SubAgentProgressStatus` has six variants; ACP `ToolCallStatus`
   has four. Rich internal states (`Cancelling`, `Unconfirmed`) and child `Done` all map to
   `InProgress`. The parent tool call remains in progress until `ToolEvent::Completed` arrives.
   Only `Cancelled` and `Failed` map to `Failed`. ACP sink suppresses status on later progress
   patches for calls already completed or failed, while retaining title and usage updates. The guard
   lives in `AcpEventSink::emit`; AG-UI has no terminal guard because web cards rely on `props.status`
   and ignore projected status.

3. **Title format** — Projected title includes agent name, child title (if present), and compact
   usage: `@ {agent} — {child_title} — ({in}→{out})`. Zero usage omits the arrow suffix.

4. **Structured usage** — ACP has no native usage field; usage is placed in namespaced
   `_meta.harnx:usage` (`harnx-acp-server/src/event_map.rs:354-357`). Web also includes usage
   in the `tool_update` payload.

5. **Dual emission** — Web sink emits both legacy `sub_agent_progress` and projected `tool_update`
   custom SSE events, allowing incremental client migration. ACP emits only the projected
   `ToolCallUpdate`.

6. **Reporter cadence** — `SubagentProgressReporter` publishes a running snapshot as
   soon as it starts, then one per metric change and one per 10-second heartbeat
   (`SUBAGENT_PROGRESS_HEARTBEAT` in `subagent_toolset.rs`). The projection layer
   does not add throttling.

7. **Fields, not status variants** — `SubAgentProgressStatus` has no
   `#[serde(other)]`, so a new variant breaks every older reader decoding the
   live progress event or the persisted `sub_agent_progress`, and web drops the
   whole event. Extend `SubAgentProgress` with optional
   `#[serde(default, skip_serializing_if)]` fields instead
   (`pending_interaction`, #2744), and add the field to web's `subAgentNotes.ts`
   parser and `SubAgentNote` type too: that parser copies only known fields and
   silently drops the rest.

Implementation: `subagent_progress_to_update` in `event_map.rs:320-360` (ACP), and
`emit_subagent_progress_update` in `ag_ui.rs:578-610` (Web). Tests enforce status mapping
(`subagent_progress_preserves_internal_states`, `subagent_progress_done_keeps_parent_tool_in_progress`
in `event_map_tests.rs`; `subagent_progress_projected_status_mapping` in `ag_ui_subagent_tests.rs`).
