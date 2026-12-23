# History, compaction, and reasoning snapshots

[Documentation](../../../docs/README.md) · [harnx-serve](../README.md)

Page archived history and consume reasoning or compaction snapshots.

### History paging

Use `session/history` on the canonical session URL to browse a transcript window.
It doesn't append entries, admit prompts, mark the session read, or re-inject
archived messages into the model context. Authentication, agent visibility, and
session ownership checks are the same as `session/get`, including cached pages.

Initial params select exactly one window:

- `{ "before_compaction": 15, "limit": 2 }`: the view immediately before the
  `Compress` at physical sequence 15. Later edits and rewinds don't change this
  historical view. It starts with the previous compaction marker, if any.
- `{ "from_seq": 5, "to_seq": 14, "limit": 2 }`: inclusive sequence bounds within
  one window. Bounds must satisfy `0 < from_seq <= to_seq` and lie within the
  stored log's extent. Gaps and control-only ranges can return empty pages.
  A range crossing a compaction boundary is rejected; open each archive using
  `before_compaction` instead. A marker exactly at `from_seq` is included.

`limit` defaults to 100 and accepts 1–1000. It counts **logical groups**, not
physical log entries or AG-UI rows: one ordinary message, one marker, or one
complete tool round. A round can expand into an assistant call row and several
result rows, all on the same page. Selecting either half of a call/result pair
includes the entire round. Edited replacement rows sharing a physical sequence
keep their replay order and remain independently pageable. Pages are oldest-first.

Example result for `before_compaction: 15, limit: 2` using the shared fixture:

```json
{
  "jsonrpc": "2.0",
  "id": 8,
  "result": {
    "history_reasoning": {},
    "history_tool_coalesce": {},
    "history_runtime_notes": {},
    "history_snapshot": [
      {
        "role": "assistant",
        "id": "a0b1fe9f-c77c-568a-8ffc-7272dd4a5cc3",
        "content": "The session log stores tool calls and results separately. No messages were kept."
      },
      {
        "role": "user",
        "id": "3e3bc161-3752-5646-a160-c7da8062e7c0",
        "content": "Implement the shared transcript view and verify paging."
      }
    ],
    "compaction": {
      "message_id": "a0b1fe9f-c77c-568a-8ffc-7272dd4a5cc3",
      "compaction_seq": 5,
      "summary": "The session log stores tool calls and results separately. No messages were kept.",
      "from_seq": 1,
      "to_seq": 4,
      "kept_count": 0
    },
    "next_cursor": "<opaque cursor>",
    "prev_cursor": null,
    "earlier_compaction": 5
  }
}
```

`history_snapshot` uses the same AG-UI shape as `session/get`. `compaction` uses
[the same metadata](#compacted-history-snapshots) and is omitted on pages without
the synthetic marker. Match the marker by `compaction.message_id`, not an ID prefix.
`earlier_compaction` identifies the marker whose archive can be opened next and
is present on **every** page of this window, even if the marker isn't in the
selected range/page. It is `null` when there is no earlier marker. Here, call
`before_compaction: 5` to reach the original first prompt and reply.

Pass `next_cursor` or `prev_cursor` back without the original selector:

```json
{ "jsonrpc": "2.0", "id": 9, "method": "session/history", "params": { "cursor": "<opaque cursor>" } }
```

Cursors are session/cluster scoped and freeze the original raw-log boundary.
Appends, edits, and rewinds after that boundary don't move subsequent pages.
Keep cursors opaque. They aren't authorization tokens. Don't combine a cursor
with sequence selectors; if `limit` is supplied again it must equal the original
limit. Cursors are `null` at the first/last page boundary. Empty pages have both
cursors `null`. A bounded server cache avoids full-log reload/replay for sequential
pages; eviction or another server can rebuild the frozen page from the durable
log. Deleting/recreating the session invalidates its old cursors.

HTTP equivalent, with the same parameters as query strings:

```http
GET /v1/agents/plain/sessions/my-session/history?before_compaction=15&limit=2
Accept: application/json
```

HTTP success returns the bare `result` object above with `Cache-Control: private, no-store`. This is a new route;
`GET /v1/agents/:agent/sessions/:session` keeps its legacy message-array response.
HTTP errors use `{ "error": { "message": "...", "type": "invalid_request_error" } }`.
A missing or access-hidden agent adds a stable machine-readable discriminator:
`{ "error": { "message": "agent '<ref>' not found", "type": "invalid_request_error", "code": "agent_not_found" } }`.
The `code` field appears only on that HTTP error body; every other error (including other
404s such as `session not found`) omits it, so clients can classify the refusal
without matching the message text. JSON-RPC responses keep their numeric codes.
JSON-RPC errors use `-32602` with an explanatory `error.data.detail` for invalid
selectors, unknown/non-Compress compaction sequences, out-of-range bounds, and
invalid/wrong-session cursors (HTTP 400). Missing sessions use `-32001` (HTTP 404),
and unavailable history storage uses `-32003` (HTTP 503). Access rules can hide
unauthorized or missing sessions behind the existing HTTP 404 response before
RPC dispatch. Unauthenticated requests retain the server's HTTP 401 behavior.

### Row IDs across reads

Every row ID in `session/get` and `session/history` is the same on each read of
the same session, and later appends don't change it, so a client can save an ID
and resume from that row. A row with a stored ID keeps it. For other rows (tool
rounds, tool results, notes for cancels) the ID comes from the row's log
sequence, and both methods return the same one. Editing or compacting the
session can re-log a row under a new sequence, which changes a derived ID.

The IDs of those other rows in an SSE `MESSAGES_SNAPSHOT` belong to that
attachment: they differ from the ones here and between attachments.

### Snapshot reasoning

`session/get`, `session/history`, and `GET /v1/agents/{agent}/sessions/{session}/history`
return `history_reasoning` beside `history_snapshot`. It maps IDs of assistant
rows in that response to arrays of reasoning strings, in transcript order.
`session/history` only includes entries for the requested page. A response
with no reasoning includes `"history_reasoning": {}`.

Example result (other fields omitted):

```json
{
  "history_snapshot": [
    {"role":"assistant","id":"d951259d-1bb5-4ea1-824f-85d5dfd28d13","content":"The tests passed."}
  ],
  "history_reasoning": {"d951259d-1bb5-4ea1-824f-85d5dfd28d13":["Check the test results."]}
}
```

On an AG-UI SSE `POST` to the session URL, send
`x-harnx-snapshot-features: history-reasoning` to opt in. The header accepts
comma-separated feature tokens. An opted-in stream sends this companion
after each `MESSAGES_SNAPSHOT` (after `session_compaction` when `runtime-notes` is also negotiated):

```text
data: {"type":"CUSTOM","name":"history_reasoning","value":{"d951259d-1bb5-4ea1-824f-85d5dfd28d13":["Check the test results."]}}

```

`value` is the map itself. Replace prior snapshot reasoning with the new map,
including `value: {}` when the snapshot has no reasoning. Match keys to IDs in
the immediately preceding snapshot, not to IDs from another request or page.
The companion is omitted without the header.

In both cases, assistant snapshot `content` contains the answer without leading
reasoning wrappers written by the server or model adapters. An assistant row
with only reasoning keeps `content: ""`. Reasoning does not add snapshot rows
or affect cursors. Live `THINKING_*` events remain separate.

### Snapshot tool coalescing keys

The same responses return `history_tool_coalesce`, mapping the `toolCalls[].id`
of calls in that response to their persisted coalescing keys. Only calls with a
result appear; the map is `{}` when nothing is keyed. On AG-UI SSE, send
`x-harnx-snapshot-features: tool-coalesce` to receive a
`CUSTOM history_tool_coalesce` companion after every `MESSAGES_SNAPSHOT`, after
`history_reasoning` when both are negotiated. See
[Tool call coalescing](clients.md#tool-call-coalescing) for key semantics and
how clients combine these with live keys.

### Compacted history snapshots

`session/get` returns the shared default transcript view: the latest compaction
summary, followed by kept messages and later activity. Archived messages aren't
rendered inline. Even a compaction that kept no messages has one summary row.
The summary is an ordinary AG-UI assistant message with string `content`, so
history consumers that only read `role` and `content` can display it unchanged.

Example result excerpt after the first compaction in the shared history fixture:

```json
{
  "history_snapshot": [
    {
      "id": "a0b1fe9f-c77c-568a-8ffc-7272dd4a5cc3",
      "role": "assistant",
      "content": "The session log stores tool calls and results separately. No messages were kept."
    }
  ],
  "compaction": {
    "message_id": "a0b1fe9f-c77c-568a-8ffc-7272dd4a5cc3",
    "compaction_seq": 5,
    "summary": "The session log stores tool calls and results separately. No messages were kept.",
    "from_seq": 1,
    "to_seq": 4,
    "kept_count": 0
  }
}
```

`message_id` is a deterministic UUIDv5 using the existing `wire_message_id`
namespace (URL namespace, name `harnx-message:compaction:<compaction_seq>`).
Identify the summary row by matching `compaction.message_id`, not by an ID
prefix. `summary` excludes the trailing runtime recovery note. `from_seq` and
`to_seq` are inclusive archive bounds, excluding compaction markers; an empty
archive has `from_seq > to_seq`. Optional `earlier_compaction` identifies the
previous compaction. Optional `kept_count` is omitted when unknown; clients
mustn't rely on it being present.

Without `runtime-notes`, every live, attach, and lag-recovery replacement starts with:

```json
{
  "type": "CUSTOM",
  "name": "session_compaction",
  "value": { "compaction": null }
}
```

For a compacted session, replace `null` with the same `compaction` object as
`session/get`; the following `MESSAGES_SNAPSHOT.messages` contains the same
summary-first view. `null` clears stale compaction metadata after a session
switch or rewind. `session/get` instead omits the field when uncompacted.
Prompted attaches omit the **initial** snapshot and metadata pair. Live compaction
and actual local broadcast lag can still replace history for a prompted
subscriber. A durable poll, exhausted remote byte credits, or suspected advisory
loss doesn't introduce a replacement. Without `runtime-notes`, outstanding
text/step/tool/thinking lifecycles close after `session_compaction` and before
`MESSAGES_SNAPSHOT`; negotiated reasoning and coalescing companions follow.
With `runtime-notes`, closes precede the adjacent start/snapshot pair, and
compaction belongs inside the replacement described below.

Snapshots keep the same SSE event and JSON schema. Server writes one event in
bounded transport chunks; chunk boundaries aren't partial snapshots. Source
loss or serialization failure after response commitment fails the body, rather
than returning a valid-looking truncated snapshot. Disconnecting a subscriber
stops its reads and output, not worker execution.

Attach/follow uses payload-light history descriptors and refetches settled
groups instead of retaining a second full transcript. Wake-up `/events` doesn't
reconstruct history. See [observer resource model and measurements](../../../docs/development/observer-memory.md)
for bounds, extra reads, and the standalone history endpoints outside this claim.

`session_compacting_completed` retains `outcome` and optional `compaction_id`,
and adds optional `summary`, `from_seq`, `to_seq`, and `compaction_seq` from
the current view. The completed event precedes the replacement unit (or the
legacy `session_compaction`/`MESSAGES_SNAPSHOT` pair). Without an available
compaction marker, those four fields are omitted.

### Runtime-note display companions

`session/get`, `session/history` and `GET .../history` return
`history_runtime_notes: {"<wire user row ID>": "<compact label>"}` beside
`history_snapshot`, including `{}` when no rows classify. Page maps contain
only rows on that page. These derived labels inherit transcript authorization,
cache eviction, encryption and deletion/incarnation boundaries; they aren't
persisted separately. Serialized map bytes count toward the history cache limit.
Older servers may omit the field. The legacy non-history GET remains a message
array, not a new response envelope.

Classification uses original user-row provenance, before ID normalization:
reserved `runtime-note-v1-*`/`timing-v1-*` IDs, trusted synthesized cancellation
and sub-agent notes, or the validated legacy timing predicate for originally
ID-less message rows. Ordinary UUID lookalikes and hook-context rows remain
ordinary. Known labels reuse core formatting, capped at 120 Unicode scalars
(119 plus `…` when truncated). Unknown, malformed or receipt-only notes use
`Runtime note`, never a free-form first line. Original rows, roles, IDs, content
and admission/tool-coalescing boundaries don't change. Labels are display data,
not proof of authorship or permission to hide the original payload.

For SSE, opt in with `x-harnx-snapshot-features: runtime-notes`. Tokens are
independent; this example also enables reasoning and tool coalescing:

```text
[lifecycle closes, if needed]
data: {"type":"CUSTOM","name":"history_snapshot_start","value":{"companions":["session_compaction","history_reasoning","history_tool_coalesce","history_runtime_notes"]}}

data: {"type":"MESSAGES_SNAPSHOT","messages":[]}

data: {"type":"CUSTOM","name":"session_compaction","value":{"compaction":null}}

data: {"type":"CUSTOM","name":"history_reasoning","value":{}}

data: {"type":"CUSTOM","name":"history_tool_coalesce","value":{}}

data: {"type":"CUSTOM","name":"history_runtime_notes","value":{}}

```

Each admitted snapshot is one ordered unit. Start and snapshot are adjacent;
`session_compaction` always follows, including explicit `null`. Only negotiated
reasoning/coalescing companions appear, in that order. `history_runtime_notes`
is always last, including `{}` and empty snapshots. No other snapshot interleaves,
and rejected admission cannot emit an orphan start. Guarded materialized and
streamed replacements close open lifecycles before start; unguarded initial
attach uses the same order without closes. Transport chunk boundaries and the
server's shutdown-only `unit_end` aren't client commit markers. Attachments and
control hydration can follow without delaying the display unit.

Stage rows and all listed companions until the final runtime map, then publish
them together. Replace full-snapshot maps; never merge prior keys or bind a map
to a different page/request/session. Treat present empty labels as `Runtime note`;
ignore nonstring entries, unknown/non-user IDs and malformed maps, using own
entries rather than inherited properties. Missing metadata keeps ordinary
rendering. Do not classify by a label/body prefix. Incomplete units must not
expose pending rows; discard them on connection loss or bounded timeout and keep
the last committed view while transport recovery runs. See
[client lifecycle](clients.md#runtime-note-snapshot-units) for framing scope.
Without `runtime-notes`, wire ordering and legacy feature behavior are unchanged.
