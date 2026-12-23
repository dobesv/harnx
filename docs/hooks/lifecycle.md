# Lifecycle hooks

[Documentation](../README.md) · [Hooks Guide](../hooks-guide.md)

Configure lifecycle events, write scripts, call helpers, and migrate legacy hooks.

Lifecycle event hooks run short Bash or Python scripts inside the harnx worker
process when a session starts, a prompt is submitted, or a turn ends. They can
inject context, reject or rewrite a prompt, and resume a stopped turn — without
spawning or supervising any external hook process.

For scripts that wrap tool calls (the old `PreToolUse`/`PostToolUse` use
cases: deny, ask, mutate arguments and results), use
[tool middleware](../middleware-guide.md). To define custom agent-facing tools
implemented as in-process Bash or Python scripts that can call other tools,
see the [Script Tools Guide](../script-tools.md). Existing Claude-protocol hook commands
can run through the [Claude hooks compatibility tool](../middleware-claude-hooks.md).

## Events and operations

| Event | When it fires | Operations | Effect |
| :--- | :--- | :--- | :--- |
| `SessionStart` | Once per session, before the first model call. Resuming a session does not fire it again. | `add_context` | Context reaches the first model call. |
| `UserPromptSubmit` | When the user submits a prompt, before it is persisted or sent to the model. | `add_context`, `block`, `rewrite_prompt` | Blocking rejects the turn; a rewrite replaces the prompt the model sees. |
| `Stop` | When the agent finishes its turn normally. | `resume` | The turn continues with the given message, bounded by `max_resume`. |
| `StopFailure` | When a turn fails. Observe-only. | — | Diagnostics are available through `event_input`. |

Every hook can also call `event_input` (read the event payload) and `fetch`
(HTTP(S) requests to the entry's allowlisted hosts). Interaction operations
(`confirm`, `save`, `next`, …) are deliberately not registered: an event hook
that calls one fails, and the entry's `on_error` policy decides what happens.

## Configuration

`hooks:` is a map from event name to a list of script entries. The same
`hooks:` block can appear at three levels:

1. **Global** (`config.yaml`): applies to every session and agent.
2. **Tool server / package** (`tool_servers/*.yaml`, package manifests): hooks
   declared by a tool server or package.
3. **Agent** (agent `.md` front-matter): applies to sessions bound to that agent.

Entries resolve per event in the order global → tool server/package → agent:

* A later entry with the same `name` replaces the earlier one in place.
* An entry `{name: ..., enabled: false}` removes the earlier entry with that
  name (it must exist — disabling an unknown hook is a config error).
* Names must be unique within one configuration file; the same name in a
  later tool-server file follows the replacement rule above, so packages
  shipping the same hook resolve to a single chain entry per event.

`max_resume` (top-level `hooks:` setting, default 3) bounds how many times
`Stop` hooks may resume a turn. An agent's value overrides the global one.

### Entry fields

| Field | Type | Description |
| :--- | :--- | :--- |
| `name` | string | Required. Unique within a level. |
| `bash` | string | Inline Bash script (mutually exclusive with `python`/`script`). |
| `python` | string | Inline Python script. |
| `script` | path | Script file (`.sh`/`.bash` → Bash, `.py` → Python), resolved relative to the declaring file's directory. |
| `tools` | list | Tool selectors the script may call. Empty (default) exposes no tools. |
| `timeout` | duration | Wall-clock limit per run (default `30s`). |
| `on_error` | `allow`/`deny` | Default `allow`. `deny` fails the event when the script run fails; valid only for `SessionStart` and `UserPromptSubmit` — elsewhere it is a config error. |
| `fetch` | list | Exact HTTP(S) hosts the script may request. Empty (default) denies all. |
| `enabled` | boolean | `false` marks a disable entry. |

Parsing is strict: unknown fields, unknown event names (e.g. `PreToolUse`), and
legacy `command:` entries all fail config load with a migration message.

### Example

```yaml
# config.yaml
hooks:
  max_resume: 1
  SessionStart:
    - name: session-context
      tools: [fs_read]
      bash: add_context "$(fs_read --path RUNBOOK.md -o text)"
  UserPromptSubmit:
    - name: no-secrets
      bash: |
        payload=$(event_input)
        case "$payload" in *password*) block "secrets are not allowed in prompts";; esac
      on_error: deny
  Stop:
    - name: keep-going
      script: hooks/keep-going.sh
  StopFailure:
    - name: audit
      python: |
        payload = event_input()
        print(payload.get("error", "unknown"))
```

An agent can override one event and disable another without touching the rest:

```yaml
# agents/example-agent.md front-matter
---
hooks:
  Stop:
    - name: keep-going   # replaces the global entry with this name
      bash: resume "finish the checklist first"
  SessionStart:
    - name: session-context
      enabled: false      # removes the global entry for this agent
---
```

## Writing hook scripts

Hooks run in the same in-process BashKit/Monty script runtime as tool
middleware. Each event's operations are registered as Bash commands and Python
functions.

**Bash** — operations are commands:

```bash
add_context "remember this"
block "not allowed"
rewrite_prompt "cleaned-up prompt"
resume "keep going"
payload=$(event_input)   # JSON string
fetch https://example.com/info
```

**Python** — operations are functions:

```python
payload = event_input()          # dict
add_context("remember this")
block("not allowed")
rewrite_prompt("cleaned-up prompt")
resume("keep going")
fetch("https://example.com/info")
```

The `event_input` payload contains `event`, `session_id`, `cwd`,
`resume_count`, and the event-specific fields:

| Event | Extra fields |
| :--- | :--- |
| `SessionStart` | `source`, `model` |
| `UserPromptSubmit` | `prompt` (the prompt as this hook sees it — rewritten if an earlier hook rewrote it) |
| `Stop` | `last_assistant_message` |
| `StopFailure` | `error`, `error_type` |

`resume` may be called with an empty message. Effects from a failed run are
discarded entirely.

## Timeouts and cancellation

Each entry's `timeout` (default `30s`) limits its script run, including tool calls
and `fetch`. A timed-out script loses its effects, and its `on_error` policy
applies. Timing out an entry does not abort the turn.

If any entry for the event declares a nonempty `tools:` list, the worker builds
one shared tool context before running the chain. This setup has a separate
budget equal to the **longest `timeout` among the entries declaring tools**.
Tool-free entries do not extend that budget. For example, tool entries with
`timeout: 2s` and `timeout: 5s` give setup up to five seconds; a tool-free entry
with the default `30s` does not change it. Successful setup leaves each script
its full configured timeout.

If setup times out, the pending setup is cancelled and is not retried during
that event. Each tool-declaring entry fails without running its script, with
`tool context setup timed out after ...`, when the chain reaches that entry.
Its `on_error` applies: `allow` skips it and continues; `deny` fails the event.
Tool-free entries still run in their normal order unless a block, resume, or
deny stops the chain. An event containing only tool-free entries never builds a
tool context.

Turn abort takes priority over context setup completion or timeout. An aborted
turn interrupts all entries, including tool-free entries, with their usual
`on_error` handling. If the turn is already aborted at dispatch, no tool context
factory or hook script runs.

## Calling tools

Hook entries can declare an opt-in `tools:` allowlist to call tools from Bash
or Python scripts. Selectors use the same syntax and resolution as agent
`use_tools` and middleware `tools:` (tool names, wildcards like `fs_*`, or
package-qualified names). An omitted or empty `tools:` list gives the script
no tools.

### Bash and Python examples

In Bash, each allowlisted tool is available as a builtin command with standard
CLI flags (`--kebab-case`, `--json`, `-o json|text`).

`add_context` takes its message as an argument rather than reading standard input,
so pass tool output using command substitution:

```bash
# Entry declares tools: [plans_get_plan]
plan_text=$(plans_get_plan --plan "cid:plan:team/main/sprint" -o text)
add_context "$plan_text"

# Or in a single statement:
add_context "$(plans_get_plan --plan "cid:plan:team/main/sprint" -o text)"
```

In Python, each tool is a function on `tools`, with the tool's property names as
keywords:

```python
# Entry declares tools: [fs_read]
result = tools.fs_read(path="RUNBOOK.md")
add_context(result["content"][0]["text"])
```

A call returns the tool's direct-call result. Required properties may also be
positional, `getattr(tools, "the-name")` reaches a tool whose name is not a
Python identifier, and `getattr(tools, name)(**args)` calls one chosen at run
time. The rules are the ones in the
[Middleware Guide](../middleware/call-boundaries.md#calling-tools-from-python). The old
`call_tool(name, args)` no longer exists; `call_tool("x", {"a": 1})` becomes
`tools.x(a=1)`.

If an entry omits `tools:`, no tool commands exist in Bash (calling one returns
command not found), and there is no `tools` object in Python.

### Allowlist and exclusions

Tools are strictly filtered before execution:

* **Host-side allowlist:** Only tools matching the entry's resolved allowlist
  can be dispatched. In Bash, unlisted tools are not registered; invoking one
  returns exit 127 (unknown command), which stops the script under the default
  `set -e`. In Python, an unlisted tool is not on `tools`: reaching it
  is an `AttributeError`, which stops the script unless it catches it. Neither
  language ever dispatches an unlisted tool.
* **Exclusions:** Interactive and agent-steering tools are never exposed to hook
  scripts, even when a selector like `*` matches them. Specifically, `bash`,
  `ask_user`, `switch_agent`, and every `*_session_handoff` tool are excluded.

### Recoverable errors vs host failures

Tool execution outcomes distinguish recoverable errors from host failures:

* **Recoverable errors return to the script:** When a tool returns a provider
  error, is blocked by tool middleware, or requests user interaction
  (`interactions are not supported here`), the tool call returns an error-flagged
  result to the script (`is_error: true` in JSON, or `result["is_error"]` and
  `result["error"]` in Python). The script keeps running, can inspect the
  result, and effects recorded afterward (such as `add_context`) still apply.
  In Bash, recoverable tool errors exit 0 and write `{"is_error": true, ...}` to
  stdout, so direct command substitution like `add_context "$(tool ...)"` injects
  the error JSON into context. Inspect the output with `jq` first:

  ```bash
  raw=$(plans_get_plan --plan "cid:plan:team/main/sprint" -o json)
  if [ "$(echo "$raw" | jq -r '.is_error // false')" = "false" ]; then
    add_context "$(echo "$raw" | jq -r '.content[0].text')"
  fi
  ```
* **Host-level failures stop the script:** In Python, a tool call that cannot
  complete ends the run and cannot be caught. Fatal evaluation errors and script
  cancellation (hook timeout or session abort) stop execution immediately in
  both languages.
  In Bash, an unlisted tool is an unknown command (exit 127), so it stops the
  script unless handled or errexit is disabled. When a run fails, all effects
  recorded during that run are discarded, and the entry's `on_error` policy
  applies (`allow` drops effects and continues to the next hook; `deny` fails
  the event).

### Interactions not supported

Hook scripts run autonomously and cannot suspend for user input. If a tool or
its middleware attempts an interaction (`confirm`, `save`, `answer`, `next`),
the call fails recoverably with an error indicating that interactions are not
supported.

### Tool middleware applies

Hook-originated tool calls pass through configured tool middleware chains.
Policy middleware, audit logging, and credential injectors (such as `proxy_auth`
or `aws_creds`) remain effective on tool calls made by hooks.

### Transcript visibility

Tool calls made by lifecycle hooks are internal helper calls. They do not
append `ToolCalls` or `ToolResults` entries to the session transcript, and they
do not produce UI tool-call events.

### Operation name collisions

A literal `tools:` selector that matches an operation registered for that event
(`event_input`, `fetch`, `add_context`, `block`, `rewrite_prompt`, `resume`) is
rejected while loading the configuration, with an error naming the hook, event,
and selector. The registered operations vary by event; for example, `resume` is
an operation for `Stop`, not `StopFailure`. Globs and toolset references aren't
expanded during config loading, so collisions they select are still rejected at
runtime (`allowlisted tool collides with an event-hook operation`). Neither
command runs, effects are dropped, and `on_error` applies.

### Helper tool server startup on workers

When the NATS worker daemon manages tool servers locally, servers required only
by hook `tools:` selectors start automatically on session activation. You do not
need to list hook tools in the agent's `use_tools` to start their servers.

Selectors are gathered across enabled hook entries for all four events
(`SessionStart`, `UserPromptSubmit`, `Stop`, `StopFailure`). Disabled entries
contribute nothing. If hook configuration fails to resolve, the worker logs a
warning and continues starting servers for agent and middleware selectors.

### Downgrades and rollback

Configuration parsing rejects unknown fields (`deny_unknown_fields`). If you
roll back to an older harnx version that lacks hook tool support, any hook entry
declaring `tools:` will fail config load. Remove `tools:` from hook entries
before downgrading.

## Composition

Hooks run sequentially in declaration order, per event:

* `add_context` texts accumulate in order.
* A later `rewrite_prompt` replaces an earlier one; following hooks see the
  rewritten prompt through `event_input`.
* The first `block` stops the chain, skips later hooks, and discards all
  accumulated context for the event.
* The first `resume` wins; remaining `Stop` hooks are skipped.
* With `on_error: allow` a failed run's effects are dropped, you see a
  [warning](#when-a-hook-fails) and later hooks still run. With `on_error: deny` the event fails with an error naming the
  hook.

## When a hook fails

A hook fails when its script can't finish: a command it calls doesn't exist, it
exits nonzero, it raises an exception, its tools can't be set up or it times
out. With `on_error: allow` (the default) the turn goes on as if the hook
weren't configured, and you see one warning per failed run. The warning names
the event, the hook and the reason, for example the command that wasn't found:

- **CLI:** on stderr.
- **TUI:** as a `⚠` line in the transcript.
- **Web UI:** above the message box, until you send the next prompt.
- **ACP clients:** as a `⚠` message.

Warnings are live only. They aren't saved in the session, so reopening it
doesn't show them again. Long script output is shortened in the warning; the
worker log keeps all of it.

A hook that calls `block` or `resume` did its job and causes no warning, and
neither does one stopped because you interrupted the turn. With
`on_error: deny` the failure is reported as an error instead.

Scripts run in harnx's built-in Bash and Python, so programs installed on your
machine aren't available as commands. See [Calling tools](#calling-tools).

## Where added context goes

Context from `SessionStart`/`UserPromptSubmit` hooks is appended to the
conversation as its own durable user row and reaches the next model call —
including mid-turn rounds and NATS HA worker turns, where the prompt itself is
folded out of the durable log (issue #2198).

The row carries a reserved `hook-context-v1-<uuid>` message id, so harnx never
treats it as an executable prompt or pending input. Binaries from before this
prefix existed classify such rows as ordinary user prompts. In a mixed-version
cluster sharing session logs, upgrade every session-log reader before enabling
event hooks that call `add_context` — the same reader-first ordering as the
[middleware rollout](../middleware/deployment.md#cluster-rollout-and-rollback).

`rewrite_prompt` replaces the prompt in the persisted user row on a local
turn. On a NATS worker turn the append-only durable log keeps the original
text; the rewrite is applied to the folded rows in memory and re-derived if the
hook chain runs again (`rewrite_durable_prompt_rows` in
`crates/harnx-runtime/src/agent_loop.rs`).

## Legacy process hooks

`hooks:` previously configured external hook-server processes (`command:`
entries, `entries:` lists, `PreToolUse`/`PostToolUse`/`InstructionsLoaded`/`
`CwdChanged` events) supervised over NATS. That configuration model is gone:
a legacy entry now fails config load with a message pointing at its
replacement. Migration:

* **Tool gating / mutation** (`PreToolUse`, `PostToolUse`): use
  [tool middleware](../middleware-guide.md). Claude-protocol commands run through
  the [Claude compatibility adapter](../middleware-claude-hooks.md).
* **Lifecycle events** (`SessionStart`, `UserPromptSubmit`, `Stop`,
  `StopFailure`): use the in-process entries described above.
* **`harnx-sandbox-run`** uses `--hook environment <COMMAND> [ARGS...] \;`
  to query native credential/proxy environment tools over MCP stdio. Legacy
  JSONL adapters were removed; helper services stay alive until the command exits.
