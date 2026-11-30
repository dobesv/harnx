# Non-modal user surfaces

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Publish user-audience surfaces and handle actions.

## Non-modal user-audience surfaces

Completed tool results can carry user-audience A2UI surfaces alongside normal
output. Unlike modal `interact` or `input_required` interactions, non-modal
surfaces do not suspend the tool round or block the turn. They are presented
to the user inline alongside the conversation, and multiple surfaces can remain
active at once while the user continues chatting.

Native toolsets return surfaces via `ToolResult.user_surfaces`. External MCP
tools return embedded resources with `type: "resource"`, MIME type
`application/a2ui+json`, and `annotations.audience` containing `"user"`.
The engine extracts and validates each surface envelope against the shared
A2UI Basic Catalog subset, persists it in the round's durable `ToolResults`
log entry, and strips it from model-visible output. The model never sees the
raw surface structure.

Each published surface is identified by its `surface_id` (from
`createSurface.surfaceId`) and `publish_seq` (the sequence of the enclosing
`ToolResults` entry). Frontends can only act on surfaces that exist in a
durable `ToolResults` entry.

### Visibility routing

Buttons on a non-modal surface declare their execution and visibility behavior
in `metadata.extensions.harnx`:

    {
      "harnx": {
        "visibility": "note",
        "tool": {
          "name": "deploy_release",
          "arguments": {"target": "staging"}
        }
      }
    }

The `visibility` field controls where action output goes:

- `invisible`: The action is recorded in the durable session log
  (`SessionLogEntry::SurfaceAction`). It produces no model input and does not
  start or join a turn.
- `note`: A passive context line is injected into the model's hook context
  at the next model call. It does not start a new turn. This is the default
  visibility when a direct `tool` is declared.
- `turn`: The action's user message starts a new turn when the session is idle,
  or joins the running turn (steering) when a turn is active. This is the
  default visibility when no direct `tool` is declared.

### Direct-tool vs conversational routing

When an action declares `tool: { "name": "...", "arguments": {...} }`, the
action executes directly through the operator tool execution path. The session's
effective tool allowlist and configured middleware apply. If the tool is not
permitted for the session, the submission is rejected with `unauthorized_tool`
and nothing is executed or recorded. Action `data` keys override declared base
arguments.

When no tool target is declared, the action is purely conversational and routes
its text to the model according to the chosen visibility. No synthetic model tool
calls are generated anywhere in the process.

Direct tools run before the `SurfaceAction` entry is appended so the tool's output
summary can be quoted in the action note (execute-then-record). If a worker crashes
after running the tool but before the record lands in the log, no action is recorded,
and a subsequent retry will run the tool again (the execute-then-record crash window).

At-most-once tool execution is owner-local: the active worker serializes submissions
for the same `(surface_id, publish_seq)` generation using an in-memory gate,
ensuring the tool runs once while concurrent retries queue and classify from the
resulting record. However, the idle path (used when no active worker holds the session
lease) is not serialized across processes. Two idle clients submitting at the same
time, or an idle client racing a newly started worker, can each run a non-idempotent
tool once before the first record commits (the durable log still accepts only one
action under first-wins CAS).

### First-wins identity and retry semantics

A published surface generation `(surface_id, publish_seq)` accepts at most one
action under first-wins semantics. The durable identity of an action is
`(action, data)`.

- If the exact same `(action, data)` is resubmitted, the system returns
  `already_applied` (an idempotent success).
- If an identical `(action, data)` is resubmitted with a different note or
  `user_message`, it is still classified as `already_applied`, and the second
  note is discarded.
- If a submission attempts a different action or different data on an
  already-answered generation, it is rejected with outcome `conflicting`.

### Note contract

Clients must pass user-typed remarks as `user_message` (e.g. `user_message`
in `session/surface_action` or `harnx surface act --note`). The backend reads
`user_message` to construct model-visible context and ignores `response.note`.
This keeps model-facing input explicit. When `user_message` is omitted, the
runtime generates fallback summary text (e.g. `[surface action '<action>']`).

### Obscured text fields are visual masking only

In A2UI surfaces, a `TextField` with `variant: obscured` causes frontends to
mask input characters visually (like a password field). This is visual masking
only. Obscured values are stored as plain text in durable `SurfaceAction.data`,
can appear in generated action summaries, and are passed as plain arguments on
CLI invocations. Do not pass real passwords, tokens, or private keys through
surfaces.

### Frontend and protocol support

- **Web UI & TUI**: Render non-modal surfaces inline with the conversation
  without blocking the composer. Users can open an action form, fill inputs,
  and submit actions while other work proceeds.
- **CLI**: `harnx surface list` and `harnx surface act` inspect and submit
  actions against published surfaces.
- **A2A and ACP**: Do not render or accept actions for non-modal surfaces yet.
  Neither protocol provides an out-of-band user-audience channel. Streaming
  surfaces into A2A task messages or ACP session prompts would leak private
  user surfaces into model input, and their modal channels (`input_required`,
  `request_permission`) suspend turns, which non-modal surfaces intentionally
  avoid. Non-modal surfaces are omitted from A2A and ACP streams without
  failing tasks. Users can inspect and act on them from Web, TUI, or CLI.
