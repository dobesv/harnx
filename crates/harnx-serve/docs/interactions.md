# Confirmations, interactions, and surfaces

[Documentation](../../../docs/README.md) · [harnx-serve](../README.md)

Answer tool confirmations, child interactions, and non-modal surfaces.

## Operational Notes

### Tool Confirmation and Interaction Interrupts

When tool middleware requests confirmation (`confirm`), or when replaying legacy
tool approval requests, the lease-holding worker persists durable interaction
requests (`InteractionRequested` or legacy `HitlApprovalRequested`). The server
derives `Interrupted` state from this durable log, including after reconnects and
server restarts. Decisions are routed to the worker, which writes `InteractionResponse`
(or legacy `HitlApprovalDecision`) using lease fencing, stream-tail compare-and-set,
and ownership revalidation. Only a winning durable decision can resume the tool
round; the server does not retain a continuation.

#### Wire format

- **Web UI / JSON-RPC**: Submit one tool decision at a time using
  `session/hitl_decision` with params
  `{tool_call_id, approved, note?}`. The result is `{applied: true}` when the worker
  acknowledges the decision or the durable log already contains the same approval
  for that request. Retries recover a lost acknowledgement without executing the
  tool twice. A conflicting decision or an unresolved request that is no longer
  pending returns `{applied: false}`. Decisions from an older tool round do not
  authorize a reused tool-call ID in a newer round. Clients remove the resolved
  gate and refresh from the durable log; errors leave it available for retry.
- **Legacy SSE resume path**: The client sends a prompted run with `resume: [{interruptId, status, payload: {approved}}]`
  in the AG-UI input. `interruptId` identifies the pending tool call.
- **Legacy JSON-RPC resume path**: Same resume field in `session/prompt` params. Both legacy paths parse via
  `interrupt_resume.rs::parse_resume_params`.

Status/payload pairs:
- `"resolved"` or `"approved"` + `approved: true` → approved
- `"cancelled"`, `"denied"`, or `"rejected"` + `approved: false` → denied

The parser rejects inconsistent status/payload pairs. Each decision is routed
individually using its tool-call ID; approval no longer requires a complete batch
or a matching in-memory run ID.

Legacy resume decisions also route to the worker; they do not replay a saved prompt.

#### Cancel during a decision

`session/cancel` clears queued prompts, signals the active run, and appends the
durable `Cancel`. That `Cancel` ends the turn, and with it the turn's pending
approval requests: a decision that arrives afterwards still routes and still
returns, but with `applied: false`, because there is no longer anything waiting
on it. An approval already being routed when the interrupt lands completes
independently and returns its own result.

Cancelling is not a denial. It does not retract an approval, imply rejection, or
roll back a decision or tool side effect that already committed. To reject a
pending tool approval, submit `approved: false`.

#### Framing for reconnect

When a promptless subscribe joins a session in `Interrupted` state, the server synthesizes
a terminal `RUN_FINISHED` with `outcome` at the top level of the framed SSE event:

```json
{"type":"RUN_FINISHED","threadId":"...","runId":"...","outcome":{...interrupt metadata...}}
```

This is visible to the `@assistant-ui/react-ag-ui` event parser, which reads `payload.outcome`
and ignores `result`. The client's `BatchInterruptUI` renders the approval gate, and the
decision is submitted through `session/hitl_decision`. The outcome is NOT nested under `result`.

The `SubscribeResult` from `SessionCommand::Subscribe` atomically carries `state: SessionState`
so a reconnecting client sees the correct interrupt snapshot without a subscribe/get-info race.

- **Persistence and `--dry-run`:** NATS transcript writes are skipped in `--dry-run` mode. A generated session ID is still reserved with canonical NATS session metadata.
- **Durable Refresh:** History reflects the latest durably appended log entries.
  Live notifications are advisory; clients reload the authoritative transcript
  after each notification and on reconnect.

### Middleware confirm interactions

Middleware confirmations use a separate exact-generation API. The legacy
`session/hitl_decision` method and `hitl_pending_approval` event are unchanged.

The server emits an AG-UI `CUSTOM` event named `pending_interaction` only after
its round's durable `SuspensionReady` manifest exists:

```json
{"type":"CUSTOM","name":"pending_interaction","value":{"interaction_id":"...","request_seq":42,"tool_call_id":"...","kind":"confirm","message":"Run this tool?","pending_count":1}}
```

`request_seq` is the sequence of `InteractionRequested`, not `SuspensionReady`.
Only the first unresolved interaction in manifest order is exposed;
`pending_count` counts further queued interactions. An accepted response exposes
the next request. A null `value` clears the card when nothing remains. Reconnects
rebuild this state from the log. A modal boundary ends the current AG-UI attachment
with `RUN_FINISHED` without completing the suspended invocation. Session state is
`awaiting_approval`, with metadata `{type: "interaction", pending: <event value>}`;
this is not a legacy `tool_call` interrupt and must not use legacy resume routing.

Submit a response to the owning session's JSON-RPC endpoint:

```json
{"jsonrpc":"2.0","id":1,"method":"session/interaction_response","params":{"interaction_id":"...","request_seq":42,"response":{"action":"approve","data":{},"note":"Checked the command"}}}
```

For `confirm` interactions, `action` is `approve` or `deny` with empty `data` and an optional string `note`. For `a2ui` interactions, `action` is any button action name declared on the surface with bound input `data` (or `deny` to dismiss) and an optional string `note`.
The exact interaction ID and positive request sequence are required. Unknown
fields and malformed responses return `-32602`. Normal session authorization
runs before this method; clients never supply a worker fence.

Acceptance uses the worker's durable first-wins CAS before waking the suspended
call. A new answer returns `{applied: true, outcome: "applied"}`; an identical
retry returns `{applied: true, outcome: "already_applied"}` without another append.
Conflicting, mismatched or stale responses return JSON-RPC error `-32004`, message
`interaction response rejected`, and data `{outcome: "conflicting" | "wrong_sequence"
| "stale" | "after_complete" | "lease_lost"}`. Transport failures use `-32003`.
Clients must show rejected answers as errors, not treat them as successful denials.
When readable, a conflict includes the recorded answer in `error.data.response`
(`{action, data, note?}`). A note change can conflict even when the action matches,
so clients must not infer that the recorded action is the opposite of their answer.

Web shows the message with Approve/Deny and an optional note. Unsupported kinds
show `not supported by this client` and Deny only. Interactions queue behind any
legacy approval card so only one request is shown at a time.

### Answer a direct child from the parent page

`sub_agent_progress` custom events carry optional `pending_interaction` summaries
in live updates and durable catch-up. A nonterminal row with a summary is awaiting
approval. The summary names the owning child agent, routing cluster and session,
inner tool, bounded message and exact request identity. The child owns the request;
the parent session doesn't suspend or proxy answers.

For legacy approvals, post the displayed reference to the **child's** session URL:

```json
{"jsonrpc":"2.0","id":1,"method":"session/hitl_decision_exact","params":{"request":{"invocation_id":"...","tool_round_seq":10,"request_seq":11,"tool_call_id":"..."},"approved":true,"note":"Reviewed the request"}}
```

Normal agent/session access checks run against that child before any decision.
The result has `applied` and a required `outcome`:

- `applied`: `applied: true`; clear the row's pending state.
- `already_applied`: `applied: true`, plus recorded `approved` and `note`. The same
  boolean answer is a successful retry; a different answer is shown as answered
  differently elsewhere.
- `conflicting`: `applied: false`, plus recorded `approved`; show that answer.
- `stale`: `applied: false`; this request is no longer pending. A newer request
  that reuses the same tool-call ID is untouched.

A missing or unrecognized outcome is an error, including `{applied: true}` alone.
If the method is unknown, open the child session to answer there. Never fall back
to `session/hitl_decision`, which intentionally selects the current generation
for existing session-page callers. That legacy method and its `{applied}` result
are unchanged.

For middleware `confirm` summaries, use `session/interaction_response` on the
child URL with the displayed `interaction_id` and `request_seq`. Other kinds have
an open-session link but no parent-row answer buttons.

### Non-modal A2UI surfaces and actions

Non-modal A2UI surfaces accompany completed tool results (`ToolResults.user_surfaces`). Unlike modal interactions, non-modal surfaces do not suspend the session or block the composer; multiple surfaces can remain active simultaneously.

#### `a2ui_surface` custom event

During promptless attach and live catch-up, `harnx-serve` emits an AG-UI `CUSTOM` event named `a2ui_surface` for each surface published in durable tool results:

```json
{"type":"CUSTOM","name":"a2ui_surface","value":{"surface_id":"deploy-form","publish_seq":42,"tool_call_id":"call_1","payload":{"version":"1.0","createSurface":{}}}}
```

When an action on a surface is accepted, the server emits another `a2ui_surface` event carrying the resolution:

```json
{"type":"CUSTOM","name":"a2ui_surface","value":{"surface_id":"deploy-form","publish_seq":42,"action":"deploy","visibility":"note","note_text":"Deploying release"}}
```

The marker identity is `(surface_id, publish_seq)`. Frontends deduplicate live and replayed events using this pair.

#### Submit a surface action (`session/surface_action`)

Frontends submit actions by calling the JSON-RPC method `session/surface_action`:

```json
{"jsonrpc":"2.0","id":1,"method":"session/surface_action","params":{"surface_id":"deploy-form","publish_seq":42,"response":{"action":"deploy","data":{"target":"staging"},"note":"Deploy to staging"},"user_message":"Deploy to staging"}}
```

Parameters:
- `surface_id`: non-empty string identifying the surface.
- `publish_seq`: positive integer of the enclosing `ToolResults` log sequence.
- `response`: `{ "action": string, "data": object, "note"?: string }` built through the shared response contract.
- `user_message`: optional string used as model-facing text for `note` or `turn` visibility. The backend reads `user_message` and does not use `response.note` for model input.

Outcomes:
- On success: Returns `{ "applied": true, "outcome": "applied" | "already_applied" }`. A retry with identical action and data returns `already_applied` without appending a new record. Resubmitting identical action and data with a different note is also treated as `already_applied`, and the second note is dropped.
- On rejection: Returns JSON-RPC error `-32004` (`surface action rejected`) with data `{ "outcome": "<reason>" }`, where `<reason>` is one of:
  - `conflicting`: a different action was already recorded for this generation.
  - `unknown_surface`: no published surface matches `surface_id` at `publish_seq`.
  - `undeclared_action`: the action is not a declared button on the surface (`deny` is also rejected; non-modal surfaces have no dismissal action).
  - `invalid_visibility`: the button declares an unknown visibility value.
  - `invalid_tool`: the declared target tool is malformed.
  - `invalid_data`: submitted data keys or types conflict with surface input bindings.
  - `unauthorized_tool`: the direct tool target is not permitted for this session.
  - `tool_failed`: the direct target tool executed and returned a failure.
  - `lease_lost`: the worker lost its session lease during execution. A direct tool may have run; check the session before retrying.
  - `append_failed`: the action record could not be confirmed after repeated CAS conflicts or a handler panic. A direct tool may have run, and the record may already be durable; check the session before retrying.
- On malformed arguments: Returns JSON-RPC error `-32602` (`invalid params`).
- On routing failure: Returns JSON-RPC error `-32003`.

Execution semantics:
- Direct tools follow an execute-then-record order: the tool runs before the action record is appended so its summary can be quoted in the note. If a crash happens after the tool runs but before the record lands, a retry will run the tool again (execute-then-record window).
- At-most-once tool execution is owner-local: guaranteed by the active worker's in-memory gate. Submissions to an idle session without an active worker are not cross-process serialized; concurrent idle submissions may run a non-idempotent tool more than once before the first record commits.
- Frontends and `harnx-serve` must upgrade before workers: older clients do not recognize the worker's early `Pending` acknowledgement and fall back to idle execution after 40 seconds, risking a duplicate tool run.
