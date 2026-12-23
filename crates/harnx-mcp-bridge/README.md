# harnx-mcp-bridge

`harnx-mcp-bridge` bridges external Model Context Protocol (MCP) servers communicating over stdio to NATS, making them available as native Harnx tool servers within a `HARNX_SERVER_SCOPE`.

In addition to serving over NATS, `harnx-mcp-bridge` provides standalone commands to inspect tools and invoke tools directly over stdio without connecting to NATS.

## Modes of Operation

### 1. Serving over NATS

When deployed with `--name` and standard NATS environment variables (`HARNX_NATS_URL`, `HARNX_SERVER_SCOPE`), the bridge starts the wrapped child process, completes the MCP initialization handshake, and registers advertised tools on NATS:

```sh
harnx-mcp-bridge --name exa -- npx -y exa-mcp-server
```

Options:
- `--name <NAME>`: Server name used for NATS tool registration (required when serving). Agents call the tools as `<NAME>_<tool>`. Don't reuse an agent's name: every agent is also registered as a toolset under its name without the package prefix (`pantheon/athena` becomes `athena_session_prompt`), and calls to a bridge that shares it can reach the wrong toolset and fail, for example with `unknown sub-agent tool`.
- `--enable-tool <GLOB>`: Restrict advertised tools to matching glob patterns (repeatable).
- `--metrics-addr <ADDR>`: Prometheus metrics endpoint (e.g. `:8456`).
- `--healthz-addr <ADDR>`: Healthz readiness check endpoint (e.g. `:8457`).

### 2. Standalone Tool Listing (`--list-tools`)

Diagnose child server startup, handshake, and tool discovery without connecting to NATS:

```sh
harnx-mcp-bridge --list-tools -- npx -y @modelcontextprotocol/server-everything
```

The bridge launches the child, initializes the MCP session, queries `tools/list`, prints advertised tools with descriptions and hints to stdout, shuts down the child cleanly, and exits with code 0.

Add `--format json` (before `--`) to print the listing as JSON instead, in the same shape as the native tool servers' `--list-tools --format json`: the server name in `server` and each tool's spec in `tools`. The server name is `--name` when given and `mcp-diagnostic` otherwise, so pass the `--name` the server is deployed with. `harnx validate` uses this output to check tool names.

```sh
harnx-mcp-bridge --list-tools --format json --name everything -- npx -y @modelcontextprotocol/server-everything
```

### 3. Standalone Direct Tool Invocation (`--call-tool`)

Execute a specific tool directly on the wrapped MCP server:

```sh
harnx-mcp-bridge --call-tool echo --tool-args '{"message": "hello"}' -- npx -y @modelcontextprotocol/server-everything
```

- `--call-tool <NAME>`: Exact tool name to invoke (incompatible with `--list-tools`).
- `--tool-args <JSON_OBJECT>`: JSON object passed as tool arguments. Defaults to `{}` if omitted. Requires `--call-tool`.
- The child MCP command and arguments must follow the explicit `--` separator. Bridge flags must appear before `--`.

## Argument Validation and Quoting

Tool arguments passed to `--tool-args` must be a valid JSON object (`{...}`):
- Non-object JSON (such as arrays, strings, numbers, booleans, or null) and malformed JSON are rejected before spawning the child process.
- The argument must be quoted to prevent shell word splitting.

## Output and Exit Status

- **Success**: Emits the bounded MCP `CallToolResult` as compact JSON to stdout and exits with code `0`. Results within the limit retain all content and fields unchanged. An oversized successful result is replaced by a bounded preview marked "original not retained" and still exits `0`.
- **Tool Error (`isError: true`)**: Emits the bounded result to stdout, logs `error: tool '<name>' reported isError: true` to stderr, and exits with code `1`. This follows the tool's own `isError`, whether or not the result was bounded.
- **Incomplete Result**: If a tool returns a `resultType` other than `"complete"` (such as `"partial"`), the bridge exits with code `1`.
- **Protocol & Transport Errors**: Initialization failures, protocol violations, unknown tool names, and transport disconnects print diagnostics to stderr and exit with code `1`. No fabricated tool result is emitted to stdout.

## Tool Filtering

The repeatable `--enable-tool <GLOB>` option applies across all modes:
- In NATS serving mode, only matching tools are registered.
- In `--list-tools` mode, only matching tools are displayed.
- In `--call-tool` mode, targeting an excluded tool is rejected before invocation: `error: tool '<name>' is excluded by --enable-tool`.

## Message Patches

Three repeatable, CLI-only options (no environment-variable equivalents) rewrite MCP messages with [jaq](https://github.com/01mf02/jaq) expressions. Use them to adapt a third-party server without changing it, for example to hide a parameter from the model and fill it in on every call. They apply in all three modes. Each flag can be given several times; the expressions run in order, each one getting the previous one's output.

- `--tools-list-patch <JAQ>`: runs on the `tools/list` result page received from the server, before `--enable-tool` filtering, `outputSchema`/`timeout_secs` mapping, and registration.
- `--tool-call-patch <JAQ>`: runs on the typed `CallToolRequestParams` harnx hands to `rmcp` (`{name, arguments?, _meta?, inputResponses?, requestState?}`) as the last step before sending, after the bridge has added `_meta` and MRTR fields for a resumed call. (`rmcp` may add SDK-owned metadata when sending.)
- `--tool-result-patch <JAQ>`: runs on each completed `CallToolResult` before result limits, attachment retention, and conversion for harnx. MRTR `input_required` challenges and protocol errors aren't patched. A result patch may rewrite any field, including `isError`.

Each expression sees only its message, in the MCP wire format (camelCase, e.g. `.inputSchema`, `.arguments`, `.content`). It must produce exactly one value, and that value must still parse as the same MCP message type; there's no other validation.

Hide `subId` from the model and inject it on every call:

```sh
harnx-mcp-bridge \
  --tools-list-patch '.tools |= map(if .inputSchema.properties.subId then del(.inputSchema.properties.subId) | .inputSchema.required |= ((. // []) - ["subId"]) else . end)' \
  --tool-call-patch '.arguments = ((.arguments // {}) + {subId: "my-subscription"})' \
  -- my-mcp-server
```

Caveats and limits:

- **`jaq` null-path assignment**: Unlike `jq`, `jaq` fails when assigning through a missing or `null` parent (`.arguments.subId = "x"` fails when a tool is called without `arguments`). Initialize missing parent objects with `// {}` first, as shown above.
- **Blocking and renaming**: Dropping a tool in `--tools-list-patch` hides it from listings, while blocking a direct call is done with an erroring `--tool-call-patch` (for example, `if .name == "x" then error("blocked") else . end`). Renaming a tool in `--tools-list-patch` needs a matching `--tool-call-patch` to map `.name` back before calling the server.
- **Trusted operator code**: Host-effect builtins (`env`, `now`, `debug`, `stderr`, `halt`, `halt_error`, `input`, `inputs`, `localtime`, `strflocaltime`, `strptime`), `$variables`, and `import`/`include` are disabled, and stages are bounded to `32` expressions per flag, `4,096` bytes per expression, `8 MiB` per document, and depth `128`, with no CPU or time bound.

Failures:

- An expression that doesn't compile makes the bridge exit non-zero before it starts the child.
- A failing `--tools-list-patch` fails startup (or `--list-tools`).
- A failing `--tool-call-patch` returns a recoverable tool error and the server is not called.
- A failing `--tool-result-patch` returns a recoverable tool error in place of the result.

Error messages name the flag, which expression failed (`--tool-call-patch patch 1 of 2 failed during evaluation`) and the kind of failure only. They never include message contents such as arguments or results, since those may hold user data or credentials. Call and result patch failures are also logged as warnings with the same text and the configured server name. The requested tool name isn't logged, since the caller chose it and nothing has checked it.

Patches aren't a secret channel. Expressions, including any literal values in them, can show up in the process argv (visible to `ps` and in tool-server config), in worker diagnostics that print a server's command line, and in `rmcp` trace logs of the patched messages. Don't put credentials or other secrets in patches.

## Child Environment and Isolation

- **NATS Environment Stripping**: `harnx-mcp-bridge` strips `HARNX_SERVER_SCOPE`, `HARNX_NATS_URL`, `HARNX_NATS_TOKEN`, `HARNX_NATS_USER`, and `HARNX_NATS_PASSWORD` from the child process environment before spawning. If the child process itself requires NATS connectivity (e.g., a native Harnx toolset server running in stdio mode), pass those variables explicitly to the child command:
  ```sh
  harnx-mcp-bridge --call-tool get_current_time -- env HARNX_NATS_URL=nats://127.0.0.1:4222 harnx-time-tools --mcp-stdio
  ```
- **Session Identity**: Tools requiring caller session identity (such as attachment creation tools) fail clearly when called via stdio bridge, because standalone stdio invocations carry no session identity context.
- **Process Lifecycle**: The bridge uses `ChildProcessManager` to manage child processes. On completion or error, the bridge explicitly stops and reaps the child process. `kill_on_drop` provides fallback protection against process leaks.

## MRTR Input-Required Support

When connecting to external MCP servers, the bridge probes `server/discover` and negotiates the MCP 2026-07-28 protocol revision (Model-Resolved Tool Responses / MRTR, SEP-2322) when the server offers it. Older servers that only support the legacy `initialize` handshake continue to work unchanged without elicitation capabilities.

MRTR is a server-level capability. When a wrapped server negotiates the 2026-07-28 revision:
- Every tool listed by that server is stamped with `harnx:input_required` in its `ToolSpec`.
- During execution, an `input_required` result from `tools/call` suspends the call as a native harnx challenge (`confirm` or an A2UI form) rather than completing.
- When the user answers the challenge, the bridge re-invokes the tool, passing the accepted responses (`inputResponses`) and opaque state (`requestState`) beside the unchanged tool arguments.
- Repeated challenges are supported up to a cap of 10 rounds (`MAX_TOOL_INPUT_ROUNDS`).
- Unsupported elicitation kinds (sampling, roots, URL elicitation) fail clearly with a recoverable error instead of failing silently.

## Request Timeout Policy

MCP tool listings have no timeout field, so a wrapped server can advertise its
per-tool request-timeout policy in the tool's `_meta` under `timeout_secs`
(`harnx_toolset::TOOL_TIMEOUT_META_KEY`): seconds, with `0` meaning "no
elapsed-time deadline", matching `ToolSpec.timeout_secs`. The bridge copies the
value into `ToolSpec.timeout_secs` for its NATS registration.

- Harnx tool servers (e.g. `harnx-bash-tools --mcp-stdio`, and native toolsets
  served through `harnx_toolset_server`'s MCP adapter) advertise their native
  policy, so a bridged server runs under the same deadline behavior as the
  native NATS route. Bash `spawn`/`wait`/`exec` advertise `0`, so a nested spawn
  wait (`wait: {}`, 240-second default) returns its first execution_id-bearing
  response instead of expiring at the caller's 60-second backstop.
- Tools that advertise nothing — including third-party MCP servers — keep
  `timeout_secs: None`, which the runtime resolves to its default request
  backstop (60 seconds). Bridging never disables deadlines globally.
- Malformed values are ignored (backstop retained), not treated as `0`.
- Direct stdio clients that ignore unknown `_meta` keys are unaffected.

A wrapped tool's `outputSchema` is summarized into `harnx:output_schema`
(`harnx_toolset::OUTPUT_SCHEMA_META_KEY`): the top-level properties only, each
with its type and the first line of its description, so `help <tool>` in a
`bash` script can list the result fields. A server that sets that key itself
keeps its value.

## Result Limits and Original Attachments

Every result is limited to **131,072 bytes (128 KiB)** of compact serialized `CallToolResult`
JSON by default. This is a per-result limit, not a limit shared across calls in a
round. JSON escaping, all content parts, annotations, `structuredContent`, `_meta`
and envelope fields count. Direct CLI stdout adds a trailing newline outside the
JSON object.

The bridge takes the shared output policy flags: `--max-result-bytes` (env
`HARNX_MCP_MAX_RESULT_BYTES`; the CLI option wins), `--result-shape`,
`--no-retain-result`, `--no-result-outline` and repeatable
`--tool-result-policy <GLOB>=key:value,...`, whose first glob matching the exposed
tool name (the name `--enable-tool` matches) wins. See
[Bounding Large Results](../../docs/configuration/tool-servers.md#bounding-large-results-output-policy-flags)
for the full table. Values below 1,024 bytes are rejected before child startup.
The bridge logs the policy at startup; `--call-tool` also logs the policy in
effect for the called tool. For example:

```sh
harnx-mcp-bridge --name external --max-result-bytes 65536 -- external-mcp-server
HARNX_MCP_MAX_RESULT_BYTES=65536 harnx-mcp-bridge --call-tool list_items -- external-mcp-server
harnx-mcp-bridge --name external --tool-result-policy 'search_*=shape:json,max_bytes:16384' -- external-mcp-server
```

Fitting results pass through unchanged. With a trusted invoking session and the
existing NATS serving connection, oversized parts are handled in order:

- Text is stored as exact UTF-8 bytes with a MIME type matching its content
  (JSON, NDJSON, Markdown or plain text). The replacement names its
  `cid:media:` URL and shows a preview: a structural outline for JSON, NDJSON
  and Markdown, whose row IDs and paths work as `attachment_read` `select`
  values, or a head/tail preview for other text.
- Images, audio and embedded binary resources are decoded and stored without
  cutting base64. Their replacements are MCP `resource_link` blocks with `uri`,
  `name`, original `mimeType` and decoded byte `size`, and a description that
  says how to read the binary original.
- Unaffected siblings and representable annotations, metadata, structured content
  and original `isError` status remain unchanged. Embedded resources retain their
  original MIME, including parameters.

Attachment CIDs hash the full data URI, including MIME and base64 data, so equal
bytes with different MIME types don't overwrite each other's metadata. Images
use the same data-URI hash convention as worker attachment caches. Storage uses
`harnx_attachments` with the invoking session as owner and existing session
retention/deletion rules. No connection is opened per invocation.

If the parts don't fit together, or `structuredContent`, `_meta` or annotations
are too large, the full original result is stored as `application/json` and the
reply becomes a text-only aggregate: a preview of the whole result plus its
`cid:media:` URL. It keeps the original `isError` (false when absent) and a
small `_meta`; `structuredContent` is dropped from the reply but stays in the
stored JSON. Malformed binary data also goes this way. The final result is
reserialized to enforce the limit after all substitutions. Images inside an
aggregate JSON attachment remain recoverable in that JSON but aren't surfaced
directly to the model as images. Normal per-part image links are hydrated into
the worker cache before the next inference, including in the same turn and on
replay. This doesn't fetch arbitrary network resource links.

The bridge cap bounds each result, not the whole provider context or attachment
contents later requested by the model. Many fitting results still add up. The
shared server also bounds terminal replies against journal and broker limits;
see [oversized terminal tool replies](../../docs/nats/tool-results.md#oversized-terminal-tool-replies).
That guard doesn't impose the bridge's presentation cap on native tools.

Use `attachment_read` with `view=outline` and `select` to read part of a stored
JSON, NDJSON or Markdown original, or `byte_offset`/`byte_limit` to page any text.
Attachment reads currently download the whole stored object before paging.

Direct `--call-tool`, calls without trusted session identity, `--no-retain-result`
and attachment storage failures don't retain oversized originals. The reply is
still bounded, says "original not retained", and keeps the tool's status, so a
direct call exits `0` for an oversized success and `1` when the tool reported
`isError: true`. Don't retry side-effecting tools blindly: the call already ran.
