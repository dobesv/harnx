# A2A approvals and form interactions

[Documentation](../../../docs/README.md) · [harnx-a2a-server](../README.md)

Answer tool approvals and submit A2UI form responses.

## Interactive tool approval

When a tool requires confirmation (for example, middleware calls `confirm`),
the task pauses at `TASK_STATE_INPUT_REQUIRED`.
Its agent status message contains a plain-text Markdown challenge with the tool
name, persisted JSON arguments (truncated above 8 KiB), and approval reason.
Blocking `SendMessage` returns at this boundary. `SendStreamingMessage` and
`SubscribeToTask` close after the interrupted status; the task is **not terminal**.

Middleware `confirm` interactions use the same boundary and yes/no reply grammar.
Their challenge shows the middleware's message, without legacy tool arguments.
A request becomes visible only after its durable `SuspensionReady` manifest.
Only the first pending interaction is shown; the others follow in manifest order,
even when concurrent calls persisted their requests in a different order.
Unknown interaction kinds show "not supported by this client" and accept only a
rejection. An approval or unrecognized reply repeats the challenge without saving
an intent or answering anything.

Send another `SendMessage` or `SendStreamingMessage` to answer. Preserve the
returned `contextId`. Include the same `taskId`, or send only `contextId` to answer
that context's active challenge (as Jira/Rovo does). A `taskId`-only reply also
works; a mismatched task/context pair is rejected. Replies resume the original
task and invocation, not a new prompt. Multiple approval-requiring calls, including
calls in one tool round, produce successive challenges on that same task.

The first whitespace-delimited word selects the decision, case-insensitively:

| Decision | Accepted first words | Example |
| --- | --- | --- |
| Approve | `y`, `yes`, `go`, `approve` | `yes please proceed` |
| Reject | `n`, `no`, `reject`, `deny` | `n use a read-only command instead` |

Trailing `.`, `!`, and `,` on the first word are accepted (`Y!`, `no.`).
The rest is an optional note. Approval notes are **audit-only**, not new messages
to the model. Rejection notes are **model-visible** in the blocked-tool result.
For confirmations, only text parts are accepted as decisions. Data parts, mixed
text/data messages, and unrecognized words such as `yesterday` return the challenge
and reply instructions without adding agent context, calling the model, or deciding
anything. Forms requested by `interact` use the [A2UI answer format](#a2ui-form-interactions) below.

For example, reply using values returned by the challenge:

```json
{
  "message": {
    "messageId": "approval-reply-1",
    "role": "ROLE_USER",
    "contextId": "<returned contextId>",
    "taskId": "<returned taskId>",
    "parts": [{"text": "y"}]
  }
}
```

Keep `messageId` unchanged when retrying the same reply. Its durable receipt is
bound to that exact challenge, so a duplicate cannot answer a later approval.
Concurrent conflicting replies are first-wins; a stale loser cannot decide the
next challenge. Use a new message ID for each new answer. Accepted replies publish
`TASK_STATE_WORKING` before the next challenge or terminal result. `CancelTask`
also works while approval is pending.

Parked tasks release A2A ownership and survive backend/fleet restarts. Replies
can reach any replica without sticky routing. The reconciler also discovers
runtime decisions made through another frontend, such as the web UI, and resumes
the original continuation. **Upgrade all A2A replicas together**: old replicas
can mistake parked tasks for interrupted work. Upgrade runtime workers before
enabling exact-reference decisions; old workers don't enforce request fencing.

**Rollback procedure**: Old server replicas (before interactive tool approval)
treat unowned parked tasks as ordinary orphans and mark them `TASK_STATE_FAILED`
with "interrupted by server restart" on startup or foreground access. Before
rolling back to an older server version, drain parked approvals: answer or cancel
every task in `TASK_STATE_INPUT_REQUIRED`, or accept that remaining parked tasks
will be failed by older replicas. Find parked tasks by calling `ListTasks` per
context with `status="TASK_STATE_INPUT_REQUIRED"` (or lenient `"input-required"`).
Because `ListTasks` is paginated, follow `nextPageToken` as `pageToken` (with
optional `pageSize`) until `nextPageToken` is empty. Cancel unhandled parked
tasks with `CancelTask`. See [rolling back server versions](../../../docs/a2a-operations.md#rolling-back-server-versions).

There is no approval-specific timeout; approvals follow Web/TUI precedent.
The existing frozen invocation execution deadline (`run_limits.timeout_secs`,
24 hours by default from admission) keeps counting while parked `INPUT_REQUIRED`.
Approval does not pause, reset, or extend this deadline. On expiry, the runtime
cancels the invocation (the task transitions to `TASK_STATE_CANCELED`, not a
rejection), and late replies cannot revive it. The approval window is whatever
remains of the original invocation budget. See
[publisher segments and frozen deadlines](../src/runner/README.md#hitl-publisher-segments)
and the [tool confirmation guide](../../../docs/tool-confirmation-guide.md).

## A2UI form interactions

Middleware `interact` forms use the same `TASK_STATE_INPUT_REQUIRED` boundary,
original invocation, and exact-request receipt binding as confirmations. Only the
pending head is shown, after `SuspensionReady`. Agent Cards advertise
`application/a2ui+json` in input and output modes. The status message has two parts:

- A TextPart from `harnx_core::interaction::text::render`, with form text, options,
  inputs, and available actions.
- A DataPart with `mediaType: "application/a2ui+json"` and `data` equal to the
  pending A2UI v1.0 `createSurface` envelope, including its runtime-stamped
  `surfaceId`. **A2A 1.0 uses `mediaType`, not MCP's `mimeType`.**

Reply with one DataPart or text only, not mixed parts. A structured reply follows
[A2UI v1.0's action envelope](https://github.com/a2ui-project/a2ui/blob/07735d6a654ae3ba25951a8753ddd57b344b1169/specification/v1_0/json/renderer_to_agent.json):
exactly `version` and `action` at the root; all five required action fields
(`name`, `surfaceId`, `sourceComponentId`, RFC3339 `timestamp`, `context`). Use
`action.metadata.extensions.harnx_response` for input `data` and optional `note`.
The underscore is deliberate: extension keys must be Unicode identifiers.

For the deployment form in the [middleware guide](../../../docs/middleware/interactions.md#interact-a2ui-surfaces),
a `SendMessage` or `SendStreamingMessage` parameter object looks like:

```json
{
  "message": {
    "messageId": "form-answer-1",
    "role": "ROLE_USER",
    "contextId": "<returned contextId>",
    "taskId": "<returned taskId>",
    "parts": [{
      "mediaType": "application/a2ui+json",
      "data": {
        "version": "1.0",
        "action": {
          "name": "deploy",
          "surfaceId": "<surfaceId from the challenge>",
          "sourceComponentId": "submit",
          "timestamp": "2026-06-30T12:00:00Z",
          "context": {"choice": ["prod"], "name": "rel-1"},
          "metadata": {
            "extensions": {
              "harnx_response": {
                "data": {"choice": ["prod"], "name": "rel-1"},
                "note": "Release approved"
              }
            }
          }
        }
      }
    }]
  }
}
```

`name` must match a Button event declared by `sourceComponentId`, and `surfaceId`
must match the pending surface. Extension `data` contains **input values**, not
pre-resolved action context. Keys are binding pointers without the leading `/`
(`/a/b` becomes `a/b`). ChoicePicker values are arrays of option **values**;
TextField values are strings, including spaces. Missing inputs use the surface's
`dataModel`, then empty defaults. The server rebuilds canonical response data
with shared `build_data`, resolving declared context itself rather than trusting
client `action.context`. Extension `data` and `note` are optional.

For text fallback, send `parts: [{"text": "deploy choice=prod name=rel-1"}]`.
The shared parser accepts `<action> [key=value ...]`; actions may also use an
unambiguous button label. Picker options accept values or labels, comma-separated
for multi-select. TextField values cannot contain whitespace in text replies;
use a DataPart when needed. Text replies have no note field. Both forms produce
identical canonical `InteractionResponse.data` for identical input values.

`deny` dismisses the form with empty data. Send text `deny`, or a structured
action named `deny` with the required envelope fields (no declared button is
needed for dismissal). Malformed replies, undeclared actions, wrong input types,
and bad picker options return `INPUT_REQUIRED` with a visible `Reply rejected:`
correction and the same surface. Nothing is journaled or applied. Correct and
resubmit with a new `messageId`. Retry an accepted answer with its original ID;
that receipt can never answer a later form. Structured replies aren't prompts
and aren't forwarded to the model. Confirmation yes/no behavior is unchanged.
