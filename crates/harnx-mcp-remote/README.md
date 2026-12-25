# harnx-mcp-remote

`harnx-mcp-remote` connects harnx to a remote MCP server hosted over HTTP. By default it registers the remote server's tools directly on NATS as a harnx tool server, with no `harnx-mcp-bridge` in front of it. With `--mcp-stdio` it runs as a stdio-to-HTTP proxy instead, for MCP hosts that talk over standard I/O (such as Claude Desktop or various LLM harnesses).

## Overview

`harnx-mcp-remote` runs in one of three modes. Flags pick the mode, in this order:

| Flags | Mode | Use it for |
| :--- | :--- | :--- |
| `--credentials-key-file` | [Native NATS mode](#native-nats-mode-per-user-credentials) | Per-user credentials: each user connects their own account |
| `--mcp-stdio` | [Stdio proxy](#stdio-proxy---mcp-stdio) | Stdio MCP hosts such as Claude Desktop |
| neither (the default) | [Shared NATS mode](#shared-nats-mode-default) | One process-wide upstream credential (or none) shared by every caller |

`--credentials-key-file` with `--mcp-stdio` is a usage error, because native mode has no stdio form.

Key capabilities include:
- **Unified Transport Support**: Automatically handles both modern streamable HTTP (MCP 2025-03) and legacy SSE (MCP 2024-11) transports.
- **Flexible Authentication**: Support for Bearer tokens, custom HTTP headers, mutual TLS (mTLS) and OAuth client credentials.
- **Environment-First Configuration**: Most settings can be provided via CLI flags or environment variables for easy deployment (`--header` remains CLI-only).

> **Upgrading from an earlier release:** the stdio proxy used to be the default. Add `--mcp-stdio` to any stdio command line, such as a Claude Desktop entry. A harnx `tool_servers/*.yaml` file that wrapped `harnx-mcp-remote` in `harnx-mcp-bridge` should drop the bridge and run `harnx-mcp-remote` directly, as shown below.

## Shared NATS mode (default)

Without `--credentials-key-file` or `--mcp-stdio`, the binary connects to the remote server, lists its tools once, and registers them as one harnx tool server. harnx runs it like any other native tool server, straight from `tool_servers/*.yaml`:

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
```

Every caller shares the one upstream credential. For a different identity per user, use native mode. The auth flags below all work in shared mode and are validated before the process contacts NATS or the upstream. Replace the `args:` of the config above:

| Auth mode | `args:` after `--url <URL> --name <NAME>` |
| :--- | :--- |
| None | nothing more |
| Bearer token | `--bearer-token <TOKEN>` (or `MCP_REMOTE_BEARER_TOKEN`) |
| Custom headers | `--header "X-Api-Key: ..."`, repeatable; an `Authorization` header works too |
| mTLS | `--tls-cert <PEM> --tls-key <PEM>` and optionally `--tls-ca <PEM>` |
| OAuth client credentials | `--oauth-token-url <URL> --oauth-client-id <ID> --oauth-client-secret-file <PATH>` and optionally `--oauth-scope <SCOPE>` |

The server name comes from `--name` or `HARNX_MCP_REMOTE_NAME`, and agents see the tools as `<name>_<tool>`. The harnx worker sets `HARNX_SERVER_SCOPE`, `HARNX_NATS_URL` and the registration identity (`HARNX_SERVER_PACKAGE`, `HARNX_SERVER_CONFIG`) for the processes it launches. To run it by hand, set `HARNX_SERVER_SCOPE` and `HARNX_NATS_URL` yourself, plus `HARNX_NATS_TOKEN` if the NATS server needs a token and `HARNX_NATS_TLS`, `HARNX_NATS_TLS_CA`, `HARNX_NATS_TLS_CERT` and `HARNX_NATS_TLS_KEY` if it uses TLS. Without `HARNX_SERVER_SCOPE` the process exits with a message that points at `--mcp-stdio`; without `--name` it exits asking for a name.

What shared mode keeps from `harnx-mcp-bridge`:

- **`--enable-tool <glob>`** (repeatable) publishes only upstream tools whose raw names match a glob. Calls to other tools are rejected, not just hidden. The flag is shared-mode only: with `--mcp-stdio` or `--credentials-key-file` it is a usage error, so it is never silently ignored.
- **Result-size limits.** A result over the size limit is replaced by a bounded preview (a structural outline for JSON, NDJSON and Markdown), and the original is kept as an attachment the caller can read, the same as for the bridge. Without a trusted calling session, or in `--mcp-stdio` mode, the preview says the original was not retained and nothing is kept; the result keeps its success or `isError` status. The `--max-result-bytes`, `--result-shape`, `--no-retain-result`, `--no-result-outline` and `--tool-result-policy` flags tune this; see [Bounding Large Results](../../docs/configuration/tool-servers.md#bounding-large-results-output-policy-flags).
- **Instructions.** The upstream's `instructions_template` (from its server info) is published with the registration, with or without `--enable-tool`.
- **Output schemas.** Each upstream tool's `outputSchema` is stored as a summary, so `help <tool>` in a `bash` script lists the result fields.

Behavior to plan for:

- **The tool catalog is fixed at startup.** The upstream's `tools/list_changed` notifications are not followed. Restart the server to pick up new or changed tools.
- **Startup retries until NATS and the upstream are available.** If the NATS connect fails, or the upstream connect and tool listing (including any OAuth token exchange) doesn't finish within its 10-second per-attempt budget, the process logs a warning such as `harnx-mcp-remote: remote MCP startup attempt 3 failed: <static reason>; retrying in 4s` and tries again. A NATS attempt includes the NATS client's own 15-second retry window for I/O, DNS and timeout errors, so with NATS down the first warning shows up about 15 seconds after start. The delay between attempts starts at 1 second and doubles up to 60 seconds, with no attempt limit. Nothing is registered while it retries, so agents don't see its tools; once both are reachable it registers as usual and logs `... succeeded after N attempts`. SIGTERM or SIGINT during the retries exits 0 without registering. Configuration errors still exit non-zero at once: bad flags, a missing name or scope, a missing `HARNX_NATS_URL` or a malformed `HARNX_NATS_REPLICAS`. Problems with the NATS connection settings are retried like any other NATS failure: an unreadable TLS file or malformed credentials in the URL log `(other)`, and a URL async-nats can't parse logs `(failed to parse server or server list)`.
- **Where the retry helps.** In a standalone deployment (a Kubernetes pod, a systemd unit) the process keeps retrying until the dependencies come up. Under `harnx worker` the worker's 15-second startup timeout still applies: a launch that hasn't registered by then is killed and reported unavailable, and the worker starts it again only when a later activation needs the server. The retry there covers dependencies that come back within those 15 seconds.
- **Lost upstream sessions.** If the upstream drops its MCP session, the call that hit the loss fails and is not replayed, because it may already have run. The next call reconnects (refreshing the OAuth token if needed) and succeeds.
- **Credential secrecy.** Every NATS caller sees the same results, so shared mode keeps the process-wide credentials out of them. The [client-credentials boundaries](#client-credentials-mode-boundaries) hold as they do for the stdio proxy. In bearer and `--header` modes the configured values are also removed from upstream error text, from every string in a tool result, and from the object keys of its `structuredContent` and `_meta`. An upstream input request has its message, summary and form text redacted; if a credential appears in its link (even percent- or form-encoded; a link still encoded after three decoding rounds is withheld too), in the form's structure (component ids, binding paths) or in data the form sends back (its data model or an action's context), it is withheld instead. Its `key` and `request_state` are forwarded unchanged because the upstream reads them back, so every NATS caller and the journal see them as written; an upstream should keep them opaque. The upstream client never follows redirects, so the bearer token and `--header` values only reach the configured `--url`.
- **Readiness.** `--healthz-addr` reports ready once the NATS subscriptions are up, which is after the startup connect and tool listing, so it answers 503 for as long as startup is retrying. Use it as a readiness probe only: a liveness probe on it would restart the pod while it waits for the upstream. `--metrics-addr` works as in the other modes.

## Stdio proxy (`--mcp-stdio`)

`--mcp-stdio` makes the binary a stdio-to-HTTP proxy: you can treat a remote HTTP-based MCP server as if it were running locally via stdio. It handles transport negotiation and authentication for forwarded MCP capabilities such as tools, prompts, and resources. It needs no NATS and no `--name`.

The proxy never follows HTTP redirects, so the bearer token, `--header` values and request bodies only reach the configured `--url`. If the upstream redirects (for example from `/mcp` to `/mcp/`), set `--url` to the final address.

### Connection Lifecycle

The upstream connection opens lazily, on the first request that needs it. Legacy clients connect at the `initialize` handshake as before; MCP 2026-07-28 discover-flow clients never send `initialize`, so their first `tools/list`, `tools/call`, `prompts/list`, or `resources/list` connects on demand. Concurrent first requests share one connection attempt, a failed attempt is retried on the next request, and shutdown cancels a connect that is still in progress. In this stdio proxy mode the first connection has no deadline: if the upstream accepts it but never answers, requests block until shutdown. Later reconnects do have one: a request waits at most 10 seconds for a new connection, then fails with `timed out after 10 seconds`, and the next request tries again. (Shared and native modes bound their connects instead: shared mode a 10-second budget per startup attempt, native mode a 30-second handshake budget and an 80-second credential-refresh budget, so a stalled upstream can't hold a startup or a per-user pool slot indefinitely.)

If the upstream restarts, expires the session or closes the connection, the proxy logs one `the upstream connection was lost` warning and opens a new connection on the next request. The request that found out gets an error and is not sent again, because the upstream may already have run it; retrying is the client's choice. Of the HTTP statuses, only a 404 to a request that carries a session ID counts as an expired session. Any other status, such as a 400, and an ordinary error from the upstream or one of its tools leave the connection open. While the upstream is down, each request returns a connection error. Once it is back, the first request may still fail if it is the one that finds the old session gone; the next one reconnects. The answer the client got to its own `initialize` doesn't change on a reconnect, so restart the proxy if the upstream comes back with different capabilities or instructions.

Without `--oauth-token-url`, a failed connect or reconnect says why (connection refused, a DNS failure, an HTTP status), both to the client and on stderr. The proxy leaves the username, password and query string of `--url` out of that error. If the upstream's answer repeats one of them, or a `--bearer-token` or `--header` value, it becomes `[redacted]`, with these limits:

- A username or a single query value shorter than 4 bytes stays when the upstream repeats it on its own.
- Base64 copies are recognized only for values of at least 8 bytes. For the `Authorization: Basic` value that means `username:password` together.
- The path of `--url` isn't treated as secret.
- A `--header` without a colon is quoted whole in the configuration error, and so is a `--url` that can't be parsed unless it contains `?` or `@`.

This covers connecting only: an error from a request on an open connection is passed to the client as it is. With `--oauth-token-url`, upstream error text is withheld in both cases; see [Client-credentials mode boundaries](#client-credentials-mode-boundaries).

## Installation

To install `harnx-mcp-remote` from the `harnx` workspace:

```sh
cargo install --path crates/harnx-mcp-remote
```

Alternatively, build it from the repository root:

```sh
cargo build -p harnx-mcp-remote --release
```

## Usage Examples

These command lines run the stdio proxy, so each carries `--mcp-stdio`. For shared NATS mode, drop `--mcp-stdio` and add `--name <NAME>` (with the NATS environment described [above](#shared-nats-mode-default)); every auth flag works the same way in both modes.

### Basic Proxying
Point the proxy to a remote URL. The proxy will automatically negotiate the best available transport.

```sh
harnx-mcp-remote --mcp-stdio --url https://mcp.example.com/api
```

### Authentication with Bearer Tokens
Secure your connection using a standard `Authorization: Bearer <token>` header.

```sh
harnx-mcp-remote --mcp-stdio --url https://mcp.example.com/api --bearer-token "secret-session-token"
```

### Custom Headers
Provide additional headers required by your infrastructure. This flag can be repeated multiple times.

```sh
harnx-mcp-remote \
  --mcp-stdio \
  --url https://mcp.example.com/api \
  --header "X-Project-ID: internal-77" \
  --header "X-Client-Version: 1.2.0"
```

### Mutual TLS (mTLS)
For environments requiring client certificate authentication:

```sh
harnx-mcp-remote \
  --mcp-stdio \
  --url https://mcp.example.com/api \
  --tls-cert /path/to/cert.pem \
  --tls-key /path/to/key.pem \
  --tls-ca /path/to/ca.pem
```

### OAuth client credentials (shared and stdio modes)
For upstreams that authenticate machine clients with an OAuth 2.0
`client_credentials` grant, pass `--oauth-token-url` (or
`MCP_REMOTE_OAUTH_TOKEN_URL`) with `--oauth-client-id` and
`--oauth-client-secret-file`. This mode is opt-in: without `--oauth-token-url`
the other modes behave as described above. It works in shared NATS mode (the
default) and in the stdio proxy, not in native mode.

```sh
harnx-mcp-remote \
  --mcp-stdio \
  --url https://mcp.example.com/api \
  --oauth-token-url https://sso.example.com/oauth2/token \
  --oauth-client-id svc-account \
  --oauth-client-secret-file /etc/harnx/upstream-client-secret
```

The server exchanges `grant_type=client_credentials` (plus any `--oauth-scope`
values, space-joined) for an access token and sends it as `Authorization: Bearer`
on upstream MCP requests. Client authentication is form-body only (RFC 6749
§4.4); token endpoints that require HTTP Basic client authentication are not
supported. Dynamic client registration (DCR), HTTP connect pages,
and per-user encrypted `harnx-credentials` NATS storage apply only to native
mode (`--credentials-key-file`): in client-credentials mode, tokens are
cached in memory only (returned `refresh_token` fields are ignored), and the
client secret is read from `--oauth-client-secret-file` (trailing CR/LF
stripped; no environment variable is supported).

In shared NATS mode, configuration/URL validation and secret-file loading run
at startup, before the process contacts NATS or either endpoint, and the first
token exchange is part of each bounded, retried startup attempt (see
[Behavior to plan for](#shared-nats-mode-default)). In the stdio proxy, validation and token
acquisition are lazy: `--healthz-addr` can report ready as soon as the proxy
starts listening, before OAuth flags, URLs, the secret file, or the token
endpoint are checked. Configuration/URL validation and secret-file loading run
on every upstream MCP connect, before contacting either endpoint. A reconnect
after a lost connection therefore picks up a rotated client secret or TLS file,
and fails if one has become unreadable. Each connection starts with an empty
token cache, so its first authenticated request runs a token exchange. Each token exchange has a 30-second total deadline covering
response headers and body (1 MiB cap), and one that is part of a stdio
reconnect also counts toward the reconnect's 10 seconds; upstream MCP streams
keep no request timeout.

If the token response includes `expires_in`, the server reuses the cached token
and refreshes lazily inside the 60-second pre-expiry window on the same upstream
session (`expires_in: 0` refreshes on the next independent request). If
`expires_in` is omitted, the cached token stays valid until the upstream returns
an identifiable HTTP `401`. `POST` and SSE `GET` requests replay at most once on
a positively identified HTTP `401`: the refresh step skips the token endpoint
when another caller already installed a replacement that has not actually
expired (the 60-second pre-expiry window applies only to proactive refresh),
and a replay is not sent if the credentials are invalidated again before
stamping. `DELETE` checks freshness proactively without replay, non-`401`
responses (including `403`) never replay, and statusless malformed
`WWW-Authenticate` challenges fail closed without retrying.

#### Client-credentials mode boundaries

- **Mode selection**: `--oauth-token-url` (or `MCP_REMOTE_OAUTH_TOKEN_URL`)
  selects this mode, requires `--oauth-client-id` and
  `--oauth-client-secret-file` (CLI flags only, no environment variables), and
  conflicts with `--bearer-token`, `MCP_REMOTE_BEARER_TOKEN`, custom
  `Authorization` `--header` values (any letter case), and native mode
  (`--credentials-key-file`). Conflicts and malformed `--header` entries are
  rejected during configuration with static diagnostics, before any network
  request.
- **Both endpoints must be safe**: the token URL and the MCP URL must each
  parse as an absolute `http://` or `https://` URL with a host and no embedded
  `user:pass@` credentials (rejected even with `--insecure`), and each must
  independently use `https://` or loopback (`localhost`, `127.0.0.1`, `[::1]`)
  unless `--insecure` is passed. `--insecure` waives only the endpoint HTTPS
  policy for plaintext `http://` endpoints; it never disables TLS certificate
  verification.
- **Hardened HTTP clients**: the token and MCP clients share the
  `--tls-ca`/`--tls-cert`/`--tls-key` identity, ignore system proxies, and
  never follow redirects — credentials cannot be re-sent to a redirect
  target. Custom headers other than `Authorization` still reach the MCP
  endpoint; the token endpoint sees only the grant form.
- **Safe failure surfaces**: upstream error text can echo the presented
  token (including a token retired mid-flight by rotation), so in this mode
  failed tool results (`is_error: true`), JSON-RPC errors, and
  connect/recovery failures replace untrusted upstream text with static
  diagnostics while preserving JSON-RPC error codes and (unless rewritten by
  `--tool-result-patch`) the `is_error` flag. `--tool-result-patch` runs after
  this substitution, so it sees the static diagnostic instead of raw upstream
  error text and cannot un-suppress OAuth failure output, though it may change
  `isError` in the returned `CallToolResult`.
  Each failed startup attempt in shared NATS mode logs the same kind of
  static message, with no URL; a failed NATS connect logs a fixed message
  naming only the kind of failure (for example `IO error`,
  `authorization violation`, `recovery deadline exceeded` or `other`).
  An upstream `input_required` prompt (MRTR) is withheld too: its message and
  schema are upstream-written text, so the call fails with a static error
  instead, and shared NATS mode doesn't advertise its tools as able to ask
  for input.
  Token-endpoint failures emit only static text, the HTTP status when known,
  and at most one allowlisted standard OAuth error code (`invalid_request`,
  `invalid_client`, etc.) — never provider prose, `error_description`, bodies,
  or credentials. Successful tool output passes through unchanged.
- **Restricted stderr and telemetry (OAuth mode only)**: stderr logging is
  restricted to app-owned (`harnx*`) targets regardless of `HARNX_LOG_FILTER`
  or `HARNX_LOG_LEVEL`, and `rmcp`, `reqwest`, `hyper`, and `hyper_util` (exact
  targets and `::` descendants) are excluded from OTLP exports regardless of
  `RUST_LOG` — while keeping app-owned OTLP telemetry (and other modes'
  telemetry) active. The configured URLs are never logged.

## Message Patches

Three repeatable, CLI-only flags (no environment-variable equivalents) rewrite MCP
messages with [jaq](https://github.com/01mf02/jaq) expressions. They work in
every mode: shared NATS, native NATS and the stdio proxy. Patches run in the order given, and each
sees only its own message in MCP wire JSON (camelCase):

| Flag | Input | Output type | When it runs |
| :--- | :--- | :--- | :--- |
| `--tools-list-patch <JAQ>` | One `tools/list` result page (`{tools, nextCursor?, _meta?}`) | `ListToolsResult` | Per page as received from upstream, before reserved-name filtering, `--enable-tool` filtering or forwarding. Shared and native pagination follow the patched `nextCursor` |
| `--tool-call-patch <JAQ>` | Typed `CallToolRequestParams` handed to `rmcp` (`{name, arguments?, _meta?, inputResponses?, requestState?}`) | `CallToolRequestParams` | Just before sending upstream. In proxy mode, `rmcp` moves inbound `_meta` into `RequestContext.meta`, so it isn't visible here |
| `--tool-result-patch <JAQ>` | Completed `CallToolResult` (`{content, structuredContent?, isError?, _meta?}`) | `CallToolResult` | After credential protections run (shared and native modes redact before and after; client-credentials mode, shared or stdio, replaces upstream `isError: true` text with its static diagnostic first), before limits and metrics. MRTR challenges and protocol errors aren't patched |

Pendo recipe (hide `subId` from listed schemas and inject a fixed value on calls):

```bash
harnx-mcp-remote --mcp-stdio --url https://mcp.pendo.io/mcp \
  --tools-list-patch '.tools |= map(if .inputSchema.properties.subId then del(.inputSchema.properties.subId) | .inputSchema.required |= ((. // []) - ["subId"]) else . end)' \
  --tool-call-patch '.arguments = ((.arguments // {}) + {subId: "<SUB_ID>"})'
```

Operational rules and caveats:

- **Typed boundary and credential order**: Patches wrap harnx's typed `rmcp` calls (`serialize -> jaq -> deserialize`), not raw JSON-RPC frames (`rmcp` may add SDK-owned metadata when sending). Raw upstream failure text suppression and credential redaction still hold with patches enabled because they run on the original upstream result before `--tool-result-patch` (and shared and native modes redact again afterwards). A result patch may rewrite `isError` on that post-protection result.
- **Blocking and renaming**: Dropping a tool in `--tools-list-patch` does not add admission enforcement; block calls with an erroring `--tool-call-patch` (`if .name == "x" then error("blocked") else . end`). Renaming a tool in `--tools-list-patch` requires a matching `--tool-call-patch` that maps `.name` back.
- **Shared catalog**: Shared mode lists once at startup, so a `--tools-list-patch` change takes effect on restart.
- **Native recovery**: In native mode, changing `--tools-list-patch` takes effect at the next upstream listing (`list_changed` or user reconnect); startup recovery republishes each user's stored, already-patched catalog.
- **`jaq` null-path assignment**: Unlike `jq`, `jaq` fails when assigning through a missing/`null` field (`.arguments.subId = "x"` fails when `arguments` is absent). Initialize missing objects with `// {}`, as in `.arguments = ((.arguments // {}) + {subId: "x"})` or `.annotations = ((.annotations // {}) | .title = "first")`.
- **Failures, limits, and trust**: Expressions are trusted operator code (host-effect builtins like `env`/`now`/`debug`/`stderr`/`halt`, `$variables`, and `import`/`include` are disabled, and expressions/values are bounded to `32` stages per flag, `4,096` bytes per expression, `8 MiB` per document, and depth `128`, with no CPU/time bound). An invalid expression exits non-zero before any upstream connection. A failing call patch returns an error result and upstream is never called. A failing result patch runs after the upstream call, so it returns an error result in place of the upstream result and none of its content. A failing list patch fails the listing (in shared mode, startup); shared and native modes also fail a listing whose patched `nextCursor` repeats a cursor it already followed. Call and result patch failures, and proxy-mode list patch failures, are logged as warnings with the sanitized error and the configured server name (`remote MCP proxy` in proxy mode), never the requested tool name. Errors name only the flag, 1-based stage index, and failure kind—never expressions or message values.
- **Patches aren't a secret channel**: Patch expressions, including any literal values in them, can show up outside the adapter: in the process argv (visible to `ps` and in tool-server config), in worker diagnostics that print a server's command line, and in `rmcp` trace logs of the patched messages. Don't put credentials or other secrets in patches; use the adapter's credential support for those.

## Transport Notes

`harnx-mcp-remote` utilizes `rmcp`'s `StreamableHttpClientTransport`, which unifies support for both SSE and streamable HTTP.

- **Stateless Fallback**: By default, the server allows stateless HTTP sessions, matching the behavior of legacy SSE (2024-11) servers.
- **Strict Sessions**: Use the `--strict-session` flag to disable stateless fallback. This requires the remote server to support stateful MCP sessions (2025-03 spec).
- **Startup log**: In shared mode and in the `--mcp-stdio` proxy without OAuth flags, the startup line names only the `--url` origin, so a key in the URL's path, query string or userinfo is not logged there. Client-credentials mode logs no URL; native mode logs the configured URL.

## Native NATS Mode (per-user credentials)

Supplying `--credentials-key-file` switches the binary from the shared
credential modes to a native harnx tool server with **per-user credentials**:
each user connects their own account through `<server>_connect`, and their
upstream tools appear only in their sessions. Without `--credentials-key-file`,
shared NATS mode is the default, or the stdio proxy with `--mcp-stdio`.
Native mode has no stdio form, so the two flags together are a usage error, as
is `--enable-tool`. Dynamic client registration (DCR), HTTP connect
pages, and per-user encrypted `harnx-credentials` storage exist only in native
mode. Native mode registers each upstream tool's `outputSchema`
as a summary of its top-level properties in `harnx:output_schema`, so
`help <tool>` in a `bash` script lists the result fields.

```sh
harnx-mcp-remote \
  --url https://atlassian.com/atlassian-connect/.../mcp \
  --name jira \
  --credentials-key-file /etc/harnx/jira-credentials-key.json \
  --auth-methods oauth \
  --oauth-scope offline_access
```

Connect links are served from the tool server's own HTTP pages (loopback and
a random port by default; use `--public-base-url`/`--http-bind` behind an
ingress subpath). Secrets are entered only on those pages — never through
tool arguments or the CLI.

Native-mode flags:

| Flag | Environment Variable | Description |
| :--- | :--- | :--- |
| `--credentials-key-file <PATH>` | `HARNX_CREDENTIALS_KEY_FILE` | Enables native mode; encrypted credential key file |
| `--name <SERVER>` | `HARNX_MCP_REMOTE_NAME` | Required in native and shared NATS modes; server name used for the registration (and, in native mode, the `<server>_connect` tool names) |
| `--auth-methods <LIST>` | `HARNX_MCP_REMOTE_AUTH_METHODS` | Connect methods offered: `oauth`, `token` (default `oauth,token`) |
| `--oauth-client-id <ID>` | — | OAuth client ID (optional in native mode, where DCR is attempted when absent; required in client-credentials mode, CLI-only) |
| `--oauth-client-secret-file <PATH>` | — | OAuth client secret file (optional for a pre-registered confidential client in native mode; required in client-credentials mode, CLI-only) |
| `--oauth-scope <SCOPE>` | — | OAuth scope to request; repeatable (CLI-only) |
| `--credential-ttl <DURATION>` | `HARNX_CREDENTIAL_TTL` | Default and maximum absolute credential lifetime (default `365d`) |
| `--token-header <NAME>` | — | Header carrying a pasted token upstream (default `Authorization`) |
| `--token-scheme <SCHEME>` | — | Scheme prepended to a pasted token (default `Bearer`; empty sends the raw token) |
| `--public-base-url <URL>` | `HARNX_MCP_REMOTE_PUBLIC_BASE_URL` | Public base URL of the connect pages; all links and the OAuth redirect URI derive from it |
| `--http-bind <ADDR>` | `HARNX_MCP_REMOTE_HTTP_BIND` | Bind address for the connect pages (default `127.0.0.1:0`) |
| `--trusted-user-header <NAME>` | — | Request header that must carry the connecting user's identity (hosted deployments) |
| `--single-user` | — | Serve only sessions without a harnx user identity (local use) |
| `--tools-list-patch <JAQ>` | — | Repeatable CLI-only `jaq` patch for each `tools/list` result page |
| `--tool-call-patch <JAQ>` | — | Repeatable CLI-only `jaq` patch for each outgoing `tools/call` params object |
| `--tool-result-patch <JAQ>` | — | Repeatable CLI-only `jaq` patch for each completed `tools/call` result |

In native mode `--bearer-token` and auth values in `--header` are rejected at
startup, so no process-wide credential can act as a fallback for another
user's calls.

The credential in use is removed from upstream error text, tool results and
input requests. An input request that contains it in a link or in the form's
structure or data is withheld, by the same rules as in [shared
mode](#shared-nats-mode-default).

Instances refresh user registrations every 30 seconds. Each instance also
adopts live registrations whose catalog and active credential have the same
connection ID, so a surviving instance keeps tools available after another
instance crashes. Read or write failures retain refresh work for the next tick;
one user's failure doesn't stop the other users' refreshes.

Registrations expire after 90 seconds without a successful refresh. A running
instance never recreates a missing registration during refresh, so a disconnect
can't be undone by a stale refresher. If every instance stops, or a NATS outage
lasts long enough for registrations to expire, restart an instance to republish
matching active catalogs without contacting the upstream.

See [`docs/tool-credentials.md`](../../docs/tool-credentials.md) for key
generation, local and hosted setup, and provider recipes.

## Environment Variables

Command-line flags for the shared and stdio modes (except `--header`, `--oauth-client-id`, `--oauth-client-secret-file`, `--oauth-scope`, `--mcp-stdio`, `--enable-tool`, `--tools-list-patch`, `--tool-call-patch`, `--tool-result-patch`, `--result-shape`, `--no-retain-result`, `--no-result-outline`, and `--tool-result-policy`) have corresponding environment variables:

| Flag | Environment Variable | Description |
| :--- | :--- | :--- |
| `--url <URL>` | `MCP_REMOTE_URL` | **Required.** The URL of the remote MCP server. |
| `--bearer-token <TOKEN>` | `MCP_REMOTE_BEARER_TOKEN` | Token for the `Authorization: Bearer` header. HTTPS required unless loopback or `--insecure` is set. |
| `--insecure` | `MCP_REMOTE_INSECURE` | Allow credentials over plaintext HTTP for non-loopback endpoints (does not disable TLS certificate verification). |
| `--header <NAME:VALUE>` | (None) | Repeatable flag for custom HTTP headers. |
| `--tls-cert <PATH>` | `MCP_REMOTE_TLS_CERT` | Path to the client's PEM certificate. |
| `--tls-key <PATH>` | `MCP_REMOTE_TLS_KEY` | Path to the client's PEM private key. |
| `--tls-ca <PATH>` | `MCP_REMOTE_TLS_CA` | Path to a custom CA certificate bundle (PEM). |
| `--strict-session` | `MCP_REMOTE_STRICT_SESSION` | Require stateful sessions; disable stateless fallback. |
| `--oauth-token-url <URL>` | `MCP_REMOTE_OAUTH_TOKEN_URL` | OAuth 2.0 token endpoint; selects client-credentials mode (see above). |
| `--name <NAME>` | `HARNX_MCP_REMOTE_NAME` | Tool server name; required in shared NATS mode. |
| `--mcp-stdio` | (None) | Run the stdio proxy instead of registering on NATS. |
| `--enable-tool <GLOB>` | (None) | Repeatable. Publish only matching upstream tools. Shared NATS mode only. |
| `--max-result-bytes <BYTES>` | `HARNX_MCP_MAX_RESULT_BYTES` | Per-result serialized byte cap (default `131072`, minimum `1024`; CLI wins). All modes. |
