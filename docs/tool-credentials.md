# Tool Server Credentials

Users can connect tool servers — starting with remote MCP servers such as
Atlassian/Jira, GitHub, Pendo and Formative — to **their own** account, so
tools act with their identity and their access limits. Credentials are stored
encrypted in NATS, per user and per tool server, and users connect them
without ever pasting a secret into chat.

Only `harnx-mcp-remote` in native mode supports **per-user** stored credentials
today. (For a single machine identity shared by every user, see
[Shared mode: OAuth client credentials](#shared-mode-oauth-client-credentials-machine-to-machine).)
The crate backing the storage (`harnx-credentials`) is reusable by other tool
servers, but no other server is wired up.

## How a connection works

Each credentialed tool server publishes three management tools alongside its
upstream tools:

| Tool | What it does |
| :--- | :--- |
| `<server>_connect` | Starts a connect flow and shows a link to open in a browser |
| `<server>_disconnect` | Removes your stored credential; your tools disappear from your sessions |
| `<server>_credential_status` | Shows whether you are connected, as whom, and when the credential expires |

The model can call `<server>_connect` on its own (the link appears in the web
UI or TUI), or the user can start it directly:

```sh
harnx credentials connect jira          # prints the link, waits for completion
harnx credentials list                  # connected/expiry status per server
harnx credentials disconnect jira       # removes the credential
```

The TUI exposes the same commands as dot commands: `.credentials`,
`.credentials connect jira`, `.credentials disconnect jira`.

The link opens the tool server's own connect page — a small web page the tool
server hosts. OAuth consent happens there; for token-based servers the token
is pasted into a form there. The secret goes straight from the browser to the
tool server over HTTPS and is never seen by the model, the session log, or
the CLI/TUI. Links are single-use, unguessable, and expire after 10 minutes.

These commands act for your **operator identity** — the same `user_id` harnx
stamps on your new sessions (see
[Session User Identity](configuration/identity.md#session-user-identity)) — not
for whoever owns an active session. In the TUI, `.credentials` always manages
your own credentials even when the attached session belongs to someone else,
and says whose credentials it is managing.

After connecting, your upstream tools appear in your sessions from the next
model completion. Other users never see or reach them: every call goes
upstream with your credential, with no fallback to another user's credential
or a shared token.

## Key files

Credentials are encrypted at rest with ChaCha20-Poly1305 using keys from a
**key file**. Generate one with:

```sh
harnx-credentials-keygen > /etc/harnx/jira-credentials-key.json
chmod 600 /etc/harnx/jira-credentials-key.json
```

The file looks like:

```json
{ "active": "k1", "keys": { "k1": "<base64 32 bytes>" } }
```

Rules for key files:

- Pass the file with `--credentials-key-file` (or `HARNX_CREDENTIALS_KEY_FILE`).
  Supplying it selects native mode. Without it, `harnx-mcp-remote` uses one
  process-wide credential and registers directly on NATS (shared mode, see
  [below](#shared-mode-oauth-client-credentials-machine-to-machine)), or runs
  as a stdio proxy with `--mcp-stdio`. Native mode rejects `--mcp-stdio` and
  `--enable-tool`.
- A missing or invalid key file is a startup error. The server never generates
  a key on its own and never derives one from the NATS token.
- **All instances** of one tool server share the same key file. Different
  tool servers use separate keyrings; a ciphertext moved to another server or
  key fails to decrypt.
- Treat the file like a password: restrict its permissions, back it up
  somewhere safe, and keep it out of source control. **Losing it means every
  user must connect again** — there is no recovery without the key.
- To rotate, add a new key under `keys` (keeping the old one for decryption),
  set it as `active`, and restart. Remove the old key once no ciphertext
  references it.

## Configuring a tool server

Native-mode `harnx-mcp-remote` runs directly (no `harnx-mcp-bridge`) in
`tool_servers/*.yaml`:

```yaml
command: harnx-mcp-remote
enabled: true
description: >-
  Jira, connected with each user's own Atlassian account.
args:
  - --url
  - https://atlassian.com/atlassian-connect/24a718ff-40d0-48d9-95e6-64ee72264183/mcp
  - --name
  - jira
  - --credentials-key-file
  - /etc/harnx/jira-credentials-key.json
  - --auth-methods
  - oauth
  - --oauth-scope
  - offline_access
  - --oauth-scope
  - read:atlassian
  - --credential-ttl
  - 365d
```

Complete example configs live in
[`example_config/tool_servers/`](../example_config/tool_servers)
(`jira-oauth.yaml`, `github-token.yaml`, `pendo-token.yaml`).

### Flags

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--credentials-key-file <PATH>` | — | Enables native mode; see [Key files](#key-files) |
| `--name <SERVER>` | — (required) | Server name used for `<server>_connect` tool names |
| `--auth-methods <LIST>` | `oauth,token` | Connect methods offered on the page: `oauth`, `token` (comma-separated) |
| `--oauth-client-id <ID>` | — | Pre-registered OAuth client; without it dynamic client registration is attempted |
| `--oauth-client-secret-file <PATH>` | — | Secret file for a pre-registered confidential client |
| `--oauth-scope <SCOPE>` | provider default | OAuth scope; repeatable |
| `--credential-ttl <DURATION>` | `365d` | Default and maximum absolute credential lifetime |
| `--token-header <NAME>` | `Authorization` | Header carrying a pasted token upstream |
| `--token-scheme <SCHEME>` | `Bearer` | Scheme prepended to a pasted token; pass `''` to send the raw token |
| `--public-base-url <URL>` | `http://127.0.0.1:{port}` | Public base URL of the connect pages; all links and the OAuth redirect URI derive from it |
| `--http-bind <ADDR>` | `127.0.0.1:0` | Bind address for the connect pages. A non-loopback bind requires `--public-base-url` |
| `--trusted-user-header <NAME>` | — | Request header that must carry the connecting user's identity (hosted deployments) |
| `--single-user` | off | Serve only sessions without a harnx user identity (local use) |
| `--tools-list-patch <JAQ>` | — | Repeatable CLI-only `jaq` patch for each `tools/list` result page (no env var); see [Patching MCP Messages](configuration/tool-servers.md#patching-mcp-messages---tools-list-patch---tool-call-patch---tool-result-patch) |
| `--tool-call-patch <JAQ>` | — | Repeatable CLI-only `jaq` patch for outgoing `tools/call` params (no env var) |
| `--tool-result-patch <JAQ>` | — | Repeatable CLI-only `jaq` patch for completed `tools/call` results, applied after credential redaction (no env var) |

In native mode, `--bearer-token` and auth values in `--header` are rejected at
startup: there is deliberately no process-wide credential that could act as a
fallback for another user's calls.

### Expiry

Credentials carry an absolute expiry that defaults to 365 days
(`--credential-ttl`). A user pasting a token may pick an earlier expiry on the
connect page; a date beyond the server's maximum is rejected. OAuth access
tokens refresh automatically without user involvement, but **refresh never
extends the absolute expiry**. When the credential expires, calls fail with a
recoverable error telling the model to call `<server>_connect` again.

## Local setup

The default local harnx cluster creates sessions **without** a user identity.
Pick one of two modes:

1. **Per-user mode (recommended if you set `user_id`).** Add to `config.yaml`:

   ```yaml
   user_id: alice
   ```

   or export `HARNX_USER_ID=alice`. New local sessions are owned by `alice`,
   `jira_connect` connects as `alice`, and the credential is stored under
   `alice`. This is the same mode shared deployments use.

2. **Single-user mode.** Run the tool server with `--single-user`. It serves
   ownerless sessions only, stores the one credential under an ownerless
   principal, and publishes the tools as ownerless-only: sessions with an
   owner never see them. `--single-user` refuses to start with
   `--trusted-user-header` or a non-loopback `--http-bind`, because it must
   never be attached to a shared deployment.

With no `user_id` and no `--single-user`, `<server>_connect` answers with a
recoverable error asking the user to sign in or set `user_id`/`HARNX_USER_ID`.

Local mode needs no other setup: the connect pages bind to loopback on a
random port, and the browser on the same machine reaches them directly.

## Hosted setup

Hosted deployments route a URL subpath (for example
`https://harnx.example.com/tools/jira`) through the ingress/ALB **directly to
the tool server** — `harnx-serve` is not involved. The tool server is told
its public base URL and binds publicly:

```sh
harnx-mcp-remote \
  --url https://api.atlassian.com/.../mcp \
  --name jira \
  --credentials-key-file /etc/harnx/jira-credentials-key.json \
  --public-base-url https://harnx.example.com/tools/jira \
  --http-bind 0.0.0.0:8080
```

All connect links and the OAuth `redirect_uri`
(`{base}/callback`) derive from `--public-base-url`, and the routes are
served under its path (`/tools/jira/connect/...`), so the ingress subpath
needs no extra handling on the server.

Hosted deployment checklist:

- **Authenticate the subpath at the ingress** (ALB authentication, OAuth2
  proxy, etc.). Whoever can open a connect link can complete it, so the
  unguessable link alone is not enough on a public host.
- Make the tool server's HTTP port **reachable only through that ingress**.
- Have the ingress **strip or overwrite any client-supplied copy** of your
  identity header, so clients cannot present someone else's identity.
- Configure `--trusted-user-header <NAME>` (for example
  `x-amzn-oidc-identity` behind an AWS ALB). The connect page, the OAuth
  start and the completing POST/GET all require that header to carry the
  connecting user's `user_id`; a mismatch is a 403 and nothing is written.
- **Several instances** of one tool server may run behind one subpath (the
  connect flow state is shared through NATS, so any instance can serve any
  route). All instances must share the same key file and `--public-base-url`.

## Provider recipes

### Atlassian (Jira) — OAuth with dynamic client registration

Atlassian's remote MCP supports dynamic client registration (DCR), so no
client ID is needed. Request `offline_access` so the credential refreshes
automatically:

```sh
--auth-methods oauth --oauth-scope offline_access
```

See [`example_config/tool_servers/jira-oauth.yaml`](../example_config/tool_servers/jira-oauth.yaml).

### GitHub — personal access token or a pre-registered OAuth app

GitHub's remote MCP rejects dynamic client registration, so DCR cannot be
used. Either offer token paste (a PAT sent as `Authorization: Bearer`) or
configure a pre-registered OAuth app:

```sh
# PAT only
--auth-methods token

# Pre-registered OAuth app
--auth-methods oauth --oauth-client-id Iv1.xxx --oauth-client-secret-file /etc/harnx/github-secret
```

A DCR failure (HTTP 422 or otherwise) is reported as a configuration error
suggesting `--oauth-client-id` or `--auth-methods token`.

See [`example_config/tool_servers/github-token.yaml`](../example_config/tool_servers/github-token.yaml).

The example also declares a `github-mcp-attribution` middleware that appends an
attribution footer to comments, replies and review bodies posted through the
`github_*` comment tools; see
[GitHub comment attribution footer](middleware/github-attribution.md). Its
script, `example_config/tool_servers/middleware/github-mcp-attribution.py`, is
read when tool servers load, even while the server is disabled. Copy it to
`tool_servers/middleware/` next to your copy of `github-token.yaml`, or the
tool-server configuration fails to load. Delete the entry to opt out.

### Pendo-style API keys — a custom header with no scheme

Integration keys that go in a custom header with no scheme:

```sh
--auth-methods token --token-header x-pendo-integration-key --token-scheme ''
```

The header name and scheme come from server configuration, never from the
connect form.

To hide Pendo's fixed `subId` parameter from tool schemas and inject it on every call (initializing `.arguments` with `// {}` so no-argument calls succeed in `jaq`), add:

```sh
--tools-list-patch '.tools |= map(if .inputSchema.properties.subId then del(.inputSchema.properties.subId) | .inputSchema.required |= ((. // []) - ["subId"]) else . end)' \
--tool-call-patch '.arguments = ((.arguments // {}) + {subId: "<SUB_ID>"})'
```

See [`example_config/tool_servers/pendo-token.yaml`](../example_config/tool_servers/pendo-token.yaml) and [Patching MCP Messages](configuration/tool-servers.md#patching-mcp-messages---tools-list-patch---tool-call-patch---tool-result-patch).

<a id="proxy-mode-oauth-client-credentials-machine-to-machine"></a>

## Shared mode: OAuth client credentials (machine-to-machine)

Everything above describes native mode (`--credentials-key-file`), where each
person connects their own account through HTTP connect pages, optional dynamic
client registration (DCR), and per-user encrypted NATS storage.
`harnx-mcp-remote` also supports a process-wide identity shared by every
caller. By default it registers the upstream's tools directly on NATS, with no
`harnx-mcp-bridge` in front, in every auth mode: none, `--bearer-token`,
`--header`, mTLS (`--tls-*`) and an OAuth 2.0 `client_credentials` grant against
a token endpoint with the client secret in a file. Use the OAuth grant when the
upstream belongs to a service account, not to any human. Add `--mcp-stdio` to
run the stdio proxy for a stdio MCP host instead.

```yaml
# tool_servers/mcp-example.yaml
command: harnx-mcp-remote
enabled: true
description: "Example remote MCP server (service account)"
args:
  - --url
  - https://mcp.example.com/api
  - --name
  - mcp-example
  - --oauth-token-url
  - https://sso.example.com/oauth2/token
  - --oauth-client-id
  - svc-account
  - --oauth-client-secret-file
  - /etc/harnx/upstream-client-secret
  - --oauth-scope
  - mcp.read
```

The harnx worker supplies `HARNX_SERVER_SCOPE` and `HARNX_NATS_URL` to the
process. To run it by hand, set both, plus `HARNX_NATS_TOKEN` if the NATS
server needs a token and `HARNX_NATS_TLS`, `HARNX_NATS_TLS_CA`,
`HARNX_NATS_TLS_CERT` and `HARNX_NATS_TLS_KEY` if it uses TLS. To serve a
stdio host instead:

```sh
harnx-mcp-remote \
  --mcp-stdio \
  --url https://mcp.example.com/api \
  --oauth-token-url https://sso.example.com/oauth2/token \
  --oauth-client-id svc-account \
  --oauth-client-secret-file /etc/harnx/upstream-client-secret \
  --oauth-scope mcp.read
```

The OAuth mode is opt-in (`--oauth-token-url` / `MCP_REMOTE_OAUTH_TOKEN_URL`)
and never affects the other modes' defaults. It uses no DCR, connect
pages, or encrypted NATS token store: `--oauth-client-id` and
`--oauth-client-secret-file` (file-only, trailing CR/LF stripped, no environment
variable) are required, and tokens are cached in memory only (any returned
`refresh_token` is ignored).

Because the token is a process-wide credential, configuration validation
rejects `--bearer-token`, `MCP_REMOTE_BEARER_TOKEN`, custom `Authorization`
`--header` values (any case), malformed `--header` entries, and native mode
(`--credentials-key-file`) with static diagnostics before any network request.
Both the token URL and the MCP URL must parse as `http://` or `https://` with a
host and no embedded `user:pass@` credentials (even with `--insecure`), and each
must independently use `https://` or loopback (`localhost`, `127.0.0.1`,
`[::1]`) unless `--insecure` is passed. `--insecure` waives only the endpoint
HTTPS policy; it never disables TLS certificate verification. The HTTP clients
used for the grant and the MCP session ignore system proxies, never follow
redirects, and share the `--tls-ca`/`--tls-cert`/`--tls-key` identity.

In shared NATS mode, validation and secret-file reading happen at startup,
before the process contacts NATS or either endpoint, and the first token
exchange is part of each startup attempt. An attempt that can't connect and
list the upstream's tools within about 10 seconds is logged with a static
message and retried with backoff (1 second doubling to 60), without
registering in the meantime. A standalone deployment keeps retrying until the
token endpoint and upstream answer. Under the harnx worker a launch that hasn't
registered within 15 seconds is killed and reported unavailable
([#1391](https://github.com/dobesv/harnx/issues/1391)) until a later activation
starts it again, so a slow token endpoint or upstream handshake there can
still leave the tool server unavailable, not just late. The tool catalog is fixed at
startup: restart the server to pick up upstream tool changes. In the stdio proxy,
validation and token acquisition are lazy: `--healthz-addr` can report ready as
soon as the proxy starts listening, before OAuth flags, URLs, the secret
file, or the token endpoint are validated; endpoint validation and reading the
secret and TLS files happen on every upstream MCP connect, including
reconnects (without contacting either endpoint on failure), and a token
exchange runs on each connection's first authenticated request. Each token
exchange has a 30-second total deadline covering headers and body (1 MiB cap),
but during a stdio reconnect it also counts toward the 10 seconds a request
waits for the new connection; MCP streams keep no request timeout. Tokens with `expires_in` refresh lazily inside the 60-second
pre-expiry window on the same upstream session (`expires_in: 0` refreshes on
the next independent request), while responses omitting `expires_in` refresh
only on an identifiable HTTP `401`. `POST` and SSE `GET` requests replay at most
once on a positively identified HTTP `401`: the refresh step reuses a
replacement installed by another caller if it has not actually expired (the
60-second pre-expiry window is for proactive refresh only), and a replay is
not sent if the credentials are invalidated again before stamping. `DELETE`
does not replay, non-`401` errors (including `403`) never replay, and
statusless malformed `WWW-Authenticate` challenges fail closed without
retrying.

Upstream failure text can echo the presented token (including a token retired
mid-flight by rotation), so failed tool results (`is_error: true`), JSON-RPC
errors, and connect/recovery failures replace untrusted upstream text with
static diagnostics (preserving JSON-RPC error codes and, unless rewritten by
`--tool-result-patch`, `is_error`), while successful tool output passes through
unchanged. Upstream `input_required` prompts (MRTR) are withheld the same way:
the call fails with a static error, and shared NATS mode doesn't advertise the
tools as able to ask for input. Token-endpoint failures emit
only static text, the HTTP status when known, and at most one allowlisted
standard OAuth error code. In this mode only, stderr logging is restricted to
app-owned (`harnx*`) targets regardless of `HARNX_LOG_FILTER`/`HARNX_LOG_LEVEL`,
`rmcp`, `reqwest`, `hyper`, and `hyper_util` (exact targets and `::`
descendants) are excluded from OTLP exports regardless of `RUST_LOG` (while
app-owned OTLP telemetry stays active), and configured URLs are never logged.

When `--tool-result-patch` is configured, raw upstream failure text suppression
(in client-credentials mode) and credential redaction (in shared and native modes: every string value, plus object keys inside `structuredContent` and `_meta`)
still hold because both run on the original upstream result **before** the
result patch executes (and shared and native modes redact again afterwards). A result patch
can rewrite fields on the post-protection result—including changing `isError`—but
cannot recover suppressed upstream errors or unredacted credentials.

Shared mode also keeps what the bridge gave you: `--enable-tool <glob>`
(repeatable) publishes only matching upstream tools and rejects calls to the
rest, results over the size limit overflow to attachments, and the upstream's
`instructions_template` is forwarded. See the
[harnx-mcp-remote README](../crates/harnx-mcp-remote/README.md) for the full
flag list and migration notes.

## OpenAPI tool servers (`harnx-openapi-tools`)

For REST APIs described by Swagger 2.0 or OpenAPI 3.0.x–3.2.x specifications (such as
Jira Cloud REST v3), `harnx-openapi-tools` runs as a machine-identity tool
server rather than per-user `harnx-mcp-remote`:

- **Noninteractive OAuth 2.0 (`client_credentials`)**: Shares the same token
  lifecycle and `--oauth-token-url`, `--oauth-client-id`,
  `--oauth-client-secret-file` (file-only, trailing CR/LF stripped), repeatable
  `--oauth-scope`, `--tls-ca`/`--tls-cert`/`--tls-key`, and `--insecure` flags.
  Tokens stay in memory only, `refresh_token` is ignored, and concurrent calls
  share acquisition and 60-second pre-expiry renewal.
- **Static credentials and custom headers**: Alternatively pass `--bearer-token`
  (or `HARNX_OPENAPI_BEARER_TOKEN`) or repeatable `--header "Name: Value"` (for
  example `Authorization: Basic ...` or an API-key header). OAuth conflicts with
  `--bearer-token`, `HARNX_OPENAPI_BEARER_TOKEN`, and fixed `Authorization`
  headers, while non-`Authorization` `--header` values (such as
  `X-Atlassian-Token: no-check`) remain usable alongside OAuth.
- **Spec-credential isolation and destination opt-in**: Spec `security` /
  `securitySchemes` never pick runtime credentials; header credentials and
  reserved headers (`Authorization`, `Proxy-Authorization`, `Cookie`) are
  excluded from model arguments, and query/cookie API-key injection is
  unsupported and diagnosed at startup. Remote `--spec-url` fetches share only
  `--tls-ca` and never receive API credentials or `--tls-cert`/`--tls-key`.
  Private and loopback API, IdP, or spec hosts require explicit
  `--allow-destination <HOST[:PORT]>`; metadata and special-purpose ranges stay
  blocked, redirects are never followed, and `--insecure` never disables TLS
  certificate verification.
- **401 and redaction boundary**: Read-only `GET`, `HEAD`, and `OPTIONS` calls
  refresh and replay at most once on an explicit HTTP `401`; mutations never
  replay. Known credentials, active/retired OAuth tokens, and encoded variants
  are redacted from returned bodies, allowed headers, and error messages.
- **Caller identity headers (opt-in)**: Pass `--user-id-header <NAME>` and/or
  `--session-id-header <NAME>` to attach opaque labels from Harnx's trusted
  NATS invocation context on API operation requests alongside machine
  credentials (no defaults): the stamped session owner/operator `user_id` (from
  HTTP ingress, parent-session inheritance, or a `config.yaml`/cluster default—not
  necessarily the individual prompt sender) and the session's local correlation
  ID (never the storage key or agent name; 6 characters when server-generated,
  though client-chosen IDs can be longer and local IDs are not unique across
  agents or session reuse). Missing, empty, or non-header-safe values (non-ASCII,
  control/CR/LF, or leading/trailing whitespace) are omitted without error
  (non-header-safe values log a value-free warning naming the header), and
  MCP-hosted calls (`--mcp-stdio`, `--mcp-http`) carry no identity so neither
  header is sent.
  - *Trust prerequisite*: NATS publish ACLs only limit who may send tool calls
    (trusted dispatchers); anyone able to publish to the server's tool-call
    subjects can assert values forwarded alongside machine credentials. Whenever
    HTTP input supplies a forwarded identity (for example, `harnx-serve` or
    `harnx-a2a-server` requests, whether direct or proxied), require verified
    identity sources with no route around that check—such as authenticated
    caller checks that strip or replace client-supplied headers rather than
    trusting unverified request inputs (see
    [Session User Identity](configuration/identity.md#session-user-identity)).
  - *Scope and boundaries*: Configured names are reserved from model-facing
    schemas, model-supplied values fail before any API request, startup rejects
    invalid names and collisions (`--header`, `--allow-header`, blocked
    transport headers, client-owned `Accept`/`Accept-Encoding`, or spec
    credential slots), `TRACE` is blocked while either flag is configured, and
    identity headers are added only to API operation requests (including
    unchanged on OAuth `401` `GET`/`HEAD`/`OPTIONS` replays, never on startup
    spec fetches or OAuth token acquisition/renewal).
    Operator opt-in is server-wide configuration rather than end-user consent
    and sends user-correlated data to `--base-url`; recipients and
    intermediaries may retain logged IDs, and disabling forwarding does not
    remove copies already sent (use `https://`, configure only the header(s)
    needed; redirects are not followed). These IDs supplement
    machine authentication rather than replacing it, the local session ID is a
    correlation label rather than proof of identity, and values are not redacted
    from responses so echoed IDs can reappear in both success and error tool
    results and NATS invocation journals even if a `script_tools` wrapper
    filters output:

  ```yaml
  # tool_servers/*.yaml
  args:
    # ... --spec, --base-url, and auth flags ...
    - --user-id-header
    - X-Harnx-User
    - --session-id-header
    - X-Harnx-Session
  ```

See the [harnx-openapi-tools README](../crates/harnx-openapi-tools/README.md) for
full CLI options, request/response formats, and payload limits.

## Security model and limits

Native mode (`--credentials-key-file`):

- Secrets never pass through chat, tool arguments, tool results, session
  properties, session logs, interaction responses or the invocation journal.
  They are entered only on the tool server's connect page and travel only
  between the browser, the tool server and the upstream provider.
- Credentials are stored encrypted per user and per server, with an absolute
  expiry, and every mutation is compare-and-set fenced by a per-connection
  ID, so a stale or racing instance cannot corrupt another user's state.
- **Known limitation:** every harnx component still shares one NATS token.
  Anything holding that token could publish forged tool registrations or send
  tool requests with another `user_id`. This feature gives *per-user
  routing*, not hard multi-user isolation. Tokens themselves never leave the
  tool server process and are encrypted at rest. Hard isolation needs scoped
  NATS credentials (a planned follow-up).

Client-credentials mode (`--oauth-token-url`):

- Client secrets come only from `--oauth-client-secret-file`, tokens stay in
  memory for the server process, configured URLs are never logged, upstream error
  text is replaced with static diagnostics on failed tool results and JSON-RPC
  or connect errors (successful tool output is unmodified), upstream
  `input_required` prompts are withheld behind a static error, and dependency
  payload targets (`rmcp`, `reqwest`, `hyper`, `hyper_util`) are excluded from
  stderr and OTLP exports.

Follow-ups not included here: per-component NATS credentials, and a
credentials settings page in the web app.
