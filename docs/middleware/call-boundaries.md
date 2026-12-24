# Middleware call boundaries

[Documentation](../README.md) · [Tool Middleware](../middleware-guide.md)

Understand which model, script, helper, and operator calls are wrapped.

## Which calls are wrapped

- **Model calls:** yes.
- **Calls inside script tools:** yes. Calls made by custom [script tools](../script-tools.md)
  pass through configured tool middleware so policies stay effective.
- **Calls inside the model's Bash script tool:** yes. Wrapping only the outer
  `bash` tool would let inner calls bypass policy; matching inner tools are wrapped
  too.
- **Operator root calls (`harnx call`):** yes. Operator consent doesn't bypass
  middleware denial or rewriting.
- **Lifecycle hook tool calls:** yes. Calls made by hook scripts pass through
  configured tool middleware so policy and credential injection stay effective.
  See the [Hooks Guide](../hooks/lifecycle.md#calling-tools).
- **Middleware's allowlisted helper calls:** no. They use the inner-call machinery
  with middleware disabled, preventing recursion. They still obey tool admission
  and cancellation. Helper calls don't publish separate outer-call UI events.

Declare helpers with `tools:`; an unlisted tool is unavailable. Bash helper
commands use the same generated flags and `--json` input as the Bash script tool.
Python uses `tools.NAME(...)`, described [below](#calling-tools-from-python).
Tool selectors don't grant host capabilities beyond the selected tool's own
permissions.

An inner-script call reaching `confirm` fails with `needs approval`, and one
reaching `interact` with `needs user input`, even with `on_error: allow` (see
[Human approval and inner calls](../script-tools.md#human-approval-and-inner-calls)). It cannot suspend and replay the model's whole script.
Operator root calls auto-approve `confirm` under scoped operator consent;
`answer` can read that approval. Other interaction kinds still fail on
operator calls — `interact` names the reason and points at `harnx interact
answer` for sessions, where a pending interaction can be answered from the
CLI.

### Calling tools from Python

Each helper the entry declares in `tools:` is a function on `tools`, named as its
Bash command is: `tools.fs_read(path="RUNBOOK.md")`. Keywords are the tool's
schema property names as written, required properties may also be positional in
the schema's order, and a name Python cannot spell is passed as `**{"from": 1}`.
A tool whose name is not a Python identifier is `getattr(tools, "the-name")`, and
a tool chosen at run time is `getattr(tools, name)(**args)`. `None` for an
optional property is dropped unless its schema accepts null. The [script tools guide](../script-tools.md#python)
has the full rules. An entry without `tools:` has no `tools` object.

A call returns the tool's direct-call result, the same value a model calling the
tool gets: a text result is read as `result["content"][0]["text"]`. `call_tool`
no longer exists, and a script that uses it fails with `NameError`;
`call_tool("x", {"a": 1})` becomes `tools.x(a=1)`.

Three kinds of failure behave differently:

- **A mistake in the script** is an ordinary Python exception, raised before the
  tool runs: `AttributeError` for a tool that is not on the allowlist,
  `TypeError` for a missing or unknown argument, or a value of the wrong type or
  outside its `enum`. The script can catch it like any exception it raises. Other
  schema constraints, such as `minimum`, are left to the tool, and what it
  refuses is the next kind of failure.
- **A tool's own error** is not an exception. A recoverable error comes back as
  a result marked `is_error` (or `isError`), and the script has to check it, as
  the shipped `proxy-auth.py` does with
  `if additions.get("is_error") or additions.get("isError"):`. A middleware that
  skips the check carries on as if the call had worked.
- **A call that cannot complete** ends the run and cannot be caught, so a `try`
  around the call does not recover it. That covers a dispatch or durable-store
  failure, a cancellation, and a tool that is not allowed. The entry's
  `on_error` policy then applies.

### Helper tool servers and startup

When the worker daemon manages tool servers locally, servers hosting middleware
helper tools start automatically on session activation. You do not need to list
helper tools in the agent's `use_tools` (or the global `use_tools` fallback) just
to start their servers.

- **Active middleware sources:** The worker collects `tools:` selectors from
  every middleware entry active for the session: global `middleware:`,
  middleware declared in enabled tool-server files, and agent front matter.
  Entries removed by a later disable entry (`enabled: false`) and middleware in
  disabled tool-server files do not contribute selectors.
- **Selector matching:** Selectors follow standard `use_tools` matching rules,
  including concrete tool names, toolsets, package-qualified names, and
  wildcards (`*`). For example, `tools: ["*"]` starts every configured server.
  Matching uses the active agent's package context, identical to execution-time
  tool resolution.
- **Match patterns ignored for startup:** Tool-server selection ignores
  middleware `match` regexes. Sessions may call matching tools at any point, so
  required servers start on session activation and stay ready.
- **Direct tool commands:** `harnx call tool` and `harnx call bash` (and the
  TUI's `.call tool` and `.call bash`) start helper servers too, for the
  selected agent's middleware, or for global and tool-server middleware when no
  agent is selected. Hook helper servers aren't started, because these commands
  don't run lifecycle hooks.
- **Server lifecycle:** Servers started for middleware are reference-counted
  and linger after turns and sessions exactly like servers started for agent
  `use_tools`.
- **Unmanaged workers:** Automatic startup applies only when the worker daemon
  manages tool servers locally. On unmanaged or cloud workers where tool servers
  run externally, helper servers must run independently and be available over NATS.
- **Lifecycle hooks:** In-process event hooks (`hooks:`) also declare helper
  tools via `tools:` and start their servers on session activation. See the
  [Hooks Guide](../hooks/lifecycle.md#calling-tools).
