# Sub-agents and async delegation

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Create child sessions, send work, wait for results, and stream progress.

## Sub-Agents & Agent Delegation

Harnx supports agent delegation, allowing a parent agent to run nested sub-agents for specialized tasks (such as code analysis, research, or execution planning).

### NATS-Based Session Model

Sub-agents in Harnx execute as standard NATS agent sessions (`NatsSession`). ACP (Agent Client Protocol) and its stdio child process architecture have been removed.

- **Markdown-only agent definitions**: Agents are defined solely by Markdown files with YAML front-matter in `<config-dir>/agents/*.md` (or package agents). ACP server configuration (`acp_servers/*.yaml`) and ACP stdio child processes no longer exist.
- **Auto-registered toolsets**: For every configured agent, the worker daemon registers a NATS-backed 6-tool toolset. Each registration advertises the raw names `session_new`, `session_prompt`, `session_send`, `session_wait`, `session_load`, and `session_cancel`; the provider exposes them to agents with an agent-relative prefix:
  - `{agent}_session_new`: Creates a new sub-agent session and returns its initial response along with session metadata. Accepts an optional `metadata` object (see [Child-Session Metadata Writes](#child-session-metadata-writes)) that lands in the session's first canonical metadata record.
  - `{agent}_session_prompt`: Sends a prompt message (`message`, optional `attachments`, optional `session_id`, optional `timeout_secs`, optional `metadata`) to a sub-agent session, returning the sub-agent's final response text or a synthesized termination result. `attachments` is a list of `cid:` attachment URLs passed to the sub-agent; repeated URLs are ignored. The parent session ID is propagated internally.
  - `{agent}_session_send`: Asynchronously dispatches a prompt (`message`, optional `attachments`, optional `session_id`, optional `timeout_secs`, optional `wait`, optional `metadata`) and returns a durable `{session_id, prompt_id}` handle immediately instead of waiting for the child to finish. Omit `wait` (or pass `null`) for dispatch-only; pass `wait: {}` (240 seconds) or `wait: {seconds: N}` or `wait: {forever: true}` for a soft observation window.
  - `{agent}_session_wait`: Soft-waits on a previously dispatched prompt (`session_id`, `prompt_id`, and top-level `seconds` (1 to 240, default 240) or `forever: true`, plus optional `include_partial`). A settled prompt returns the child's final reply as `response`; a running one returns a short `activity` sample. Repeated waits recover the same result and never consume it. The wait never cancels the child or extends its execution deadline.
  - `{agent}_session_load`: Reads a bounded, filterable page of prior event history for an existing sub-agent session log. Also returns the child's current safe metadata projection (`metadata`) and accepts `include_variables: true` for opt-in bounded stored-variable previews (see [Child-Session Metadata Reads](#child-session-metadata-reads)). Omitted or truncated material can be recovered with continuation metadata; loading never resumes, activates, or repairs a session.
  - `{agent}_session_cancel`: Cancels an in-flight prompt on a sub-agent session.
- **Route-aware execution**: On persistent clusters, sub-agent turns use the
  cluster-shared JetStream work queue (`WORK_NOTIFY_<cluster>`) and may run on
  any available worker. A frontend-owned local worker targets nested
  activations back to its own worker ID. Distributed `harnx_leases` still
  ensure exactly one active holder per session in either topology.
- **Lease-backed liveness**: `session_new` and `session_prompt` run synchronously from the
  parent agent's perspective without an implicit idle or elapsed-time deadline.
  The child worker renews its session lease independently of model and tool
  activity; if that worker disappears without writing a durable result, the
  waiting session detects the expired lease and returns an error. Parent aborts
  and explicit `session_cancel` calls still cancel the child turn. TUI child
  rows also refresh durable history and sample the same lease, so a lost worker
  becomes failed instead of displaying a running spinner indefinitely.

### Child-Session Metadata Writes

`session_new`, `session_prompt`, and `session_send` accept an optional `metadata` object that
updates the child session's title, stored variables, and session properties. On a session being
created, all requested state lands in the first canonical metadata record. On an existing session,
title, variables, and properties apply together in one revision-guarded update **before** the
prompt is dispatched.

```json
{
  "message": "research the topic and report findings",
  "metadata": {
    "title": { "value": "Research: rust async", "manual": true },
    "variables": [
      { "name": "topic", "value": "rust" },
      { "name": "phase", "value": "draft" }
    ],
    "properties": { "set": [{ "name": "customer", "value": "acme" }] }
  }
}
```

Semantics and limits:

- **Strict object.** Only `title`, `variables`, and `properties` are accepted. Execution
  overrides, raw extensions, unknown fields, and read-only identity or internal properties (such as
  `user_id`, `user_principals`, and `_experiment`) are rejected before anything is reserved, created, or
  mutated — an invalid update dispatches no prompt. New child sessions inherit their trusted parent's
  assigned experiment cohort at creation; existing children and creation retries keep their own state
  (see [Sub-Agent Inheritance and Agent Handoffs](experiments.md#sub-agent-inheritance-and-agent-handoffs)).
- **Title.** `value` is stored trimmed; a null or blank value clears the title and its manual
  flag. `manual` defaults to false; pass `true` to stop a later automatic title replacement from
  overwriting it.
- **Variables are stored overrides, replaced wholesale.** `variables` is a list of
  `{name, value}` strings, each name at most once; a repeated name is a recoverable error and
  dispatches no prompt. An omitted `variables` field preserves the stored variables; a supplied
  list replaces them entirely, and `[]` clears them. The older `{name: value}` map form is still
  accepted on input but not advertised. Values are stored as given, never truncated. These are
  the stored overrides, not worker-resolved defaults; a child that is already running a turn does
  not reload them mid-turn (no live-reload guarantee).
- **Properties** follow the same names, values, inheritance flags, and limits as the child's own
  property write. `clear` runs first, then `set`, then `remove_labels`, then `add_labels`.
  `web_session_url` is writable under the existing rules and is never inherited.
- **Replay safety, not transactions.** The metadata update and the prompt admission are not
  transactional: a dispatch failure after a successful update leaves the update in place.
  Retries are idempotent — an update that already holds is not re-applied, and a replayed call
  never resets metadata the child edited after the original update. If the session moved on and
  the requested update conflicts, the call returns a recoverable conflict and dispatches nothing.
  A call that cannot write its durable invocation checkpoint (no durable invocation identity)
  fails before any mutation. The caller's trusted context and the saved checkpoint's scope are
  validated first as well: a call with a missing or malformed inherited run context, or one
  replaying a checkpoint whose storage/cluster scope no longer matches this worker's route,
  fails before any metadata write or guard pin. (Issue #2970)

### Child-Session Metadata Reads

`session_load` returns the child's **current** metadata as a safe `metadata` field next to the
transcript page: identity (`session_id`, `agent`, `created_at`), `title`, session `properties`
(including `_experiment` and the recorded `web_session_url`, returned whole or omitted — never clipped into a
misleading link), and `observed_repositories`. Raw execution extensions, overrides, and
worker-resolved defaults are never disclosed. The read happens only after namespace and
prompt-binding validation, and it is pure: loading never creates, activates, resumes, or repairs
the child, and a child edit made after the prompt being inspected still shows up — metadata is
current session state, not a snapshot of that prompt's turn. (Because `metadata` is bounded by
`min(4096 bytes, read.max_output_bytes / 4)`, a larger `read.max_output_bytes` helps only when the
budget is below 16384 bytes, so its quarter is under the 4096-byte cap; the default 131072-byte
budget already reaches the cap. If `properties._experiment` is still omitted due to truncation, read
it with `harnx info session <agent-name> <session-id> --format json` instead.)

Variables are **opt-in**: by default no variable values or previews appear. Pass
`include_variables: true` to get `metadata.variables`, a key-sorted object of bounded previews
(at most eight entries; entries whose names cannot fit are omitted whole):

```json
{
  "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
  "metadata": {
    "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
    "agent": "researcher",
    "title": "Research: rust async",
    "created_at": "2026-11-26T18:20:12Z",
    "properties": { "customer": { "value": "acme" } },
    "observed_repositories": [],
    "variables": {
      "research_notes": {
        "head": "…first bytes…",
        "tail": "…last bytes…",
        "total_bytes": 51000,
        "omitted_bytes": 50748
      }
    },
    "variables_summary": { "total": 12, "returned": 8, "omitted": 4 },
    "truncated": true
  }
}
```

Semantics and limits:

- **A missing record is `metadata: null`**, distinct from a broker failure, which is an error.
- **Previews, not values.** Each preview reports the original UTF-8 `total_bytes`/`omitted_bytes`;
  the combined `head`/`tail` content is capped at 256 escaped JSON bytes. A complete value has
  `omitted_bytes: 0` and an empty `tail`. Previews are display-only and are not a write-back map.
- **Budget discipline.** The whole `metadata` field is capped at `min(4096 bytes, total read
  budget / 4)`. Fitting measures the actual compact serialized JSON; when the projection cannot
  fit it degrades to `metadata: {"truncated": true}` and is finally omitted entirely. A
  progressing page is preferred over optional metadata: metadata and optional progress are
  reduced or dropped before the page stalls or overflows `read.max_output_bytes`, and the same
  read window is refitted without consuming a cursor. Only when the mandatory identity alone
  leaves no room for usable content does the load return a recoverable error asking for a larger
  `read.max_output_bytes`. `truncated` here is the metadata's own indicator and is independent of
  the transcript page's `truncated`/`omitted_ranges`.
- **Stored overrides only.** The previews show the stored variables (the list written through the
  `metadata` argument), not worker-resolved defaults or `path:` values. `include_variables`
  controls exposure and output size, not authorization: any caller with namespace access to
  `session_load` may request it. (Issue #2970)

### Sub-Agent Tool Result Marker

When `{agent}_session_new` or `{agent}_session_prompt` completes, the tool returns a JSON object containing the sub-agent response text, the existing structured identification marker (`sub_agent`), and the invocation's terminal progress snapshot (`sub_agent_progress`). A settled `{agent}_session_wait` — and a `{agent}_session_send` whose soft wait covered the child's settlement — returns the same marker pair next to the durable status fields and the final reply as `response`. Repeated waits recover the same result.

```json
{
  "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
  "response": "Analysis complete. Here are the findings...",
  "sub_agent": {
    "agent": "researcher",
    "session_id": "01948a3f-7b1c-7123-8901-abcdef123456"
  },
  "sub_agent_progress": {
    "invocation_id": "8aa9a68a-034e-4df3-a9cf-6db978644f30",
    "agent": "researcher",
    "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
    "status": "done",
    "elapsed_ms": 12430,
    "usage": {
      "input_tokens": 1480,
      "output_tokens": 392,
      "cached_tokens": 960
    },
    "tool_call_count": 3
  }
}
```

### Bounded synchronous replies and history recovery

Completed `session_new` and `session_prompt` results fit 131,072 serialized JSON
bytes, including metadata, escaping and truncation guidance. Fitting results are
unchanged. Oversized replies keep a UTF-8 prefix in `response` and add
`response_truncated: true` and `response_truncation_hint`. Session identity,
title, progress and optional `termination` stay unchanged; the durable child
response is never edited. Model and script callers receive the same valid JSON
value, with no new attachment storage path.

For an omitted **normal child reply**, call the target's `session_load` using
only the exact returned `session_id`:

```json
{"session_id": "<returned session_id>"}
```

Follow its `next_index` with `read.index_min` to page history. For an oversized
event, use `omitted_ranges[].entry_index` and `start` as `read.entry_index` and
`read.byte_offset`, then follow the returned continuation. A normal completed
synchronous result has no top-level `prompt_id`. Do not use
`sub_agent_progress.invocation_id` as one. History contains the original child
messages, including text outside the returned response prefix.

Timeout, budget, repetition and compaction-limit stops can synthesize response text. Its display
is bounded too, but that exact generated string is not promised in history;
inspect the unchanged `termination` fields and the child's actual history.

If metadata plus required truncation fields cannot fit even with an empty
response, the tool returns a bounded recoverable error saying the **child turn
has completed**. Inspect history before retrying; don't rerun the turn to obtain
its result. The diagnostic includes the actual `session_id` and `session_load`
route when they fit, otherwise a fixed identity-free message. It reserves space
for the engine's optional journaled `partial_result`. An identity that cannot
fit even the minimum result is rejected before metadata writes or dispatch.
Blocked results and ordinary failure/no-final-response errors keep their
existing shape and behavior; blocked interaction bounding is separate.

The `sub_agent` marker keeps its original wire shape and carries the exact
`AgentSource` identity (`agent`, `session_id`). `sub_agent_progress` lets
clients restore terminal metrics from durable session history. Metrics are
scoped to one delegation invocation, even when several invocations reuse the
same child session. Token usage accumulates every model call made directly by
that child; tool count includes tools started directly by it. Nested agents'
model and tool events stay on their own progress rows and are not double
counted in the parent invocation.

Two boundary behaviors are worth knowing. Live progress rows for dispatched
children exist only while the parent's process runs: reopening a parent
session after a restart shows no row for a still-running child until a
`session_wait` observes it again (the settled wait result carries the terminal
summary for replay). And live progress reaches the TUI between parent turns,
but the web and ACP frontends subscribe per turn, so they show dispatched
children's progress only while a parent turn is active.

If the call does not succeed, because the child's turn fails, the tool server
is lost, the parent is interrupted, or a worker restart loses the response, its
error output carries the child's identity as a `partial_result`:

```json
{
  "is_error": true,
  "error": "tool server unavailable: ...",
  "partial_result": {
    "session_id": "01948a3f-7b1c-7123-8901-abcdef123456",
    "sub_agent": {
      "agent": "researcher",
      "session_id": "01948a3f-7b1c-7123-8901-abcdef123456"
    }
  }
}
```

The parent can inspect that session or prompt it again.

### Async Delegation: send, wait, and bounded load

`{agent}_session_send` and `{agent}_session_wait` add an asynchronous delegation flow on top of the
synchronous `{agent}_session_prompt`. `{agent}_session_prompt` remains a fully supported API with
unchanged arguments and cancellation behavior. Completed replies use the
[bounded response contract](#bounded-synchronous-replies-and-history-recovery) above.

**Preferred use.** When you do not need the child's reply to continue your own turn immediately,
send with an explicit soft wait and leave the hard execution policy inherited:

```json
{"message": "research the topic and report findings", "wait": {}}
```

- Newly admitted `session_send` work is detached from the parent invocation. Parent cancellation or failure,
  including cancellation during send's inline wait or server restart recovery, doesn't stop
  the child or prevent worker resumes. Cancelling a `session_send` or `session_wait` tool call
  stops observation only. Explicit `session_cancel` and inherited hard deadlines still stop
  the child. Synchronous `session_new` and `session_prompt` children still stop when their parent is cancelled.
  Messages joined to an existing invocation keep that invocation's admission policy.
  In a mixed-version deployment, an older worker that resumes a detached child after its parent
  stopped still cancels it, so the guarantee holds once every worker runs the new version.
- The wait is an observation budget only, never execution time. `seconds` is 1 to 240 and defaults to 240, or pass `forever: true`; it never cancels the child or extends its deadline.
- Any caller with access to an agent's `session_wait` or `session_load` can observe a known session and prompt in that agent's namespace, even when another caller sent the prompt. Dispatch replay still requires the original caller's identity.
- A wait that returns `stopped_by: "new_message"` ended because a new message arrived for the caller; read it before waiting again. `stopped_by: "caller_deadline"` means the caller's own run deadline is near; report what you have instead of waiting again.
- `timeout_secs` on send still means the hard child execution allowance. Omit it and let the
  target agent's configured policy (or the inherited run deadline) govern; do not invent a
  shortened run limit. Inherited deadlines can shorten the effective allowance, but the caller
  never widens it.
- The send result is a durable handle: `session_id` + `prompt_id`, plus `dispatch`
  (`confirmed`/`unconfirmed`), `status` and `terminal`. Keep the handle; every later wait and
  load keys off it.
- A wait that sees the prompt settle returns the child's final reply as `response`, with
  thinking stripped, the same text `session_prompt` returns. A `failed` turn also carries the
  worker's error as `failure`. A reply too long for the 128 KiB result is cut short and marked
  `response_truncated: true`; read the rest with `{agent}_session_load`.
- A wait that ends while the child is still `pending` or `blocked` returns `activity`: the
  child's tool call count, token usage and title, plus `latest`, its most recent tool step
  (the first 300 bytes of its narration and up to four calls with trimmed arguments). It never
  includes the child's transcript or thinking. Pass `include_partial: false` to leave it out.

**Workflows with the handle:**

- **Dispatch-only**: omit `wait` entirely to return immediately after the prompt is durably
  queued. Do something else, then observe.
- **Re-wait**: if the wait expires (`wait_expired: true`, still `pending`), call
  `{agent}_session_wait` again with the same handle, passing `seconds` or `forever: true` at the top level. Repeated waits recover
  the same result and never consume it; the child was never cancelled by the expiry.
- **Poll**: check status without waiting with `{agent}_session_load` and `prompt_id`; it returns `status` and `terminal` immediately. For bash processes use `bash_status`.
- **Inspect**: `{agent}_session_load` returns a bounded page of the child's session log
  (default limit 100 events, 131072 output bytes; per-event preview 250 head lines
  and 750 tail lines; `max_output_bytes` range 1024–307200). Page forward by passing the returned
  `next_index` as `read.index_min` on the next call,
  or recover a single oversized event with the `read` object's `entry_index` + `byte_offset`
  continuation. Earlier unbounded whole-log loads are intentionally gone: a default load can
  no longer flood the parent's context.
- **Cancel**: `{agent}_session_cancel` with the child's `session_id` stops the in-flight child,
  where that tool is available to the caller. Soft wait expiry alone never does.

Only durable terminal evidence reports `completed`, `failed`, `cancelled`, or `timed_out`; a
pending approval reads as nonterminal `blocked`, and an elapsed deadline without terminal
evidence is never reported as success. An async receipt or a soft expiry is a tool result, not
child progress: dispatch and completion are distinct, and completion only ever surfaces from
the child's own durable state.

### Live Event Streaming for User Interfaces

Because sub-agents run as standard NATS agent sessions, their execution events (LLM streaming chunks, tool invocations, notices) publish in real time to NATS:

```
sessions.{session_id}.events
```

Client interfaces can attach to a child session's stream to render activity
live. The TUI inserts a compact selectable child row with an animated running
spinner, locally advancing elapsed time, separate input/output/cached-token
counts, and tool-call count. It freezes elapsed time at completion and opens
the child's full transcript when the row receives focus. Nested rows can be
used to drill into grandchildren; press `Esc` to return one level. The Web UI
renders the same metrics under the parent assistant message, restores completed
rows from session history, and retains navigation into the child session.
Child output remains in the child transcript rather than being rendered inline
in the parent. TUI status rows stay beside the originating tool call and its
reply, including when recovered completion snapshots arrive after later
activity. Reopening a compacted session keeps archived calls and their status
rows hidden; a child view that was already open still receives terminal metrics.

Interfaces learn about a delegation from `TurnEvent::SubAgentProgress` events on
the parent session's stream (`sessions.{parent_session_id}.events`). The first
is a running snapshot published as soon as the child session is bound. More
follow whenever tokens or the tool count change, every 10 seconds as a
heartbeat, and once more with `done` or `failed` status at termination. These
snapshots carry the same fields as the durable `sub_agent_progress` result
above, plus `tool_call_id`, the parent transcript's id for the call, so an
interface that reloaded the parent can place a running child under the message
that started it. Raw child transcript events are not forwarded to the parent
stream.

### Passing Attachments to Sub-Agents

When delegating tasks using `{agent}_session_prompt`, callers can pass an optional `attachments` array of canonical `cid:` URLs (`cid:media:...` or `cid:plan:...`):

```json
{
  "message": "Review the plan and investigate the attached profile",
  "attachments": [
    "cid:media:pantheon%2Fatlas/armDRA/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    "cid:plan:pantheon%2Fatlas/armDRA/memory-leak-fix"
  ]
}
```

Harnx validates each URL before launching the sub-agent turn and drops duplicates. Image attachments resolve to native image content parts for the model. For text media and plan documents, Harnx appends pointer lines (`\nAttachment: <url>`) to the prompt text so the sub-agent can inspect them with `attachment_read`.

### Returning Files with Canonical cid: URLs

Agents and sub-agents should return canonical `cid:` URLs when producing files, reports, or plans:

1. **Create media attachments**: Call `attachment_create(content, mime_type, encoding?)` to store text payloads (markdown summaries, logs, JSON reports) in NATS Object Storage (`harnx_attachments`). For binary payloads, pass `encoding: "base64"`. For a file on disk, call `fs_create_attachment(path)` where the agent has it (see [Attaching a file](tools.md#attaching-a-file)). Each tool returns a canonical `cid:media:<agent>/<session-id>/<hash>` URL.
2. **Create or update plans**: Call `plans_add_plan`, `plans_add_task`, or `plans_add_note` to record structured planning items. The tools return and accept canonical `cid:plan:<agent>/<session-id>/<slug>` URLs.
3. **Return the URL**: Return the canonical `cid:` URL in the final response. Parent agents, sub-agents, or users can read the content with `attachment_read`, inspect it with `harnx dump attachment <url>`, or open it in the default system viewer with `harnx open attachment <url>`.
