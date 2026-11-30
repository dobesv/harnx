# A2UI interactions and tool-produced input

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Build A2UI interactions or return input-required tool results.

## Interact: A2UI surfaces

`interact` asks the user to answer a form instead of a yes/no question. It uses
the same durable interaction path as `confirm`: without an accepted answer the
interpreter stops and the call suspends, and a resume reruns the chain from the
start with the host-supplied answer. Once answered it returns
`{action, data, note?}`, where `action` is the triggered button action name and
`data` carries the values the user entered.

The surface is a single A2UI `createSurface` message with `"version": "1.0"`
and its components and data model inline:

```bash
surface='{"version":"1.0","createSurface":{"dataModel":{"choice":[],"name":""},"components":[
  {"id":"root","component":"Card","child":"col"},
  {"id":"col","component":"Column","children":["title","choice","name","submit_label","submit"]},
  {"id":"title","component":"Text","text":"Pick a deployment target"},
  {"id":"choice","component":"ChoicePicker","variant":"mutuallyExclusive",
   "options":[{"label":"Staging","value":"staging"},{"label":"Production","value":"prod"}],
   "value":{"@path":"/choice"}},
  {"id":"name","component":"TextField","label":"Release name","value":{"@path":"/name"}},
  {"id":"submit_label","component":"Text","text":"Deploy"},
  {"id":"submit","component":"Button","child":"submit_label","action":{"event":{"name":"deploy",
   "context":{"choice":{"@path":"/choice"},"name":{"@path":"/name"}}}}}]}}'
response=$(interact --id deploy "$surface")
respond "$(echo "$response" | jq '{output: {action: .action, data: .data}, is_error: false}')"
```

Python equivalent:

```python
surface = {
    "version": "1.0",
    "createSurface": {
        "dataModel": {"choice": [], "name": ""},
        "components": [
            {"id": "root", "component": "Card", "child": "col"},
            {"id": "col", "component": "Column",
             "children": ["title", "choice", "name", "submit_label", "submit"]},
            {"id": "title", "component": "Text", "text": "Pick a deployment target"},
            {"id": "choice", "component": "ChoicePicker", "variant": "mutuallyExclusive",
             "options": [{"label": "Staging", "value": "staging"},
                         {"label": "Production", "value": "prod"}],
             "value": {"@path": "/choice"}},
            {"id": "name", "component": "TextField", "label": "Release name",
             "value": {"@path": "/name"}},
            {"id": "submit_label", "component": "Text", "text": "Deploy"},
            {"id": "submit", "component": "Button", "child": "submit_label",
             "action": {"event": {"name": "deploy",
                "context": {"choice": {"@path": "/choice"}, "name": {"@path": "/name"}}}}}
        ]
    }
}
response = interact(surface, id="deploy")
respond({"output": {"action": response["action"], "data": response["data"]}, "is_error": False})
```

Surfaces are validated at request time against the A2UI v1.0 Basic Catalog
subset harnx supports: **Text, Button, ChoicePicker, TextField, Card and
Column**. Anything else fails with an error naming the problem, before any
suspension. The rules:

- `createSurface.components` is required and must contain a component with
  `id: "root"`; child references must name defined components.
- At least one `Button` must carry an `action.event.name`, so the surface can
  be answered. Renderer function-call actions (`action.functionCall`) are
  rejected.
- Input component values (`TextField.value`, `ChoicePicker.value`) must be
  data-model bindings like `{"@path": "/name"}` so an answer can carry the
  user's input back. Bind `{"@path": ...}` values in the button's
  `action.event.context` to receive them in `data`.
- Function calls (`{"@call": ...}`) are rejected everywhere: harnx implements
  no A2UI catalog functions, including inside `@checks` conditions.
- Unknown components, properties or fields are rejected (the schema is strict),
  as are wrong envelope versions.

The runtime stamps what it owns: a fresh `surfaceId` per attempt (surface IDs
are unique for a renderer's lifetime, and identity ignores them), the Basic
Catalog `catalogId` when the surface doesn't declare one, and
`harnx.kind: "a2ui"` in `createSurface.metadata.extensions`. Changing any
user-visible surface text or action semantics produces a new interaction and a
new prompt, exactly as changing a `confirm` message does. `answer KEY` works
for `interact` keys like `confirm` keys.

### How an answer maps into `data`

Every frontend answers through the same acceptance check, and the same
mapping produces `data` for the same form and answer. When the user triggers
an action:

- Every input component contributes `data["<path>"]` — its value binding's
  data-model path without the leading `/`. A binding `{"@path": "/choice"}`
  lands at `data.choice`. A `TextField` contributes a string; a
  `ChoicePicker` an array of the selected option `value`s. An untouched input
  contributes the surface's declared `dataModel` value at that path (else `""`
  or `[]`).
- Each entry of the chosen button's `action.event.context` is resolved per
  A2UI semantics — a `{"@path": ...}` binding against the current input
  values (falling back to `dataModel`), a literal unchanged — and lands in
  `data` under its context key.
- `deny` is dismissal, not an action: it carries no data.

Acceptance rejects, without appending: an action the surface doesn't declare
(other than `deny`), a `data` key that is neither an input binding nor a
context entry of the chosen action, a non-string `TextField` value, a
`ChoicePicker` value that isn't an array of declared option values, or more
than one selection where the variant is exclusive. A renderer may omit
untouched inputs. Non-graphical frontends render the same surface as text
(`harnx_core::interaction::text::render`) and parse a one-line answer
(`...text::parse`, grammar: `<action> [key=value ...]`) into this same
response.

The Web UI (`harnx-serve`) and TUI (`harnx-tui`) render `a2ui` interactions as modal forms supporting the pinned Basic Catalog subset (Text, Button, ChoicePicker, TextField, Card, Column). Operators can inspect fields, select choices, edit inputs, and submit any declared button action (or deny). In the TUI, Tab navigates between form fields, buttons, and an optional note, while arrow keys edit text or navigate choices. If server-side acceptance rejects a response (for example, undeclared actions or mismatched input types), the rejection message is shown and the operator can correct values and resubmit.

ACP has no form widgets, so it renders the same surface with the shared text fallback and offers one `AllowOnce` option per declared button action (labelled by the button text, option ID `action:<event name>`) plus Reject, which denies. ACP's permission reply carries only an option ID — it cannot collect input values — so each bound input is answered with its declared default through the shared response builder, and the dialog text tells the user so. Frontends that lack even that fallback show a "not supported by this client" message and offer deny-only dismissal; a `deny` action reaches the script as `{action: "deny", data: {}}`. The CLI answers pending interactions from any session without a frontend: `harnx interact list <agent> <session>` prints them with their exact identity and `harnx interact answer ... --id <id> --action <action> [--data KEY=VALUE ...] [--data-json <json>] [--note <text>]` submits through the same durable acceptance, including structured input values the ACP dialog cannot collect. Inner bash-tool calls fail with the same "can't be answered inside a script" error as `confirm`, and operator root calls fail outright: operators have no form UI, and only `confirm` auto-approves.

### A2A form answers

A2A status messages carry the pending `a2ui` surface as a DataPart with
`mediaType: "application/a2ui+json"` (A2A 1.0's field name, not `mimeType`) plus
the shared readable text fallback. Only the current pending head is exposed.
Answer on the same task/context with either:

- One DataPart containing an A2UI v1.0 `action` envelope. Put raw input values
  in `action.metadata.extensions.harnx_response.data` and an optional operator
  remark in `...harnx_response.note`. Copy `surfaceId` from the challenge and
  include the action's `name`, `sourceComponentId`, RFC3339 `timestamp`, and
  resolved `context`. The server calls `build_data` to rebuild canonical data
  from the declared surface, not client-supplied context.
- Text `<action> [key=value ...]`, for example
  `deploy choice=prod name=rel-1`, or `deny` to dismiss. Text replies split on
  whitespace; use a DataPart for TextField values containing spaces.

Invalid input returns a visible correction with the same `INPUT_REQUIRED`
challenge and no interaction response in the journal. Send the corrected answer
with a new `messageId`; retries of an accepted ID remain bound to the original
interaction and request sequence, even across replica recovery. Confirmation
interactions still use yes/no text. See the
[A2A wire format and full reply example](../../crates/harnx-a2a-server/docs/interactions.md#a2ui-form-interactions).

## Tool-produced interactions (`input_required`)

A native tool (a `Toolset` served over NATS, or an in-process toolset behind
the same server) can suspend its own call asking the user for input, without
any middleware involved. The tool opts in by declaring the metadata on its
spec (`ToolSpec::with_input_required()`, the `harnx:input_required` meta key)
and returning `Err(ToolInvokeError::InputRequired(ToolInputRequired::...))`
from `invoke_with_context` instead of a result:

- `ToolInputRequired::confirm(key, message, request_state)` — an
  Approve/Deny question, rendered by every frontend's confirm UI.
- `ToolInputRequired::a2ui(key, surface, summary, request_state)` — an A2UI
  v1.0 form, validated and stamped with a fresh surface id exactly like a
  middleware `interact` surface before it becomes visible.

The challenge rides the tool wire beside the arguments
(`ToolReply::input_required`, MRTR SEP-2322 `input_required`), and older
callers that do not understand it see a visible recoverable error
(`INPUT_REQUIRED_COMPAT_ERROR`) instead of a silent success. The runtime's
durable layer turns it into the same D6 interaction middleware uses: the
producer is infrastructure-derived (`tool:<server>/<tool>`, e.g.
`tool:____probe/challenge`), the key is the tool's own request key, and the
rest of the identity — session, tool round, tool call, chain version,
enclosing middleware step path — is unchanged. A tool challenge inside a
middleware frame therefore has a distinct identity from the middleware's own
interactions, and every frontend renders it with the same records and kinds
it already handles.

The tool's opaque `request_state` (bounded to 64 KiB serialized; keys to 256
bytes) is checkpointed in the call's durable interaction state, so it
survives worker moves and replica recovery. When the user answers, the
runtime re-dispatches the original call with the accepted response keyed by
the challenge's key plus the latest state, delivered through
`ToolInvocationContext::input_responses` and
`ToolInvocationContext::request_state` — never merged into the model-authored
`arguments`.

A tool may challenge again after an answer: each challenge is a new request
with its own key and state, and the rerun receives only the latest
challenge's responses and state. A challenge from a tool that did not declare
`harnx:input_required` degrades to an error result instead of suspending.
Calls from inner scripts and operators have no interaction driver and fail
closed the same way, and replaying a journaled challenge returns a "not
available" error result instead of answering.

### MCP tools (`input_required` over the bridge)

A tool on a bridged external MCP server participates in the same flow — no
middleware or per-tool configuration is involved. The bridge connects with
`server/discover` and negotiates the MCP 2026-07-28 revision (MRTR, SEP-2322)
when the server offers it; older servers keep working over the legacy
`initialize` handshake and their tools simply cannot suspend.

The MRTR capability is server-level: when the wrapped server negotiates the
revision, every listed tool of that server is stamped `harnx:input_required`
and may return `input_required` from `tools/call`. The bridge maps the result
onto the native challenge path:

| MCP (MRTR) | harnx |
|---|---|
| one `elicitation/create` request in `inputRequests` | one `ToolInputRequired` challenge; the `inputRequests` map key is the challenge key |
| empty `requestedSchema` | `confirm`, rendered by every frontend's confirm UI |
| `requestedSchema` properties (documented subset) | A2UI form: `string` properties become text fields, `enum` properties become choice pickers; other types are rejected |
| `requestState` (opaque string) | the challenge's `request_state` (JSON decoded when possible, the raw text otherwise) |
| `inputResponses` on the re-call | the user's answers, beside the unchanged `arguments` |

Kinds harnx cannot show — sampling (`createMessage`), `roots/list`, URL
elicitation — and results with several requests or none fail with a clear
recoverable error, never a silent success. Responses encode as ElicitResult
(`accept`/`decline`, optional `content`) for third-party servers, with the
original harnx action and note preserved under `_meta` so a harnx↔harnx hop
loses nothing.

The same round cap applies to native and bridged tools alike: a tool that
keeps challenging without finishing is cut off after
10 rounds (`MAX_TOOL_INPUT_ROUNDS`, tracking rmcp's
`DEFAULT_MRTR_MAX_ROUNDS`) with a visible error result instead of suspending
forever.
