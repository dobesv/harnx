# Inspecting and calling tools

[Documentation](../README.md) · [Command-Line Guide](../command-line-guide.md)

List or call tools and scripts, including standalone MCP bridge commands.

### `harnx list tools [<pattern>] [--json]`

Lists available tools, optionally filtered by a selector pattern.

- **`<pattern>`**: Optional tool or toolset selector (for example, `fs_*`, `packaged_read`, or `*`). If omitted, lists all available tools.
- **`--json`**: Outputs a JSON array of complete tool declarations (`ToolDeclaration` objects including `name`, `description`, `parameters`, `mcp_tool_name`, `mcp_server_name`, `call_template`, `result_template`, `idempotent_hint`, `read_only_hint`, `kind`, and `coalesce`, the tool's `harnx:coalesce` display-folding rule or `null`).
- **Default output**: Human-readable format listing each tool with its name, description, runtime metadata, and formatted JSON input schema. If no tools match, prints `No tools found.`.
- **Targeting an agent**: Accepts `-a <agent>` / `--agent <agent>` (including `<agent>@<cluster>`) to list tools available under that agent's configuration and allowlist.

### `harnx info tool <name> [--json]`

Inspects the metadata and parameter schema for a specific tool.

- **`<name>`**: Exact name of the tool to inspect.
- **`--json`**: Outputs the complete tool declaration as JSON.
- **Default output**: Human-readable display showing the tool name, description, runtime metadata, and formatted JSON input schema.
- **Targeting an agent**: Accepts `-a <agent>` / `--agent <agent>` to inspect tools available in that agent's context.
- **Exit status**: Exits **0** if the tool is found, or **1** if the tool is not found or not available in the selected context.

### `harnx call tool <name> <args-json> [--json]`

Executes a tool directly without running an LLM model turn or creating an inference turn.

- **`<name>`**: Exact tool name to execute.
- **`<args-json>`**: Tool arguments as a JSON object, passed as a single quoted shell argument (for example, `'{"path": "README.md"}'`).
- **`--json`**: Outputs the complete tool result payload as JSON. Preserves all result structures, including text blocks, images, binary attachments, structured content (`structuredContent`), error flags (`isError`), partial indicators (`partial`), and extension metadata (`_meta`).
- **Default output**: For plain text string results, prints the text content directly; for structured or complex results, prints pretty-printed JSON.

#### Flag Placement and Agent Selection

- **`--json` placement**: `--json` is a subcommand-level option for `info tool`, `list tools`, and `call tool`. Place it after the command arguments:
  ```sh
  harnx info tool fs_read --json
  harnx list tools "fs_*" --json
  harnx call tool fs_read '{"path": "file.txt"}' --json
  ```
- **`--agent` / `-a` placement**: Can be placed before the subcommand or after it:
  ```sh
  harnx -a coder info tool fs_read
  harnx info tool fs_read --agent coder
  harnx call tool fs_read '{"path": "file.txt"}' -a coder@cluster
  ```
- **With `--agent`**: Resolves tools using the named agent's configured toolsets, packages, allowlist, and NATS cluster. Tool execution runs on the agent's worker and appends subagent progress to an empty caller transcript, without running a root model turn.
- **Without `--agent` (no-agent mode)**:
  - Direct tool inspection and invocation do not default to an arbitrary agent.
  - Instead, the CLI opens a virtual-session tool reservation (`ToolReservationHandle`) scoped strictly to the requested tool or pattern.
  - The CLI runs a strict discovery scan with a private catalog, confirms scope admission, and watches for cluster changes.
  - When the command finishes, the CLI explicitly closes the reservation before terminating the local worker. If connection to the broker is lost, release is best-effort and the reservation is reclaimed by its server-side TTL.

#### Argument Validation and Shell Quoting

The `<args-json>` argument must parse to a JSON object (`{...}`). Validation occurs immediately during CLI argument processing, before loading configuration, launching background workers, or reserving tools. Passing invalid JSON or a non-object JSON value (such as arrays, numbers, strings, or booleans) fails immediately with exit status 1.

Always quote the argument so your shell does not split on spaces or interpret quotes:
```sh
# Correct: quoted JSON object
harnx call tool bash_exec '{"command": "echo \"two words\""}'

# Fails validation before worker startup (not an object):
harnx call tool bash_exec '["echo", "two words"]'
```

#### Timeouts and Cancellation

- **`--timeout-secs <SECONDS>`**: Sets a maximum execution duration for the command.
- **Default timeout**: Unlike `harnx prompt` (where 0 or omitting the flag means unlimited execution), tool commands use a bounded default timeout of **600 seconds** (10 minutes) when `--timeout-secs` is omitted or passed as `0`.
- **Cancellation (`Ctrl+C`) and timeout expiration**:
  - Sets an internal abort signal and allows a 10-second drain window for in-flight calls to settle.
  - If output was produced during the drain, it is emitted to stdout.
  - The command terminates with exit code **1** and prints an advisory to stderr:
    - `error: Operator tool command cancelled; outcome may be unknown`
    - `error: Operator tool command timed out; outcome may be unknown`
  - Tool execution is never automatically replayed. Because the external tool may have partially executed or completed before cancellation settled, the command reports an unknown outcome rather than claiming success.

#### Error Handling and Output Contracts

- **Exit codes**: Returns **0** on successful execution; returns **1** on any failure (argument validation error, missing tool, tool execution error, middleware rejection, timeout, or reservation failure).
- **`--json` parseability**: In `--json` mode, stdout remains valid, parseable JSON on all exit paths:
  - If the tool provider returned an error or partial result, that exact JSON payload is written to stdout.
  - If failure occurred before a tool result was produced (for example, bad arguments, invalid configuration, or discovery errors), stdout contains `{"isError": true, "error": "<message>"}`.
  - In all failure cases, a human-readable diagnostic is printed to stderr (`error: <message>`).
- **Partial results**: If a tool returns a payload flagged with `"partial": true` or `"resultType": "partial"`, Harnx emits the payload but treats the call as a failure (exit code 1). Partial execution is never reported as success.

#### Scoped Consent and Approval Isolation

Tool execution through `harnx call tool` runs with scoped operator consent:

- **Root operator invocation auto-approval**: When an operator runs `harnx call tool`, any confirmation requested by tool middleware (`confirm`) is automatically approved for that specific tool call ID. Because the human operator directly initiated the call, no second interactive approval prompt is presented.
- **Middleware `deny` enforced**: A middleware script that invokes `deny <reason>` (or exits nonzero with `on_error: deny`) is strictly enforced. The tool is blocked immediately, returning a blocked tool result and exiting with code 1.
- **Middleware argument mutations and schema validation**: Any argument mutations performed before calling `next` in middleware are applied before execution, and tool input schemas are validated normally.
- **Nested approval isolation**: Root consent applies only to the root tool call ID. If the invoked tool spawns nested sub-agents or secondary tool calls, those nested calls do not inherit root approval. In the non-interactive CLI environment, nested approval requests safely defer or decline rather than executing unconfirmed.

### `harnx call bash '<script>' [--tools <selectors>] [--json]`

Executes a BashKit script directly against real tools in an isolated subshell with an in-process virtual filesystem (`/tmp`), without running an LLM model turn or creating an inference turn.

```sh
# Agentless invocation with static tool inference
harnx call bash 'fs_read --path README.md | grep -i usage'

# Python script: the shebang selects embedded Python, and `tools.fs_read` is inferred
harnx call bash '#!/usr/bin/env python3
print(tools.fs_read(path="README.md"))'

# Explicit tool selection (disables inference; shell redirection writes to the in-memory virtual filesystem, not host)
harnx call bash --tools 'fs_{read,write}' 'fs_read --path in.txt > out.txt'

# Additive explicit selection with a named agent
harnx -a coder call bash --tools fs_find 'fs_find --pattern "*.rs"'

# Pure shell script (pass --tools '' to guarantee no tool servers are claimed or started)
harnx call bash --tools '' 'echo "hello from bashkit"'
```

- **`<script>`**: Required positional BashKit script, passed as a single quoted shell argument. Hyphens inside the script stay script content (for example, tool flags like `fs_read --path file.txt` or shell switches like `grep -i usage`). There is no stdin, file, or multiline input mode. Files created via shell redirection (like `> out.txt`) reside in the temporary in-memory filesystem and disappear when the script finishes; modifying persistent host files requires host-aware tools (such as `fs_write`).
  - **Inner tool parameters**: Inner tools are schema-derived and map property names to kebab-case named options (such as `fs_read --path <file>` or `fs_write --path <file> --content <text>`). Multiword property names convert to kebab case: for example, `old_text` becomes `--old-text`, and passing `--old_text` is rejected as an unknown flag. Schema parameters have no single-dash short aliases (`-p`). Inner commands accept `-o json` or `-o text` to control output rendering. Inner tools do not accept positional arguments; passing positional arguments causes a tool usage error.
- **`--tools <selectors>`**: Repeatable option accepting comma-separated tool selectors (for example, `--tools fs_read,fs_write` or `--tools 'fs_{read,write}'`). Passing any explicit selector disables static inference. Commas inside braces are preserved during splitting. Note that `--tools` does not provide a `-t` short alias to prevent collisions; the existing global `--tool` and `-t` flags remain supported and merge additively with `--tools`.
- **`--json`**: Prints the complete result as a single JSON object, including the inner-call trace. The command exits 0 or 1.
- **Default output**: The script's stdout and stderr go to the command's stdout and stderr, and the command exits with the script's status. A script that hits its time limit exits 124 and a cancelled one exits 130, each with an `error:` line on stderr. A failure the script didn't cause, such as a tool server cleanup failure, also prints an `error:` line and exits non-zero. Output over the size limit is cut and noted on stderr as `harnx: stdout truncated`.

#### Tool Selection Contract

Harnx resolves startup server claims and admitted inner tools according to caller mode and selection intent:

| Caller / Mode | Startup Claims | Admitted Inner Tools |
|---|---|---|
| **Agentless CLI Inferred** (no `--agent`, no `--tools`) | Literal command names ($L$) | Exact literal intersection of $L$ with discovered inventory; no glob or toolset authorization |
| **Agentless CLI Explicit** (`--tools <selectors>`) | Explicit selectors ($E$) | `Resolve(E)` |
| **Named CLI Inferred** (`-a <agent>`, no `--tools`) | Literal command names ($L$) | `Resolve(U ∪ B)` |
| **Named CLI Explicit** (`-a <agent>`, `--tools <selectors>`) | $U ∪ B ∪ E$ | `Resolve(U ∪ B ∪ E)` |

When a command claims servers this way, it also starts the servers that host [middleware helper tools](../middleware/call-boundaries.md#helper-tool-servers-and-startup). This never widens the admitted inner tools.

- **Agentless Inferred**: Harnx runs bounded static analysis on the script AST before startup to extract literal command names ($L$). It claims only those names to start backing servers. Admission requires an exact literal-name match against discovered tool declarations. Literal command names are never expanded as globs or toolsets (for example, writing `fs_*` in the script will not authorize `fs_read`). If a configured toolset has the same name as an inferred command, the toolset takes precedence over the literal in selector resolution, including for `--tools`; rename or remove the colliding toolset to select the literal tool. Builtins like `echo` are inferred as literal names, so a builtin matching a configured toolset can claim and start that toolset's servers (admission remains bounded to exact literal matches). In agentless mode, `--tools ''` guarantees no tool servers are claimed or started. Unrelated warm servers do not widen admission.
- **Agentless Explicit**: Providing `--tools` disables static inference. In agentless mode, an empty selector (`--tools ''`) runs as pure shell with an empty inner tool catalog, rather than falling back to inference.
- **Named Inferred**: For a named agent (`-a <agent>`), static analysis claims literal names $L$ for server startup, but admission is strictly bounded by the agent's configured `use_tools` ($U$) and `bash_tools` ($B$). Inferred names never widen the agent's permissions beyond its configured tools.
- **Named Explicit**: When `--tools` is provided with a named agent, explicit selectors $E$ are additive to the agent's configured $U$ and $B$, admitting `Resolve(U ∪ B ∪ E)`. If an empty selector (`--tools ''`) is passed with a named agent, it disables static inference while preserving the agent's configured $U$ and $B$ (admitting `Resolve(U ∪ B ∪ ∅) = Resolve(U ∪ B)`); it does not strip the agent's configured tools into pure shell.
- **Worker version**: Named agent invocations execute on the tool worker, so the worker must run the same release as the CLI. A worker built before Bash support rejects the command with a clean error instead of executing it or hanging. Agentless invocations run in-process in the CLI and do not depend on the worker version.

#### Static Inference Limitations and the `--tools` Remedy

Tool inference uses bounded static AST analysis via BashKit. It parses script structure without executing the script.

- **Python scripts**: A script whose first line is a `python` or `python3` shebang is [run as Python](../agents/tools.md), so Harnx scans its text for `tools.NAME` instead of parsing it as Bash. Any other use of `tools`, such as `getattr(tools, name)` or `t = tools`, can hide a call and prints the `--tools` warning. A `tools.NAME` in a comment or string counts as a name. Python syntax errors are reported when the script runs. A Bash script's `python3 -c` or heredoc body is not inspected.
- **Unsupported shebangs**: A shebang for any interpreter other than Python, `bash` or `sh` fails before workers launch.
- **Dynamic commands**: Variables (such as `$cmd` or `${TOOL}`) cannot be resolved to tool names.
- **Command wrappers**: Wrapper commands (such as `env FOO=1 fs_read`) record `env`, not `fs_read`.
- **Interpreter reentry**: Commands like `eval 'fs_read'` or `source script.sh` are flagged as reentry; their inner arguments are not inspected.
- **Truncation**: Scripts that exceed analysis limits (4096 recorded command and redirect nodes or 100,000 fuel operations) are truncated.
- **Failure semantics**: Opaque, dynamic, or truncated scripts never fall back to wildcard or all-server discovery. For inferred tool selection, syntax errors in the script fail fast immediately during CLI argument processing, before launching workers or reserving tools. Explicit selection (`--tools`, `--tool`, or `-t`) skips static syntax analysis, so an invalid script reaches tool reservation and worker startup before failing when the script executes.
- **Remedy**: Whenever a script uses variables, command wrappers, `eval`, or dynamic constructs, pass explicit selectors via `--tools` (for example, `harnx call bash --tools fs_read 'cmd="fs_read --path file.txt"; eval "$cmd"'`). When analysis is opaque or detects a wrapper, the CLI prints a warning to stderr suggesting `--tools`.

#### Scoped Operator Consent and Inner Auto-Approval

Scripts run under root operator consent:

- **Operator inner call auto-approval**: When an operator runs `harnx call bash`, any confirmation requested by tool middleware (`confirm`) for an inner tool call is automatically approved. Unlike normal agent turns, the operator script does not prompt interactively for inner calls.
- **Contrast with agent scripts**: Normal agent Bash scripts fail closed with exit code 126 (`needs approval: <tool>; call it directly instead of from bash`) when an inner tool requires confirmation.
- **Middleware `deny` enforced**: A middleware that denies an inner tool call blocks it. The inner command exits with status 126 and writes `blocked: <reason>` to stderr (with empty stdout); it does not return a JSON object to the script. By default, BashKit enables `set -e`, so an unhandled denial stops the script and the CLI exits with status 126. Scripts can use `set +e` to handle the inner status; if a later command succeeds and the script finishes with status 0, the CLI exits 0.
- **Control tools excluded**: Control tools (`bash`, `switch_agent`, `ask_user`, and `*_session_handoff`) are excluded from the inner catalog and cannot be invoked from inside the script.
- **Child agent isolation**: If an inner tool invokes a child agent or triggers delegated sub-agent turns, those child sessions retain their own normal confirmation policies and do not inherit operator auto-approval.

#### Output Formatting and Process Exit Codes

- **Process exit code**: Without `--json`, the CLI process exits with the script's exit status (see Default output above). With `--json`, it exits **0** when the script succeeds and **1** otherwise.
- **Script exit status in payload**: The script's actual exit status is preserved in the tool result payload: successful runs expose `exit_code` at the top level (for example, `{"exit_code": 0, ...}`), while failed runs expose it under `partial_result.exit_code` (for example, `{"partial_result": {"exit_code": 7, ...}}`).
- **`--json` format**: In `--json` mode, successful runs and runtime errors handled by the execution runner emit a single JSON object on stdout (including tool-reported errors and provider results). If an error occurs inside the runner before a result is produced (such as a tool reservation failure or worker connection error), stdout outputs `{"isError": true, "error": "<message>"}` with exit code 1. However, early script syntax analysis errors during CLI argument processing fail fast before the runner starts: these print an error message to stderr and exit with code 1, leaving stdout empty.

#### Timeouts, Cancellation, and Budget Caveats

- **Default timeout (600s envelope)**: When `--timeout-secs` is omitted or passed as `0`, the operator execution envelope defaults to **600 seconds** (10 minutes). Unlike `harnx prompt`, direct tool and script calls do not run indefinitely with a 0 or unset timeout.
- **Positive timeout**: Passing a positive `--timeout-secs` sets the script execution deadline. However, named worker execution is independently wrapped by the worker at its 600-second deadline; positive timeouts cannot extend execution beyond that 600-second operator envelope.
- **Cancellation (`Ctrl+C`)**: Signals an abort, allows a 10-second drain window, releases tool reservations, and prints an `error:` line on stderr, without replay. Without `--json` the exit status is 130 when the script reports the cancellation within the drain window and 1 otherwise; with `--json` it is 1.
- **Token budget caveat**: The CLI `--token-budget` option is parsed from global flags but is not forwarded to direct tool or script execution. Direct operator calls do not enforce token limits or create per-inner fresh token budgets.

## Standalone MCP Bridge Inspection and Invocation (`harnx-mcp-bridge`)

`harnx-mcp-bridge` wraps external stdio-based Model Context Protocol (MCP) servers and exposes them over NATS. For diagnostics and scripting, the bridge also supports standalone tool listing and direct tool invocation without requiring NATS.

### Syntax

All bridge options must precede the `--` separator. The command and arguments that launch the child MCP server follow `--`:

```sh
# List tools advertised by an external MCP server
harnx-mcp-bridge --list-tools [--enable-tool <glob>] [--tools-list-patch <jaq> ...] [--name <server-name>] -- <command> [args...]

# Invoke a tool directly
harnx-mcp-bridge --call-tool <tool-name> [--tool-args <json-object>] [--enable-tool <glob>] [--tools-list-patch <jaq> ...] [--tool-call-patch <jaq> ...] [--tool-result-patch <jaq> ...] [--name <server-name>] -- <command> [args...]
```

### Options

- **`--list-tools`**: Starts the wrapped server, performs the initial MCP handshake, prints the advertised tools (including descriptions and hints), and exits. Incompatible with `--call-tool`.
- **`--call-tool <name>`**: Starts the wrapped server, invokes the named tool with arguments, prints the JSON result (bounded by the result limit) to stdout, and exits. Incompatible with `--list-tools`.
- **Output-policy flags** (`--max-result-bytes`, `--result-shape`, `--no-retain-result`, `--no-result-outline`, `--tool-result-policy`): Bound oversized results, here as well as when serving. See [Bounding Large Results](../configuration/tool-servers.md#bounding-large-results-output-policy-flags).
- **`--tool-args <json-object>`**: Arguments for the tool call as a JSON object (for example, `'{"timezone": "UTC"}'`). Defaults to `{}` if omitted. Requires `--call-tool`.
- **`--enable-tool <glob>`**: Repeatable filter pattern. When specified, only matching tools can be registered, listed, or called. If `--call-tool` targets an excluded tool, execution is rejected before invocation.
- **`--tools-list-patch <jaq>`**, **`--tool-call-patch <jaq>`**, **`--tool-result-patch <jaq>`**: Repeatable, CLI-only `jaq` expressions (no env-var equivalents) applied in order to `tools/list` results, outgoing `tools/call` params, and completed `tools/call` results across NATS serving, `--list-tools`, and `--call-tool`. See [Patching MCP Messages](../configuration/tool-servers.md#patching-mcp-messages---tools-list-patch---tool-call-patch---tool-result-patch).
- **`--name <server-name>`**: Server name. Required when serving over NATS; optional for standalone inspection and invocation (defaults to `mcp-diagnostic`).

### Argument Validation and Quoting

The `--tool-args` value must parse to a JSON object (`{...}`). Validation occurs before spawning the child process:
- Passing invalid JSON or non-object JSON values (arrays, strings, numbers, booleans, or null) fails immediately with exit status 1 and prints an error to stderr.
- Quoting the JSON argument prevents shell word-splitting.

```sh
# Correct: quoted JSON object
harnx-mcp-bridge --call-tool search --tool-args '{"query": "rust"}' -- npx -y @modelcontextprotocol/server-everything

# Rejected before spawn (array instead of object):
harnx-mcp-bridge --call-tool search --tool-args '["rust"]' -- npx -y @modelcontextprotocol/server-everything
```

### Output and Error Contracts

- **Successful execution**: Prints the MCP `CallToolResult` JSON object to stdout and exits with status **0**. A result within the limit is printed unchanged. A direct call has no session to keep an original in, so a result over the limit is replaced by a bounded preview marked "original not retained"; it still exits **0**, so check the output rather than the exit status if truncation matters.
- **Tool-reported failure (`isError: true`)**: Prints the `CallToolResult` JSON object to stdout, prints `error: tool '<name>' reported isError: true` to stderr, and exits with status **1**. Payloads within the limit (text, images, embedded resources, structured content, and metadata) are preserved; an oversized one is previewed the same way as a success and keeps `isError: true`.
- **Non-complete results**: If a tool returns a payload containing a `resultType` other than `"complete"` (such as `"partial"`), the command exits with status **1**.
- **Protocol, transport, and discovery errors**: If the child fails to start, the handshake fails, the tool is not found, or the transport disconnects, the error is written to stderr and the command exits with status **1**. No fabricated tool result is emitted to stdout.

### Standalone Mode and Environment Isolation

- **No NATS connection**: Standalone `--list-tools` and `--call-tool` invocations do not connect to NATS or publish registrations.
- **Environment isolation**: Before spawning the child process, `harnx-mcp-bridge` strips `HARNX_SERVER_SCOPE`, `HARNX_NATS_URL`, `HARNX_NATS_TOKEN`, `HARNX_NATS_USER`, and `HARNX_NATS_PASSWORD` from the child environment. If the wrapped child command itself requires NATS (such as a native Harnx tool server running in stdio mode), pass those variables explicitly to the child command (for example, `-- env HARNX_NATS_URL=nats://127.0.0.1:4222 harnx-time-tools --mcp-stdio`).
- **Session-identity limitations**: Tools that require caller session identity (such as attachment creation tools) fail clearly with an error when run through the stdio bridge, because stdio bridge invocations have no session identity context.
- **Process cleanup**: The bridge manages the child process with `ChildProcessManager`. The child is explicitly stopped and reaped on all exit paths (success, tool error, protocol failure, or startup error), with `kill_on_drop` fallback to prevent orphaned processes.
