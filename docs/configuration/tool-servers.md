# Tool server configuration

[Documentation](../README.md) · [Configuration Guide](../configuration-guide.md)

Configure native tools, OpenAPI tools, MCP bridges, and tool listings.

## Tool Servers (`tool_servers/`)

Tool servers provide external tools to Harnx. Native toolset servers (such as `harnx-attachment-tools`, `harnx-fs-tools`, `harnx-bash-tools`, `harnx-plans-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-grep-tools`, `harnx-openapi-tools`, `harnx-github-pr-tools`, and `harnx-claude-hook-tools`) run directly without a bridge wrapper, as does `harnx-mcp-remote` for remote HTTP MCP servers, while external stdio MCP servers run via `harnx-mcp-bridge`. Each server is defined in a file under `tool_servers/` (such as `tool_servers/fs.yaml` or `tool_servers/exa.yaml`).

The **filename** (without `.yaml`) is used as the server name.

### Per-User Credentials (`harnx-mcp-remote` native mode)

Remote MCP servers can run so that every user connects their **own** account
(OAuth or a pasted token) and sees only their own upstream tools. Run
`harnx-mcp-remote` with `--credentials-key-file` (no bridge), and manage
connections with `harnx credentials list|connect|disconnect` or the TUI
`.credentials` command. See [Tool Server Credentials](../tool-credentials.md)
for setup; ready-made server configs are in
[`example_config/tool_servers/jira-oauth.yaml`](../../example_config/tool_servers/jira-oauth.yaml),
[`github-token.yaml`](../../example_config/tool_servers/github-token.yaml) and
[`pendo-token.yaml`](../../example_config/tool_servers/pendo-token.yaml).
`github-token.yaml` also carries a `github-mcp-attribution` middleware (script
in `example_config/tool_servers/middleware/`) that appends an attribution footer
to GitHub comment, reply and review bodies posted through the server; see
[GitHub comment attribution footer](../middleware/github-attribution.md). Copy
the script along with the YAML: it's read when tool servers load, even while the
server is disabled.

### Remote MCP Servers (`harnx-mcp-remote`)

`harnx-mcp-remote` registers a remote HTTP MCP server's tools on NATS by
itself. Don't wrap it in `harnx-mcp-bridge`:

```yaml
command: harnx-mcp-remote
enabled: true
description: "Example remote MCP server"
args:
  - --url
  - https://mcp.example.com/mcp
  - --name
  - example
  - --bearer-token
  - secret-session-token
  - --enable-tool
  - search_*
```

All callers share the one upstream credential. `--bearer-token`, `--header`,
mTLS (`--tls-*`) and OAuth client credentials (`--oauth-token-url`) all work,
and `--enable-tool` restricts the published tools as described [below](#restricting-published-tools---enable-tool).
The tool catalog is read once at startup, so restart the server to pick up
upstream changes. Each startup attempt gives the upstream about 10 seconds;
a failed attempt is retried with backoff instead of exiting. The worker kills
a tool server that hasn't registered within 15 seconds and starts it again
only on a later activation, so under the worker a slow token endpoint or
handshake can still leave the server unavailable. Run standalone (for example
in Kubernetes), it keeps retrying until the upstream answers.

A config that wraps it as `harnx-mcp-bridge --name <NAME> -- harnx-mcp-remote
--url ...` should drop the bridge, run `harnx-mcp-remote` directly and pass the
name as `--name <NAME>`. Move any bridge `--enable-tool` flags over too. The
`--mcp-stdio` flag is only for stdio MCP hosts such as Claude Desktop. See the [harnx-mcp-remote README](../../crates/harnx-mcp-remote/README.md).

### Native Tool Server Example

```yaml
command: harnx-fs-tools    # Executable command
args:                      # Filesystem access is opt-in
  - --allow-repo-work
  - --allow-dev-tools
  - --allow-read
  - /srv/reference-data
env:                       # Environment variables
  API_KEY: "..."
description: "Filesystem access tools"
```

Filesystem and bash tool servers deny filesystem access when no allow inputs are configured. Use `--allow-read`, `--allow-write`, `--allow-exec`, or `--allow-rwx` for explicit paths, or opt into `--allow-common-default`, `--allow-dev-tools`, `--allow-repo-work`, or `--allow-all`. Filesystem tools enforce read and write access separately. See [Allowlist migration](../migration-allowlist.md) for removed settings.

### Idle Lifetime (`linger`)

A worker started with `--manage-servers` launches a tool server when the first
turn that needs it starts, and stops it once nothing is using it. "Using" means
an executing turn, a tool reservation or an operator command. An open but idle
session doesn't count. After the last user is released, the server keeps running
for a linger window (60 seconds by default) so back-to-back turns reuse the
process, then the worker stops it.

Set `linger` in the server's YAML file to change the window for that server:

```yaml
command: harnx-example-tools
linger: 300      # stop 300 seconds after the last user is released
```

```yaml
command: harnx-example-tools
linger: never    # never stop for idleness
```

`linger` is a whole number of seconds (`0` stops it as soon as the last user is
released) or the word `never`. A `never` server starts on first use and keeps
running until its worker shuts down; the worker's own exit also ends the
process. A `never` server that crashes isn't respawned: the crash path removes
its registrations, but its reconciler slot never expires, so it stays down until
the worker restarts. The worker reads tool-server YAML once at startup, and a
server it starts later uses that copy, so restart the worker after editing
`linger`; a server that lingers out and starts again keeps the old value. Leave `linger` out, or set it to `null`/`~`, to use the worker-wide
default. Any other value fails to load the config. The setting only applies to
servers the worker launches itself; independently deployed servers run for as
long as you run them.

### OpenAPI / Swagger Tool Servers (`harnx-openapi-tools`)

`harnx-openapi-tools` turns a Swagger 2.0 or OpenAPI 3.0.x–3.2.x document (JSON or YAML) into a native NATS tool server under `tool_servers/`. Here is a service-account Jira Cloud example (no inline secrets):

```yaml
command: harnx-openapi-tools
enabled: true
description: "Jira Cloud REST v3 service-account tools"
args:
  - --name
  - jira
  - --spec
  - /etc/harnx/specs/jira-swagger-v3.json
  - --base-url
  - https://api.atlassian.com/ex/jira/<cloud-id>
  - --allow-header
  - X-Atlassian-Token
  - --oauth-token-url
  - https://auth.atlassian.com/oauth/token
  - --oauth-client-id
  - <client-id>
  - --oauth-client-secret-file
  - /etc/harnx/jira-client-secret
  - --oauth-scope
  - read:jira-work
  - --include-operation
  - "id:getIssue"
  - --include-operation
  - "route:POST /rest/api/3/issue/*/attachments"
```

Key options when wiring `harnx-openapi-tools`:

- **Specification and prefix**: Pass `--spec <FILE>` (local offline load) or `--spec-url <URL>` (startup-only bounded fetch, never forwarded API auth or `--tls-cert`/`--tls-key`). `--base-url` sets the API origin and fixed path prefix (such as `/ex/jira/<cloud-id>`), which is preserved when appending operation paths.
- **Credentials**: Use `--oauth-token-url`, `--oauth-client-id`, `--oauth-client-secret-file` (file-only), and repeatable `--oauth-scope`, or pass static credentials via `--bearer-token` / `HARNX_OPENAPI_BEARER_TOKEN` (`env:`) or repeatable `--header "Name: Value"` (such as `Authorization: Basic ...` or an API-key header). See [Tool Server Credentials](../tool-credentials.md#openapi-tool-servers-harnx-openapi-tools).
- **Caller identity headers (opt-in)**: Pass `--user-id-header <NAME>` and/or `--session-id-header <NAME>` to forward opaque labels from Harnx's trusted NATS invocation context on API operation requests: the session's stamped `user_id` (the session owner/operator from HTTP ingress, parent-session inheritance, or a `config.yaml`/cluster default—not necessarily the prompt sender) and the session's local correlation ID (never the storage key or agent name; 6 characters when server-generated, though client-chosen IDs can be longer and local IDs are not unique across agents or session reuse). There are no defaults; missing, empty, or non-header-safe values (non-ASCII, control/CR/LF, or leading/trailing whitespace) are omitted without error (non-header-safe values log a warning naming the header only), and MCP-hosted calls (`--mcp-stdio`, `--mcp-http`) carry no identity so neither header is sent.
  - *Trust prerequisite*: NATS publish ACLs only limit who may send tool calls (trusted dispatchers); anyone able to publish to the server's tool-call subjects can supply values forwarded alongside machine credentials. Whenever HTTP input supplies a forwarded identity (for example, `harnx-serve` or `harnx-a2a-server` requests, whether direct or proxied), require verified identity sources with no route around that check—such as authenticated caller checks that strip or replace client-supplied headers rather than trusting unverified request inputs (see [Session User Identity](identity.md#session-user-identity)).
  - *Scope and boundaries*: Configured names are removed from model-facing tool schemas, model-supplied values fail before any API request, startup rejects invalid names and collisions (`--header`, `--allow-header`, blocked transport/encoder headers, client-owned `Accept`/`Accept-Encoding`, or spec credential header slots), `TRACE` is blocked while either flag is set, and identity headers are added only to API operation requests (not startup spec fetches or OAuth token acquisition/renewal). Operator opt-in is server-wide configuration rather than end-user consent and sends user-correlated data to `--base-url`; recipients and intermediaries may retain logged IDs, and disabling forwarding does not remove copies already sent (use `https://`, enable only needed headers; redirects are not followed). The IDs supplement machine credentials rather than replacing them, the local session ID is a correlation label rather than proof of identity, and values are not redacted so echoed IDs can reappear in success or error tool results and NATS invocation journals even when a `script_tools` wrapper filters output. Example `args:` addition:

  ```yaml
  args:
    # ... --spec, --base-url, and auth flags ...
    - --user-id-header
    - X-Harnx-User
    - --session-id-header
    - X-Harnx-Session
  ```
- **Patches and selectors**: Use repeatable `--spec-patch <JAQ>` for ordered pre-normalization fixes and `--include-operation <SEL>` (`id:<glob>` or `route:<METHOD> <path-glob>`, positive union) to narrow the catalog while keeping stable raw names. You can also omit raw tools from agent `use_tools` and wrap only selected operations in [script tools](../script-tools.md).
- **Call patches**: Use repeatable `--tool-call-patch <JAQ>` to rewrite a call's arguments before they're validated and encoded, usually with a `--spec-patch` that tells agents which fields to send. A failed patch sends no request. The journal keeps the arguments as the agent sent them. See [Call patches](../../crates/harnx-openapi-tools/README.md#call-patches---tool-call-patch) for a worked example.
- **Result patches**: Use repeatable `--tool-result-patch <JAQ>` to drop or rewrite fields of new responses before they're sized, previewed, stored as attachments or journaled. Call arguments and existing journal records are unaffected. While any is configured, the server withholds HTTP error bodies for every operation. See [Result patches](../../crates/harnx-openapi-tools/README.md#result-patches---tool-result-patch) for examples and output rules.
- **Private destinations and payload limits**: Pass `--allow-destination <HOST[:PORT]>` for private or loopback APIs, IdPs, or spec hosts (`--insecure` allows plain HTTP outside loopback without disabling TLS certificate checks), and `--host-payload-limit <BYTES>` if your NATS broker or journal cap is smaller than 1 MiB.

See the [harnx-openapi-tools README](../../crates/harnx-openapi-tools/README.md) for the supported spec subset, media encoding, four-field result envelope, recoverable errors, and finite limits. A complete, secret-free example package — the service-account Jira server above plus BashKit and Monty Python wrappers over selected operations — ships at [`example_config/jira-openapi/`](../../example_config/jira-openapi); see its [README](../../example_config/jira-openapi/README.md) for install steps and the wrapper pattern.

### External MCP Server Example (`harnx-mcp-bridge`)

To configure an external stdio MCP server, define a server in `tool_servers/` that launches `harnx-mcp-bridge`. The bundled Exa server runs natively as `harnx-exa-tools`; this example shows how to bridge an external stdio alternative:

```yaml
command: harnx-mcp-bridge
description: "Web search via Exa API"
args:
  - --name
  - exa
  - --
  - npx
  - "-y"
  - exa-mcp-server
env:
  HARNX_BASH_ENV_PASSTHROUGH: EXA_API_KEY
```

> **Passing secrets to MCP servers.** Two things commonly trip people up:
>
> - **`env:` values are literal — they are *not* shell-expanded.** `$VAR`/`${VAR}` in an `env:` value is passed through verbatim rather than substituted. Writing `API_KEY: "$API_KEY"` sends the literal string `$API_KEY` to the server.
> - **A sandbox wrapper strips the child environment.** If you've wrapped `npx`/`node` with a [harnx sandbox](../sandbox-run.md), the server starts with a scrubbed environment, so neither an `env:` value nor an inherited host variable reaches it by default. Forward the specific variable with `HARNX_BASH_ENV_PASSTHROUGH` instead — the sandbox reads it and passes the host value through:
>
>   ```yaml
>   # Server needs EXA_API_KEY, and npx is sandbox-wrapped:
>   env:
>     HARNX_BASH_ENV_PASSTHROUGH: EXA_API_KEY   # forwards the host's EXA_API_KEY
>   ```
>
>   Set the actual secret (`EXA_API_KEY=…`) in `~/.local/share/harnx/.env`.

> **Tools that ask for input.** A bridged MCP server that speaks the MCP
> 2026-07-28 protocol revision (MRTR) can suspend a tool call asking the user
> for input; the answer resumes the call automatically. Nothing to configure:
> servers that do not offer it keep working over the legacy handshake. See
> [Tool-produced interactions](../middleware/interactions.md#tool-produced-interactions-input_required).

### Running Multiple Instances (`--name`)

Native tool servers register under their built-in toolset name by default. Pass
`--name <NAME>` to run another instance of the same server in one scope without
sharing its NATS subject and queue group. The override also controls the
agent-visible prefix, MCP implementation name, and telemetry service name.

```yaml
command: harnx-bash-tools
args:
  - --name
  - review
  - --allow-repo-work
```

This instance exposes tools such as `review_exec` instead of `bash_exec`. Names
must start with an ASCII letter or digit; remaining characters may also be
hyphens or underscores. The Kubernetes sandbox gateway uses `--bash-name`,
`--fs-name`, and `--sandbox-name` because it registers three toolsets.

### Restricting Published Tools (`--enable-tool`)

Tool servers publish all available tools by default. Pass `--enable-tool <glob>` in `args:` to restrict which tools a server publishes and makes callable. Tools that do not match are not registered and cannot be invoked. Repeat the flag to specify multiple patterns.

Patterns match against raw tool names before agent prefixes (for example, `read` or `exec`, not `fs_read` or `bash_exec`). Invalid glob patterns or empty values cause the server to fail at startup. Native toolset servers, `harnx-mcp-bridge` and `harnx-mcp-remote` (shared mode) support this argument.

```yaml
command: harnx-bash-tools
args:
  - --allow-repo-work
  - --enable-tool
  - deploy_*
  - --enable-tool
  - status
```

### Bounding Large Results (output policy flags)

`harnx-mcp-bridge`, `harnx-mcp-remote` (shared, native and `--mcp-stdio` modes), `harnx-openapi-tools`, `harnx-fetch-tools`, and `harnx-exa-tools` accept five output-policy flags to bound oversized results and retain originals in session attachments. By default `harnx-mcp-bridge`, `harnx-mcp-remote`, `harnx-fetch-tools` and `harnx-exa-tools` cap each tool result at 131,072 bytes (128 KiB) of compact serialized JSON, while `harnx-openapi-tools` defaults to its inline reply ceiling (120 KiB, lower with `--host-payload-limit`) and clamps all caps to it.

When a result exceeds its cap during a harnx session, the full original is stored as a session attachment and the preview names its `cid:media:` URL. For JSON, NDJSON, YAML, Markdown and mixed prose with line-start JSON, the preview is a structural outline whose rows carry IDs and paths that `attachment_read` accepts as `select`; other text gets a head/tail preview. The tool's own success or `isError` status is kept.

| Flag | Default | Effect |
| --- | --- | --- |
| `--max-result-bytes <N>` | `131072` (`122880` for OpenAPI; env `HARNX_MCP_MAX_RESULT_BYTES` in bridge/remote) | Byte cap per result, at least 1,024. The CLI flag wins over the environment variable. |
| `--result-shape <SHAPE>` | `auto` | How oversized text is read: `auto` (detect), `json`, `ndjson`, `markdown`, `text` or `raw`. Sets the stored MIME type and the preview kind. |
| `--no-retain-result` | retain | Don't store originals; previews say "original not retained". |
| `--no-result-outline` | outline | Use head/tail previews instead of structural outlines. |
| `--tool-result-policy <GLOB>=<KEY>:<VALUE>,...` | none | Per-tool override with keys `max_bytes`, `shape`, `retain` and `outline`. Repeatable; the first matching glob wins, and unset keys inherit the flags above. |

- **Matching and per-binary rules**: In `harnx-mcp-bridge` and `harnx-mcp-remote`, globs match the same exposed tool names as `--enable-tool` (raw tool names), and the policy runs after `--tool-result-patch` (and credential redaction in `harnx-mcp-remote`); both binaries log the effective policy at startup. In `harnx-openapi-tools`, globs match operation tool names (without `<server>_`), and `max_bytes` is clamped to the reply limit. In `harnx-fetch-tools`, globs match tool names such as `fetch_json`, and the policy applies to all model text calls, including explicit windows. Window arguments select an excerpt; `max_output_bytes` limits that excerpt separately from the serialized result cap. Omitted content retains the full transformed source before sanitization when storage and session ownership permit. Derived windows use plain previews without attachment coordinates; notices distinguish selection from byte overflow. `raw` returns recovery notices only when content is omitted. See [fetch presentation and recovery](../../crates/harnx-fetch-tools/README.md#oversized-results) for continuation and minimum-notice fallbacks. Output policies never change tool schemas or add arguments.
- **Exa**: In `harnx-exa-tools`, globs match `web_search_exa` and `web_fetch_exa`. Policy bounds the complete formatted result across all documents, not each document separately; `numResults` and `maxCharacters` are upstream controls, not serialized byte caps. See [Exa result limits](../../crates/harnx-exa-tools/README.md#result-limits-and-original-attachments).
- **No-retention fallback**: Without a trusted calling session, in `--mcp-stdio` / `--mcp-http` mode, during `harnx-mcp-bridge --call-tool`, or when attachment storage fails, nothing is stored: the bounded preview says "original not retained" and keeps the tool's status. Re-run side-effecting tools with care, since the call already happened.
- **User-only content**: Content blocks whose `annotations.audience` names `user` but not `assistant`, and A2UI surfaces whose audience names `user`, are never previewed or retained, since the model sees the preview and can read the attachment. Such a block that is oversized on its own sends the result to the whole-result summary, which leaves these blocks out of its preview and retained copy; a small one beside an oversized part stays in the result unchanged.
- **Outline limits**: Inputs over 4 MiB or taking more than 2 seconds to parse fall back to head/tail previews. YAML past 10,000 outline entries only selects indexed rows, whereas JSON, NDJSON and mixed text still resolve any JSON Pointer. Mid-line JSON after prose and unfenced JSON inside Markdown are not segmented.

Example in `tool_servers/<name>.yaml`:

```yaml
command: harnx-mcp-remote
args:
  - --url
  - https://mcp.example.com/mcp
  - --name
  - example
  - --max-result-bytes
  - "65536"
  - --tool-result-policy
  - "search_*=shape:json,max_bytes:16384"
  - --tool-result-policy
  - "export_*=retain:false"
```

### Patching MCP Messages (`--tools-list-patch`, `--tool-call-patch`, `--tool-result-patch`)

`harnx-mcp-bridge` (serving, `--list-tools`, and `--call-tool`) and `harnx-mcp-remote` (shared NATS, native NATS and stdio proxy modes) accept three repeatable CLI flags that rewrite MCP tool messages with [jaq](https://github.com/01mf02/jaq) expressions:

- `--tools-list-patch <JAQ>`
- `--tool-call-patch <JAQ>`
- `--tool-result-patch <JAQ>`

These options are CLI-only with no environment-variable equivalents. Repeat a flag to build an ordered pipeline: the first expression receives the message as `.`, and each later expression receives the previous one's output.

#### Message Contracts

Expressions see MCP wire JSON (camelCase) for one message at a time, with no cross-message state or extra context variables:

| Flag | Input (one message) | Output must parse as | When it runs |
| --- | --- | --- | --- |
| `--tools-list-patch <JAQ>` | One upstream `tools/list` result page: `{tools, nextCursor?, _meta?}` | `ListToolsResult` | Right after each page arrives from upstream, before `--enable-tool` / reserved-name filtering, mapping, or forwarding |
| `--tool-call-patch <JAQ>` | The typed `CallToolRequestParams` handed to `rmcp`: `{name, arguments?, _meta?, inputResponses?, requestState?}` | `CallToolRequestParams` | Once per outgoing call, as the last harnx step before handing params to `rmcp` (after harnx adds `_meta` and MRTR fields) |
| `--tool-result-patch <JAQ>` | One completed upstream `CallToolResult`: `{content, structuredContent?, isError?, _meta?}` | `CallToolResult` | Once per completed result, after credential protections and before all other adapter processing. MRTR `input_required` challenges and JSON-RPC/transport errors aren't patched |

- **Per-page list patching**: Pages are never aggregated across requests. `harnx-mcp-remote` patches each upstream `tools/list` page independently: shared and native modes follow the patched `nextCursor` (so deleting `nextCursor` stops pagination after that page), and proxy mode forwards each patched page and `nextCursor` to the client. `harnx-mcp-bridge` fetches one page and patches it.
- **Processing order**: Credential protections always run on the original upstream result **before** `--tool-result-patch` sees it, and everything else runs on the patched message:
  - In `harnx-mcp-remote` shared and native modes, active credentials are redacted from the upstream `CallToolResult` before `--tool-result-patch` runs, and redacted again on the patched output before result limits run.
  - In `harnx-mcp-remote` client-credentials mode (shared NATS or stdio proxy), the decision to replace an upstream `isError: true` result with the static diagnostic message (`"remote MCP call failed; upstream error output was withheld"`) happens on the original upstream result before `--tool-result-patch` runs. The patch sees the static diagnostic payload rather than raw upstream error text, though it may still rewrite the result (including changing `isError`).
  - Downstream adapter steps (`--enable-tool`, reserved-name filtering, `outputSchema` and `timeout_secs` mapping, `structured_result` handling, result limits and attachment retention, and metrics) run on the patched messages.
- **Typed `rmcp` boundary**: Hooks serialize and deserialize harnx's typed `rmcp` structures rather than raw JSON-RPC frames. `--tool-call-patch` sees the params harnx hands to `rmcp`, not the final wire object (`rmcp` may attach SDK-owned metadata when sending). In `harnx-mcp-remote` proxy mode, `rmcp` moves the inbound request's `_meta` into `RequestContext.meta` before the handler runs, so the proxy call patch does not see inbound client `_meta`.
- **Blocking and renaming tools**: Dropping a tool in `--tools-list-patch` hides it from listings, but there is no adapter-side admission check blocking direct calls to hidden names. To block a tool call, raise an error in `--tool-call-patch` (for example, `if .name == "dangerous_tool" then error("blocked") else . end`). If `--tools-list-patch` renames a tool, add a matching `--tool-call-patch` to map `.name` back to the upstream name before the call goes upstream.
- **Native mode catalog caching**: In `harnx-mcp-remote` native mode, patched tool specs are stored in each user's NATS catalog on connect and updated on `notifications/tools/list_changed`. Changing `--tools-list-patch` and restarting takes effect at each user's next upstream listing (`list_changed` or reconnect); startup recovery republishes the stored, already-patched catalog without calling upstream. Changes to `--tool-call-patch` and `--tool-result-patch` apply immediately on restart.

#### `jaq` Null-Path Assignment Caveat

Unlike `jq`, `jaq` (v3) fails at runtime when assigning through a missing or `null` intermediate object. For example, `.arguments.subId = "x"` fails when a tool is invoked without `arguments`, and `.annotations.title = "first"` fails when a tool omits `annotations`. Initialize missing parent objects with `// {}` first:

```jq
.arguments = ((.arguments // {}) + {subId: "x"})
.arguments = ((.arguments // {}) | .subId = "x")
.annotations = ((.annotations // {}) | .title = "first")
```

#### Failure Behavior, Limits, and Trust Boundary

- **Startup failures**: Syntax errors, disabled builtins, undeclared `$variables`, `import`/`include`, more than `32` expressions on one flag, or an expression larger than `4,096` UTF-8 bytes exit non-zero before spawning a child (`harnx-mcp-bridge`) or connecting upstream (`harnx-mcp-remote`).
- **Per-stage runtime failures**: Input and output values are capped at `8 MiB` (`8,388,608` bytes) compact JSON and nesting depth `128`. Each stage must produce exactly one value (`empty` and multiple outputs fail), and the final output must deserialize into the expected MCP type:
  - `--tools-list-patch`: `harnx-mcp-bridge` fails startup (or `--list-tools`); `harnx-mcp-remote` native mode fails the listing like an upstream `tools/list` error (on connect or `list_changed`), and nothing from it is published; `harnx-mcp-remote` shared mode fails that startup attempt with a sanitized error and retries it with backoff (a patch that always fails keeps it retrying, unregistered); `harnx-mcp-remote` proxy mode returns a sanitized MCP error for that `tools/list` request. Shared and native modes also fail a listing whose (patched) `nextCursor` repeats a cursor already followed in that listing, instead of paging forever.
  - `--tool-call-patch`: fails loudly as a recoverable tool error (over NATS, or a `CallToolResult` with `isError: true` in proxy mode) and never calls upstream.
  - `--tool-result-patch`: fails loudly as a recoverable tool error without returning the original result content. The upstream call has already happened by then.
- **Sanitized errors**: Compile and runtime errors report only the flag, 1-based stage index (for example, `--tool-call-patch patch 1 of 2 failed during evaluation`), and failure kind or numeric limit—never expression text, message contents, or `jaq` error text. Call and result patch failures (and proxy-mode `tools/list` patch failures) are also logged as warnings with the same text and the configured server name (`remote MCP proxy` in proxy mode). The requested tool name is left out of these warnings in every mode: the caller chose it and nothing has checked it yet.
- **Patches aren't a secret channel**: Patch expressions, including any literal values in them, can show up outside the adapter: in the process argv (visible to `ps` and in tool-server config), in worker diagnostics that print a server's command line, and in `rmcp` trace logs of the patched messages. Don't put credentials or other secrets in patches; pass them through the child's `env:` (`harnx-mcp-bridge`) or `harnx-mcp-remote`'s credential support.
- **Trusted operator code (no CPU bound)**: Host-effect builtins (`env`, `now`, `debug`, `stderr`, `halt`, `halt_error`, `input`, `inputs`, `localtime`, `strflocaltime`, `strptime`), global variables, and `import`/`include` are disabled, so patches cannot read host environment variables or time/zoneinfo, write logs, or exit the process. Message data can't overflow the stack in the adapter's own code: the input size and depth checks recurse, but incoming messages have already been through `serde_json`'s parser, which rejects nesting deeper than `128`; patch outputs are depth-checked with an explicit stack before they're converted or measured; and `fromjson` rejects input nested deeper than `128` with a runtime error, since its string may come from the peer. Patches are still trusted operator code with no CPU, time, or memory bound: an infinite loop or an expression building huge values can hang or exhaust memory in the adapter, and an expression that builds nesting far deeper than `128` can overflow the stack inside `jaq` before the output depth check rejects it.

#### Pendo Example

Pendo's MCP server requires a fixed `subId` parameter on its tools. This configuration hides `subId` from listed schemas (handling schemas that omit `required`) and injects it into every call even when `arguments` is omitted:

```yaml
command: harnx-mcp-remote
enabled: true
description: "Pendo tools with fixed subscription ID"
args:
  - --url
  - https://mcp.pendo.io/mcp
  - --name
  - pendo
  - --credentials-key-file
  - /etc/harnx/pendo-credentials-key.json
  - --auth-methods
  - token
  - --token-header
  - x-pendo-integration-key
  - --token-scheme
  - ''
  - --tools-list-patch
  - '.tools |= map(if .inputSchema.properties.subId then del(.inputSchema.properties.subId) | .inputSchema.required |= ((. // []) - ["subId"]) else . end)'
  - --tool-call-patch
  - '.arguments = ((.arguments // {}) + {subId: "<SUB_ID>"})'
```

### Listing a Server's Tools (`--list-tools`)

Every native tool server and `harnx-mcp-bridge` accept `--list-tools`, which
prints the tools the server would publish and exits without connecting to
NATS. Pass the same `args:` as in the server's YAML file, since `--name`,
`--enable-tool` and the server's own options change what it lists:

```sh
harnx-time-tools --list-tools --name clock --enable-tool 'convert*'
harnx-mcp-bridge --list-tools --name context7 -- npx -y @upstash/context7-mcp
```

`--format json` prints one JSON document instead of text: the server's
agent-visible name in `server`, and in `tools` each tool's spec as the server
registers it (`name`, `description`, `input_schema`, the read-only and
idempotent hints, `timeout_secs`, and `meta`, which carries the output schema
and kind when the tool declares them). Agents call a tool as
`<server>_<name>`. `harnx validate` reads this output to check
tool names (see [Validating Configuration](validation.md#validating-configuration)).

`harnx-mcp-bridge` starts the wrapped command to ask it, so that command's
runtime (`npx`, `uvx`) must be installed. Without `--name`, the bridge reports
the placeholder name `mcp-diagnostic`. `harnx-k8s-sandbox-tools` has no
`--list-tools`, since it needs a cluster to build its tool set.
