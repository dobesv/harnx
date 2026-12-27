# OpenAPI tools (`harnx-openapi-tools`)

Expose operations from Swagger 2.0 and OpenAPI 3.0.x, 3.1.x, and 3.2.x specs as tools through Harnx's `Toolset` interface (NATS toolset by default, plus `--mcp-stdio`, `--mcp-http`, and `--list-tools`).

Raw OpenAPI tools are intended mainly as building blocks for curated [script tools](../../docs/script-tools.md) or narrowed `--include-operation` / `--enable-tool` selections. Don't assume every LLM provider accepts a full 630-operation catalog in one request, and don't treat schema constructibility as proof of live Jira business behavior or authorization across tenant- or app-restricted endpoints.

## Quick start

Inspect a local specification offline (no `--base-url`, no NATS broker, no API/token calls, no secret file reads):

```sh
harnx-openapi-tools --spec ./openapi.json --list-tools --format json
```

Serve over NATS (default), MCP stdio, or MCP Streamable HTTP (default port `3011`):

```sh
harnx-openapi-tools \
  --spec ./jira-swagger-v3.json \
  --base-url https://api.atlassian.com/ex/jira/<cloud-id> \
  --allow-header X-Atlassian-Token \
  --oauth-token-url https://auth.atlassian.com/oauth/token \
  --oauth-client-id <client-id> \
  --oauth-client-secret-file /etc/harnx/jira-client-secret \
  --oauth-scope read:jira-work
```

Pass `--mcp-stdio` or `--mcp-http --host 127.0.0.1 --port 3011` to serve MCP instead of NATS (`--mcp-http` defaults to `0.0.0.0:3011` with no inbound auth; see [Trust model](#trust-model)). All value flags accept `--flag VALUE` or `--flag=VALUE`.

## Specification loading and supported subset

- **Sources (`--spec` vs `--spec-url`)**: Provide exactly one of `--spec <FILE>` (local JSON or YAML) or `--spec-url <URL>` (fetched once at startup).
- **Load bounds**: Both local reads and remote fetches cap raw source size at `8 MiB` (`DEFAULT_MAX_SPEC_BYTES`). JSON specs parse directly from that `8 MiB` input without a separate decoded-tree cap; YAML decoding additionally caps total decoded output (including expanded aliases) at `8 MiB` of UTF-8 string and key bytes and `262,144` values (`MAX_YAML_VALUES`). Remote fetches add a `30s` total timeout (`DEFAULT_FETCH_TIMEOUT_SECONDS`), follow no redirects (3xx fails), ignore ambient proxies, and send **no** API credentials, `Authorization` headers, or inherited API client certificates (`--tls-cert` / `--tls-key`); caller identity headers (`--session-id-header` / `--user-id-header`) are attached only to API operation requests, not spec fetches. Only `--tls-ca` is shared with `--spec-url`; use paired `--spec-tls-cert` / `--spec-tls-key` PEM files to explicitly enable mTLS for the spec fetch.
- **Supported spec subset**:
  - Swagger 2.0 (`swagger: "2.0"`) and stable OpenAPI 3.0.x, 3.1.x, and 3.2.x in JSON or YAML, with local `$ref` resolution (including recursive request schemas).
  - HTTP methods: `get`, `put`, `post`, `delete`, `patch`, `head`, `options`, `trace`, plus OpenAPI 3.2 `query` and `additionalOperations` (custom HTTP tokens, preserving capitalization). `QUERY` is read-only and eligible for the same conservative OAuth 401 replay as GET/HEAD/OPTIONS (note: `TRACE` is refused at dispatch time if any configured or caller-supplied header, identity header flag (`--session-id-header` / `--user-id-header`), configured OAuth, or a request body is present).
  - Parameter locations and serialization styles: `path`, `query`, `header` (plus Swagger 2.0 `body` / `formData`). Swagger 2.0 supports `collectionFormat: csv` and `multi` for `query`/`formData`, and `csv` for `path`/`header`. OpenAPI 3.x supports `form` (`query`/`cookie` parser check) and `simple` (`path`/`header`/`query`) with `explode`.
- **Rejected or diagnosed up front**:
  - Unknown, malformed, or prerelease spec versions, external/network or anchor `$ref`s, path-item or request media-entry `$ref`s (inline media entries instead of using 3.2 `components.mediaTypes`), cookie parameters (including 3.2 `style: cookie`), 3.2 `querystring` parameters, unsupported `collectionFormat`/`style` values, and unknown path-item keys fail before hosting with method/path/ref context. Request media using 3.2 `itemSchema`, `prefixEncoding`, or `itemEncoding` also fail up front; streaming and positional request encoding are not implemented.
  - Custom JSON Schema dialects and schema `$id`, `$anchor`, `$dynamicAnchor`, and `$dynamicRef` are rejected for reachable 3.1/3.2 input schemas because their reference scopes cannot be preserved by the local-pointer compactor. `$self` is metadata for the supported document-local pointer references; it never enables remote resolution.
  - Only outbound operations under `paths` become tools. Callback and webhook declarations, response schemas (including streaming response `itemSchema`), and tag metadata do not create tools or install inbound HTTP handlers. Response bodies retain the existing bounded JSON/text/base64 handling; there is no incremental streaming API.
  - Spec `security` / `securityDefinitions` / `securitySchemes` are informational only: they never select authentication or block registration. Query and cookie API-key placements are unsupported, emitted in `Catalog::credential_diagnostics` (scheme and parameter names only, never values), and rejected if configured as model inputs, while operations remain available for operator-supplied auth.

### Version compatibility

The supported stable lines are Swagger **2.0**, OpenAPI **3.0.x** (through **3.0.4**),
**3.1.x** (through **3.1.2**), and **3.2.x** (through **3.2.1**).
The latest stable release was checked against the [OpenAPI Initiative publications](https://spec.openapis.org/oas/)
on 2026-11-29. Patch versions within these minor lines share a format; future minor
versions and prereleases require an explicit compatibility update. Both JSON and YAML
load through the same normalization pipeline. This is support for the subset above,
not a full OpenAPI document validator or an implementation of every feature.

OpenAPI 3.1/3.2 schemas use JSON Schema 2020-12: null types and type unions,
boolean schemas, numeric exclusive bounds, `const`, `prefixItems`,
`dependentSchemas`, `unevaluatedProperties`/`unevaluatedItems`, and local recursive
references are preserved. Constraints beside `$ref` apply together with the target's
constraints. The default OAS dialects (including published dated 3.1/3.2 dialects)
and `https://json-schema.org/draft/2020-12/schema` are accepted. OpenAPI 3.0's
`nullable: true` widens its declared type; it has no special meaning in 3.1/3.2,
where nullability must be explicit, such as `type: [string, "null"]`.

## Source patches, operation selection, and naming

### Ordered `jaq` source patches (`--spec-patch`)

Pass repeatable `--spec-patch <JAQ>` (max `32` stages, `4096` UTF-8 bytes per expression, `8 MiB` / depth `128` per stage) to transform the parsed spec object in order before normalization and selection:

- Each stage runs a trusted operator `jaq` expression and must output a single JSON object.
- Host-effect builtins (`env`, `now`, `halt`, `halt_error`, `debug`, `stderr`, `localtime`, `strflocaltime`, `strptime`, `input`, `inputs`), globals, and `import`/`include` are disabled.
- Patch errors report only the 1-based stage index and failure category, never expression text or document content.

**Jira Cloud v3 default vs patched mode:** Default mode preserves the pinned Jira Cloud REST v3 snapshot verbatim: all `630` operations register, and `Catalog::schema_diagnostics` diagnoses the contradictory upstream schemas on `POST /rest/api/3/bulk/issues/move` (`IssueBulkMovePayload` / `targetToSourcesMapping`) and `PUT /rest/api/3/issuesecurityschemes/{schemeId}/level/{levelId}/member` (`SecuritySchemeMembersRequest`). Passing these three ordered `--spec-patch` flags repairs those `required` typos while keeping `additionalProperties: false` and the original spec file untouched, making all `630` operations constructible:

```sh
--spec-patch '.components.schemas.IssueBulkMovePayload.required[0] = "targetToSourcesMapping"' \
--spec-patch '.components.schemas.targetToSourcesMapping.required[4] = "issueIdsOrKeys"' \
--spec-patch '.components.schemas.SecuritySchemeMembersRequest.required[0] = "members"'
```

### Opt-in operation selectors (`--include-operation`)

Without `--include-operation`, the server publishes the full normalized catalog. Pass repeatable `--include-operation <SEL>` to keep a positive union:

- `id:<glob>`: matches the post-patch, unsanitized `operationId`, case-sensitively. Operations without an `operationId` never match `id:`.
- `route:<METHOD> <path-glob>`: matches HTTP method (`*` or HTTP token, case-insensitive) and declared path template (case-sensitive, must start with `/`).
- `*` matches any sequence of bytes including `/`; there is no regex, `?`, brace, comma, or negation syntax.
- Every selector must match at least one operation (an unmatched selector fails startup). Raw names are assigned across the full normalized catalog before filtering, so selected tools keep stable names, and excluded operations are absent from both discovery and dispatch.
- `--include-operation` runs before the shared runner's `--enable-tool <glob>`, which filters by final raw tool name.

### Naming and the package boundary

Raw names are derived deterministically from `operationId` (or `{method}_{path}` when absent), folded to ASCII `[A-Za-z0-9_-]` with an `op_` prefix if starting with a digit, and disambiguated on collision or truncation with `_<8-hex-sha256>` (plus a counter suffix if needed).

The standalone server budgets `<server>_<raw>` within `64` characters using `--name <NAME>` (default `openapi`) and rejects any `--name` that leaves fewer than `24` characters for raw names. When a tool server lives inside a Harnx package and is consumed from another package, Harnx qualifies the model-facing name as `<package>__<server>_<raw>` — a prefix the standalone generator cannot predict. Harnx serves those qualified names unchanged (so wrapper selectors stay bound) and emits a `tool-name-too-long` warning in `harnx validate` and discovery logs when a name exceeds `64` characters; providers that cap tool names at 64 characters will reject those long names.

## Offline listing and lazy startup

- `--list-tools` (optionally `--format json`) prints the advertised tools and exits without connecting to NATS, reading `--oauth-client-secret-file` or `--tls-cert` / `--tls-key`, or contacting `--base-url` / `--oauth-token-url` (`--base-url` is not required). With a local `--spec`, it also reads no `--tls-ca` file and resolves no DNS; with `--spec-url`, it reads `--tls-ca` and `--spec-tls-cert` / `--spec-tls-key` if set, resolves DNS, and fetches the spec once. Local listing reads none of these TLS files.
- With a local `--spec`, `harnx validate` runs `--list-tools --format json` completely offline.
- When serving, startup checks flags, URL syntax, and destination policy statically (fetching `--spec-url` with its configured CA and spec client identity) and defers reading `--oauth-client-secret-file`, loading `--tls-cert` / `--tls-key`, and acquiring the first OAuth token until the first tool invocation.
- Library callers using `harnx_openapi_tools::dispatch::Dispatcher` should read `Toolset::tools()` (rather than `Catalog::tool_specs()`) for authoritative discovery when `--header`, `--allow-header`, `--session-id-header`, or `--user-id-header` alters tool schemas.

## Base URL, request arguments, and headers

### Fixed `--base-url` and prefix preservation

`--base-url <URL>` (required to serve) sets the scheme, host, optional port, and fixed path prefix for every call. It cannot contain embedded `user:pass@`, a query string, or a fragment. Operation paths always append without stripping the configured prefix: for example, `--base-url https://api.atlassian.com/ex/jira/<cloud-id>` plus `/rest/api/3/issue` requests `/ex/jira/<cloud-id>/rest/api/3/issue`. Path parameters are percent-encoded as data; dot-segment escapes, backslashes, and authority replacement are rejected. Spec `servers`, `host`, and `basePath` values are normalized for metadata only and never executed.

### Tool input groups and media encoding

Each tool uses the groups `path`, `query`, `headers`, and `body` shown in its input schema.

For a JSON-only body, `body` is the JSON value directly (including arrays or scalars, such as `{"body": ["a", "b"]}`). For multi-media, wildcard, or non-JSON bodies, use the discriminated `body` object:

| Wire body | Example `body` |
|---|---|
| JSON | `{"content_type":"application/json","encoding":"json","value":{"name":"Example"}}` |
| Text | `{"content_type":"text/plain","encoding":"text","text":"Example"}` |
| URL-encoded form | `{"content_type":"application/x-www-form-urlencoded","encoding":"form","fields":[{"name":"columns","value":"summary"},{"name":"columns","value":"status"}]}` |
| Multipart | `{"content_type":"multipart/form-data","encoding":"multipart","parts":[{"name":"file","filename":"note.txt","content_type":"text/plain","base64":"aGkK"},{"name":"comment","text":"Example"}]}` |
| Binary | `{"content_type":"image/png","encoding":"base64","base64":"iVBORw0KGgo="}` |

- Supply a concrete `content_type`: exact advertised media entries win over `type/*` wildcards, which win over `*/*`.
- `application/json-patch+json` operations accept an array of JSON Patch operations.
- `fields` and `parts` preserve order and repeated names; multipart file bytes are inline standard padded `base64` only (no host file paths or URLs, and no `/` or `\` in `filename`). The dispatcher sets `Content-Type` and multipart boundaries.

### Fixed headers and per-call `--allow-header`

- **Fixed operator headers (`--header "Name: Value"`, repeatable)**: Sent on every request, except `TRACE` calls fail at dispatch when any fixed header is configured. May carry credentials (for example `Authorization: Basic <base64>` or `X-Api-Key: ...`) or fixed API headers (for example `X-Atlassian-Token: no-check`). Non-`Authorization` headers remain usable alongside OAuth.
- **Fixed bearer token (`--bearer-token <TOKEN>` or `HARNX_OPENAPI_BEARER_TOKEN`)**: Sends `Authorization: Bearer <TOKEN>`. When both are set, `--bearer-token` wins; setting `HARNX_OPENAPI_BEARER_TOKEN` keeps the token off the process command line. Conflicts with `--header "Authorization: ..."` and with OAuth.
- **Per-call model headers (`--allow-header <NAME>`, repeatable)**: Adds extra caller-settable headers (such as `Range` or `X-Atlassian-Token`) to each tool's `headers` group alongside non-protected header parameters declared in the spec.
- **Protected headers**: `Authorization`, `Proxy-*`, `Cookie`, `Cookie2`, `Set-Cookie`, `Set-Cookie2`, `Host`, framing/hop-by-hop headers (`Content-Type`, `Content-Length`, `Transfer-Encoding`, `Content-Encoding`, `Connection`, `Keep-Alive`, `TE`, `Trailer`, `Upgrade`, `Expect`, `HTTP2-Settings`), forwarding/override headers (`Forwarded`, `Via`, `X-Forwarded-*`, `X-Real-IP`, `X-HTTP-Method`, `X-Method-Override`, `X-HTTP-Method-Override`, `X-Original-URL`, `X-Original-URI`, `X-Rewrite-URL`), spec-declared header API keys, configured identity headers (`--session-id-header`, `--user-id-header`), and any header fixed by `--header` are rejected case-insensitively as model inputs.

### Caller identity headers (`--session-id-header`, `--user-id-header`)

Pass `--user-id-header <NAME>` and/or `--session-id-header <NAME>` to forward caller identity from Harnx's trusted invocation context on API operation requests:

```yaml
# tool_servers/jira.yaml
command: harnx-openapi-tools
args:
  - --spec
  - /etc/harnx/specs/jira-swagger-v3.json
  - --base-url
  - https://api.atlassian.com/ex/jira/<cloud-id>
  - --user-id-header
  - X-Harnx-User
  - --session-id-header
  - X-Harnx-Session
```

- **Deployment trust prerequisites (`--user-id-header`, `--session-id-header`)**: NATS publish ACLs only limit who may send tool calls (workers/runtimes); anyone allowed to publish to the server's tool-call subjects can assert arbitrary `user_id` or session ID values forwarded alongside machine credentials. Require NATS publish ACLs before enabling either flag, and whenever HTTP input supplies a forwarded identity (for example, `harnx-serve` or `harnx-a2a-server` requests, whether direct or proxied), require verified identity sources with no route around that check—such as authenticated caller checks that strip or replace client-supplied headers rather than trusting unverified request inputs (see [Session User Identity](../../docs/configuration/identity.md#session-user-identity)). Treat forwarded IDs as correlation/attribution labels, not authorization.
- **Opt-in, no defaults**: Without a flag, no identity header is injected for that slot and any spec header parameter of the same name keeps its ordinary model-input behavior.
- **What each header carries**:
  - `--user-id-header` sends `ToolInvocationContext.user_id`—the session's stamped owner/operator identity (from HTTP ingress, parent-session inheritance, or a `config.yaml`/cluster `user_id` default). It is **not** guaranteed to identify the individual human who sent a prompt (for example, in shared or `admin`-accessed sessions).
  - `--session-id-header` sends `ToolInvocationContext.invoking_session.session_id`—the invoking session's local correlation ID (never the internal storage key or agent name). Generated IDs are 6 characters by default, though client-chosen IDs can be longer, and local IDs are not globally unique across agents or permanently bound if a deleted ID is reused.
  - Values never come from model arguments.
- **Value contract and omission**: Both IDs are sent as opaque, recipient-compatible labels. Missing or empty context values omit that header without error, even if the spec marks a parameter of that name `required` (the upstream API may then reject the call). Values that cannot travel cleanly as HTTP headers (such as control characters/CR/LF, non-ASCII bytes, or leading/trailing whitespace) are omitted without failing the call, and a warning naming the header (never the value) is logged.
- **MCP-hosted calls carry no identity**: MCP-hosted invocations (`--mcp-stdio`, `--mcp-http`) and contextless `Toolset::invoke` calls carry no session or user identity, so configured identity headers are always omitted there.
- **Schema reservation and model rejection**: Configured identity header names are removed from model-facing tool schemas (including any matching spec header parameter and its `required` entry), and model arguments supplying either name (in any casing) fail before any API request as recoverable `invalid_input` errors, whether or not the call carries context identity.
- **Startup validation**: Startup rejects invalid HTTP header names, names longer than `256` bytes, identical `--session-id-header` and `--user-id-header` names (case-insensitively), and collisions with blocked transport/encoder headers, client-owned headers (`Accept`, `Accept-Encoding`), fixed `--header` values, `--allow-header`, or spec-declared header API-key slots. Identity-header errors name the flag and header (except malformed-name errors, which name the flag and reason without echoing the raw value) and stay visible even when `--spec-patch` is used.
- **Request scope and `TRACE`**: Identity headers are added only to prepared API operation requests (not to startup spec fetches or OAuth token acquisition/renewal requests), count toward the `16 KiB` / `96`-header budget, and travel unchanged on OAuth `401` replays (`GET`/`HEAD`/`OPTIONS`). `TRACE` operations fail whenever either identity flag is configured, even on calls with no identity.
- **Privacy, consent, and redaction boundaries**:
  - Operator opt-in is server-wide configuration, not end-user consent: enabling either flag sends user-correlated data to `--base-url`. Recipients and intermediaries may retain logged IDs, and disabling forwarding does not remove copies already sent. Use `https://` (avoid `--insecure`), configure only the header(s) the upstream needs, and note that redirects (`3xx`) are never followed so identity headers are not forwarded across redirects.
  - These IDs supplement machine authentication (OAuth, `--bearer-token`, or `--header`); they do not replace it.
  - The local session ID is a correlation label, not proof of identity.
  - Identity values are not redacted by `SecretRedactor` and can reappear in both success and error tool results (including `http_error` upstream detail) as well as NATS invocation journals and session transcripts if the upstream echoes them—even when a `script_tools` wrapper filters fields out of the model's final output.

## Results, errors, wrappers, and limits

### Success and error payloads

A 2xx or 3xx response returns this four-field JSON object:

```json
{"status":204,"headers":{},"body_encoding":"empty","body":null}
```

- `body_encoding` is `json`, `text`, `base64`, or `empty` (`body` is `null` when empty). Non-UTF-8 or non-text/non-JSON responses return `base64`.
- `headers` contains only an allowlist (`content-type`, `content-range`, `location`, `request-id`, `x-request-id`, `x-correlation-id`, `x-arequestid`, `atl-traceid`, `x-amzn-requestid`, `x-ms-request-id`, `traceparent`, `retry-after`).
- **Redirects (`3xx`) are never followed**: the `3xx` envelope is returned directly. `location` keeps origin and path only (userinfo, query, and fragment are stripped, so signed download URLs are not preserved verbatim; unparseable values become `[invalid location]`).
- **Response sanitization**: Known configured secrets, active/retired OAuth tokens, and encoded variants are scrubbed by `SecretRedactor` from JSON strings/keys, text/base64 bodies, allowed headers, and error messages. Compressed non-`identity` `Content-Encoding` responses are rejected as `transport_error`.

HTTP `4xx`/`5xx` responses, invalid inputs, budget hits, and transport failures return recoverable tool errors with JSON text payload:

```json
{"error":{"kind":"http_error","message":"upstream returned HTTP 404","status":404}}
```

`kind` is `invalid_input`, `http_error`, `limit_exceeded`, `transport_error`, or `patch_error` (a [call patch](#call-patches---tool-call-patch) or [result patch](#result-patches---tool-result-patch) failed).

### Call patches (`--tool-call-patch`)

Pass repeatable `--tool-call-patch <JAQ>` to rewrite a call's arguments before they're validated and encoded. Use it when an API wants something agents get wrong, such as a JSON document inside a query field: the agent sends plain fields and the patch builds the wire format.

The first patch receives this object, and each later one receives the previous one's output. After the last patch, the output must have exactly these two keys and the original `name`:

```json
{"name":"listDetections","arguments":{"query":{"hostname":"db-1","from":"2026-01-01T00:00:00Z","to":"2026-01-02T00:00:00Z"}}}
```

`name` is the raw tool name, as `--list-tools` prints it, without the `<server>_` prefix. Every patch runs on every operation, so test `.name` to scope one. `arguments` holds the groups the agent sent (`path`, `query`, `headers`, `body`). A group it left out is missing, and jaq fails when you assign into a missing group, so write `.arguments.query = {q: "x"}` rather than `.arguments.query.q = "x"` unless you know it's there.

A call patch usually needs a `--spec-patch` beside it, because agents read the operation's schema and summary to decide what to send. In this example the spec declares `filter` as a query parameter with JSON `content`, which this server doesn't support. The spec patch replaces it with a string, declares the three plain fields, and tells agents which to use:

```jq
.paths["/detections"].get |= (
  .summary = "List detections for one host. Send hostname, from and to (RFC 3339 times) in query. Leave filter out: the server builds it."
  | .parameters = [.parameters[]? | select(.name != "filter")]
      + [("hostname", "from", "to", "filter") | {name: ., in: "query", schema: {type: "string"}}]
)
```

The call patch turns those fields into `filter` and removes them:

```jq
if .name != "listDetections" then .
elif (.arguments.query | [.hostname, .from, .to] | all(type == "string")) then
  .arguments.query |= (.filter = ({hostname, from, to} | tojson) | del(.hostname, .from, .to))
else error("hostname, from and to are required") end
```

In a `tool_servers/` entry:

```yaml
args:
  - --spec-patch
  - |
    .paths["/detections"].get |= (
      .summary = "List detections for one host. Send hostname, from and to (RFC 3339 times) in query. Leave filter out: the server builds it."
      | .parameters = [.parameters[]? | select(.name != "filter")]
          + [("hostname", "from", "to", "filter") | {name: ., in: "query", schema: {type: "string"}}]
    )
  - --tool-call-patch
  - |
    if .name != "listDetections" then .
    elif (.arguments.query | [.hostname, .from, .to] | all(type == "string")) then
      .arguments.query |= (.filter = ({hostname, from, to} | tojson) | del(.hostname, .from, .to))
    else error("hostname, from and to are required") end
```

**The schema checks only the patched arguments.** The agent's own arguments are checked for size, depth and number of values, then patched. The result goes through the same three checks again and is validated against the operation's schema. That has three consequences:

- Fields a patch consumes are never validated, so check them in the patch, as the example does with `all(type == "string")`.
- One schema is both advertised and used for validation, so declare the plain fields and the wire field in it, and don't mark either as required. Agents still see `filter`. The example overwrites whatever they put there.
- Path, header, credential and size rules apply to patched arguments with their usual errors, so a patch can't set a protected header or send the call to another host.

If a patch fails or returns the wrong shape, the call returns a `patch_error` and the server sends nothing, not even an OAuth token request:

```json
{"error":{"kind":"patch_error","message":"no API request was sent: --tool-call-patch patch 1 of 1 failed during evaluation"}}
```

The text passed to `error(...)` isn't included, because it could quote arguments, so put what the agent needs to know in the summary. The server also logs a warning with its configured name and the same message. Patched arguments that fail a later check return that check's usual error and aren't logged.

Tool-call displays and the NATS journal keep the arguments as the agent sent them. Patches run once per call; a retry after an expired OAuth token sends the same patched request.

An API response that quotes the request can show the agent patched values, so [don't put secrets in a patch](#limits-for-call-and-result-patches).

See [Limits for call and result patches](#limits-for-call-and-result-patches) for the rest.

### Result patches (`--tool-result-patch`)

Pass repeatable `--tool-result-patch <JAQ>` to rewrite `2xx`/`3xx` responses before anything else sees them. Patches run after secret redaction, and before the inline size check, previews, attachments, the NATS journal and display templates. Use them to drop fields an agent shouldn't get, or to shrink a response so it fits inline. They affect new responses only: the journal still holds the call's arguments, and results recorded before you added a patch keep their fields.

The first patch receives this object, and each later one receives the previous one's output:

```json
{"name":"listEvents","status":200,"headers":{"content-type":"application/json"},"body_encoding":"json","body":[]}
```

`name` is the raw tool name, as `--list-tools` prints it, without the `<server>_` prefix. Every patch runs on every operation, so test `.name` to scope one. This patch keeps three fields of each event and drops the headers:

```jq
if .name != "listEvents" then .
elif (.body | type) == "array" then
  .headers = {} | .body |= map({timestamp, status, rule})
else error("unexpected body") end
```

It checks that the body is an array, but not what the three kept fields contain. Use `error(...)` for shapes you don't expect: a final `else .` returns them to the agent unfiltered. Drop headers as well as body fields when they matter, since `location` can carry private identifiers.

A binary body can't stay `base64` once a patch changes it, but the patch can return `json` or `text` instead. Return `json` with `null` to withhold it:

```jq
if .name == "getReport" and .body_encoding == "base64" then
  .body_encoding = "json" | .body = null
else . end
```

In a `tool_servers/` entry, block scalars avoid most of the quoting:

```yaml
args:
  - --tool-result-patch
  - |
    if .name != "listEvents" then .
    elif (.body | type) == "array" then
      .headers = {} | .body |= map({timestamp, status, rule})
    else error("unexpected body") end
```

After the last patch, the output must follow these rules:

- `status`, `headers`, `body_encoding` and `body` are required. `name` may be left out but not changed, and is removed from the result. Other keys are rejected.
- `status` can't change.
- Headers can be dropped, not added or changed.
- A changed body must be `json`, or `text` with a string. It's redacted again, in case a patch joined fragments into a secret. Redaction matches the known spellings of configured secrets, so it won't catch one that a patch re-encodes some other way. A body the patch leaves alone keeps its encoding, including `base64` and `empty`.

If a patch fails or breaks a rule, the call returns a `patch_error` with the original status and no response data:

```json
{"error":{"kind":"patch_error","message":"upstream call completed with HTTP 200, but its result was withheld: --tool-result-patch changed the HTTP status","status":200}}
```

The API request has already completed at that point, so repeating a failed `POST` repeats the write. The server also logs a warning with its configured name and the same message, never response data or patch text.

**HTTP error bodies are withheld.** Patches don't run on `4xx`/`5xx` responses. While any result patch is configured, those errors carry only the status and `upstream detail omitted because --tool-result-patch is configured`, for every operation, including ones your patches ignore. An error with an empty body has no such note, and neither do read, size or content-encoding failures, whose fixed messages never quote the body.

### Limits for call and result patches

Patches are trusted operator code. They run in order, each on the previous one's output, with at most `32` patches of each kind, `4096` UTF-8 bytes per expression, and `8 MiB` / depth `128` per stage. There is no time limit: the call timeout and cancellation can't interrupt a running patch, so one that never finishes ties up a server thread until you restart the server. The builtins that `--spec-patch` [disables](#ordered-jaq-source-patches---spec-patch), global variables such as `$ENV`, and `import`/`include` are unavailable here too. An expression that doesn't compile stops startup, including `--list-tools`.

The argument and download limits [below](#inline-limits-and---host-payload-limit) apply before patches, so a patch can't rescue arguments or a response that are already too large.

**Don't put secrets in patches.** Patch text is part of the server's command line, so it shows up in process listings, and `harnx-worker --diagnose --session-scope __local__` prints the whole command of a server that didn't register. An API can also echo a value that a call patch added, and the server redacts only credentials it was configured with, not text from a patch. Use the [authentication options](#transport-oauth-and-destination-policy) instead, and prefer `HARNX_OPENAPI_BEARER_TOKEN` or `--oauth-client-secret-file`, which keep the secret off the command line.

### Using raw tools in script wrappers

Native callers receive the four-field JSON object directly, and MCP adapters project it as a JSON text block plus `structuredContent` on Harnx-capable paths. Inside Harnx script environments, keep raw OpenAPI tools out of agent `use_tools` and allowlist only the operations you need in `script_tools`:

- **BashKit (`bash` tool or `bash:` script tool)**: `2xx`/`3xx` prints the four-field JSON object to `stdout` and exits `0` (parse with `jq`). Recoverable errors exit `1` and write the error payload/message to `stderr`, halting `set -e` scripts unless handled with `if`, `||`, or `set +e`.
- **Monty Python (`python:` script tool or `bash` tool Python)**: `tools.<server>_<op>(...)` returns the four-field `dict` directly on `2xx`/`3xx`, and raises `RuntimeError` on recoverable errors (`try ... except RuntimeError:`) rather than returning `{"error": ...}`.

```yaml
script_tools:
  - name: jira_get_issue_bash
    description: Fetch a Jira issue summary via BashKit.
    parameters:
      type: object
      properties:
        key: { type: string }
      required: [key]
      additionalProperties: false
    tools: [jira_getIssue]
    bash: |
      key=$(tool_input | jq -r .key)
      if ! out=$(jira_getIssue --json "$(jq -cn --arg k "$key" '{path:{issueIdOrKey:$k}}')" 2>/tmp/err); then
        cat /tmp/err >&2
        exit 1
      fi
      printf '%s\n' "$out" | jq '{status, summary: .body.fields.summary}'

  - name: jira_get_issue_py
    description: Fetch a Jira issue summary via Monty Python.
    parameters:
      type: object
      properties:
        key: { type: string }
      required: [key]
      additionalProperties: false
    tools: [jira_getIssue]
    python: |
      key = tool_input()["key"]
      try:
          res = tools.jira_getIssue(path={"issueIdOrKey": key})
          print(res["status"], res["body"]["fields"]["summary"])
      except RuntimeError as err:
          print("call failed:", err)
```

*(Runnable, secret-free examples ship under [`example_config/jira-openapi/`](../../example_config/jira-openapi): a managed `tool_servers/jira.yaml` for the pinned Jira Cloud catalog, a BashKit and a Monty Python wrapper under `script_tools/`, an agent that selects only the wrappers, and a README with install steps.)*

### Inline limits and `--host-payload-limit`

Defaults are sized for a stock `1 MiB` NATS broker (allowing `16 KiB` for invocation/journal metadata) and the default `128 KiB` MCP result cap:

| Limit | Default | Notes |
|---|---|---|
| Serialized tool arguments | `384 KiB` | Checked before HTTP dispatch, and again after any call patches; depth `64`, max `32,768` JSON values |
| Encoded HTTP request body | `256 KiB` | Applies after JSON/form/multipart/base64 encoding |
| HTTP headers | `16 KiB`, `96` headers | Applies to request and response headers |
| Request target | `16 KiB` | URL path and query bytes |
| Inline reply ceiling | `120 KiB` | Accounts for compact + pretty JSON, `content` text + `structuredContent` duplication, and JSON escaping. Larger successful results become previews (see [Oversized results](#oversized-results)) |
| Raw `text/*` response download | `60 KiB` | `reply_limit / 2`, capped at `256 KiB` |
| Raw binary response download | `45 KiB` | `reply_limit / 8 * 3`, capped at `256 KiB` (base64 expands 3:4 across two copies) |
| Raw JSON response download | `256 KiB` | Larger bodies fail with `limit_exceeded`; a downloaded result over the reply ceiling becomes a preview |
| Timeouts | `30s` HTTP, `60s` dispatch | `10s` connect timeout; advertised `timeout_secs` is `65s` |

Because serialized bytes include JSON escaping, base64 expansion, and MCP text + `structuredContent` duplication, a request can hit `limit_exceeded` before reaching the `256 KiB` raw body ceiling. Response bodies over their download limit still fail with `limit_exceeded`; nothing is truncated on the way in. Pass `--host-payload-limit <BYTES>` (or `DispatchLimits::with_host_payload_limit` in Rust) to tighten request and reply budgets for brokers or journal caps below `1 MiB`.

### Oversized results

A successful response that downloads within its limit but whose result is too large to return inline no longer fails. The server checks every shape a caller can receive (pretty JSON text, and compact text plus `structuredContent` for structured MCP callers); if any is over the tool's cap, every caller gets a text-only preview instead, with no `structuredContent`. Results that fit every shape are returned unchanged.

The preview is a structural outline of the result (or a head/tail excerpt) with a notice. When the server is hosted over NATS and the call has a trusted invoking session, the full result is kept as a session attachment and the notice links it as a `cid:media:` URL. The stored original is the pretty-printed JSON of the sanitized result envelope (`status`, `headers`, `body_encoding`, `body`) after any [result patches](#result-patches---tool-result-patch), the same text a caller without structured results would have seen; read parts of it back with `attachment_read` (`view=outline`, `select=/body/...`, `grep`). Over MCP stdio or HTTP, or without a session, the preview says the original was not retained. Either way the call succeeds and runs the API request once.

| Flag | Meaning |
|---|---|
| `--max-result-bytes <BYTES>` | Cap per result, at least `1024`. Defaults to the reply limit (`120 KiB`, lower with `--host-payload-limit`) and is clamped to it |
| `--result-shape <SHAPE>` | `auto` (default), `json`, `ndjson`, `markdown`, `text` or `raw` |
| `--no-retain-result` | Don't store the full result as an attachment |
| `--no-result-outline` | Head/tail previews instead of structural outlines |
| `--tool-result-policy <GLOB=KEY:VALUE,...>` | Per-tool override; the glob matches operation tool names (as `--list-tools` prints them, without the `<server>_` prefix harnx adds). Keys `max_bytes`, `shape`, `retain`, `outline`. Repeatable; the first match wins; `max_bytes` is clamped like `--max-result-bytes` |

```sh
harnx-openapi-tools --spec jira.json --base-url https://example.atlassian.net \
  --max-result-bytes 65536 \
  --tool-result-policy 'search*=max_bytes:32768' \
  --tool-result-policy 'getAttachment*=shape:raw,retain:false'
```

## Display templates (`x-harnx-call-template`, `x-harnx-result-template`)

Without templates, harnx shows an OpenAPI tool call as its bare name or a raw YAML dump of its arguments. An operation can declare MiniJinja templates that render a one-line summary of the call and of its result instead. They're used wherever harnx renders tool calls: the TUI and CLI, and the AG-UI `tool_summary` event and `TOOL_CALL_RESULT.content` in `harnx-serve`.

```json
"/search.messages": {
  "get": {
    "operationId": "searchMessages",
    "x-harnx-call-template": "Searched Slack for \"{{ args.query.query }}\"",
    "x-harnx-result-template": "{% if result.is_error %}Slack search failed{% else %}{{ result.body.messages.total }} matches (HTTP {{ result.status }}){% endif %}",
    "parameters": [{"name": "query", "in": "query", "required": true, "schema": {"type": "string"}}]
  }
}
```

A call with `{"query": {"query": "deploy"}}` renders as `Searched Slack for "deploy"`. Over native NATS, a successful result whose JSON body has `messages.total: 3` renders as `3 matches (HTTP 200)`; this result template is written for the native shape (MCP results are shaped differently, see the result-template bullet below).

- Both extensions are optional string values on the operation object (path-item-level and document-level defaults aren't supported). They become the tool's `call_template` / `result_template` metadata, so they appear in MCP `_meta`, the NATS registration and `--list-tools --format json`. Operations without either extension publish no `meta`.
- The call template's context is `args`, the tool input in its groups (see [Tool input groups](#tool-input-groups-and-media-encoding)): a query parameter `query` is `args.query.query`, a path parameter is `args.path.<name>`, a header is `args.headers.<name>` using the key shown in the input schema, and a JSON body field is `args.body.<field>`. `raw()` returns the default YAML rendering of the arguments.
- The result template's context is `result`, and its shape depends on how the tool is reached.
  - **Native NATS** (the default): on success `result` is the four-field object `{"status", "headers", "body_encoding", "body"}` (see [Success and error payloads](#success-and-error-payloads)); on a recoverable error it is `{"is_error": true, "error": "<the JSON error payload as a string>"}`. Branch on `result.is_error`.
  - **Through MCP** (`--mcp-stdio` / `--mcp-http`, reached via `harnx-mcp-bridge` or `harnx-mcp-remote`): `result` is the MCP tool result, not the four-field object. On success it is `{"content": [{"type": "text", "text": "<the four-field object as JSON text>"}], "isError": false}`. A harnx caller that asks for a structured result (scripts, `-o json`) also gets the object in `structuredContent`, but the agent loop doesn't ask, so don't rely on it. On a recoverable error it is `{"content": [{"type": "text", "text": "<the JSON error payload>"}], "isError": true}`. Branch on `result.isError` (camelCase); `result.is_error` is always undefined here. Templates can't parse JSON text, so fields like `result.body.messages.total` aren't reachable. Use `result.content[0].text` (for example `| truncate(80)`) instead.
  - Missing fields evaluate as undefined rather than failing, so use `| default(...)`. A template is a single string shared by every transport. To cover both, test for the MCP wrapper: `{% if result.content is defined %}…MCP form…{% else %}…native form…{% endif %}`. `raw()` returns the default rendering of the result.
- The tool name isn't in the context. Write the action into the template ("Searched Slack for …"), not just the arguments.
- Templates are compiled when the catalog is built. A value that isn't a string, or doesn't compile, is dropped for that key only; the operation stays listed, a valid sibling template is kept, and startup logs a warning such as `template: API tool searchMessages (GET /search.messages): dropped x-harnx-call-template because it does not compile as a MiniJinja template; the tool keeps its default display`. The warning never includes the template text. When `--spec-patch` is in use, the warning carries only `template_diagnostic_count`, like the other catalog diagnostics.

To add templates to a spec you don't control, patch them in with [`--spec-patch`](#ordered-jaq-source-patches---spec-patch):

```sh
harnx-openapi-tools --spec ./slack.json --list-tools --format json \
  --spec-patch '.paths["/search.messages"].get["x-harnx-call-template"] = "Searched Slack for \"{{ args.query.query }}\""' \
  --spec-patch '.paths["/search.messages"].get["x-harnx-result-template"] = "{{ result.body.messages.total | default(\"no\") }} matches"'
```

## Transport, OAuth, and destination policy

- **Service-account OAuth (`client_credentials`)**: Configure `--oauth-token-url <URL>`, `--oauth-client-id <ID>`, `--oauth-client-secret-file <FILE>` (file-only, trailing CR/LF stripped, never an env var), and repeatable `--oauth-scope <SCOPE>`. Tokens stay in memory only, `refresh_token` is ignored, and concurrent callers share single-flight acquisition and `60s` pre-expiry renewal (`expires_in: 0` renews on the next request; missing `expires_in` refreshes on `401`). OAuth conflicts with `--bearer-token`, `HARNX_OPENAPI_BEARER_TOKEN`, and fixed `Authorization` headers.
- **401 and retry policy**: An explicit HTTP `401` rejects only the token generation actually sent. Read-only `GET`, `HEAD`, and `OPTIONS` requests refresh and replay at most once (carrying the same prepared headers, including any configured identity headers, with the renewed bearer token); mutations (`POST`, `PUT`, `PATCH`, `DELETE`) never replay on `401` (the next invocation gets a fresh token). `403`, `5xx`, and network failures never replay, and HTTP client retries and connection reuse across requests are disabled. Identity headers are attached only to API operation requests, not to OAuth token acquisition or renewal requests.
- **TLS isolation**: `--tls-ca <FILE>` trusts an extra CA across API, token, and remote spec fetches. `--tls-cert <FILE>` and `--tls-key <FILE>` (configured together) send client mTLS identity only to `--base-url` and `--oauth-token-url`, never automatically to `--spec-url`. Use `--spec-tls-cert <FILE>` and `--spec-tls-key <FILE>` together to send a client identity only to the configured spec URL. Point both pairs at the same files to reuse an identity, or choose separate files when the spec and API use different identities. Remote listing also uses the spec identity; local specs read no TLS files. Redirects are never followed.
- **Destination opt-in and `--insecure`**: All endpoints (`--base-url`, `--oauth-token-url`, `--spec-url`) require `https://` by default (except explicitly permitted loopback) and reject embedded `user:pass@` credentials and fragments. `--allow-destination <HOST[:PORT]>` (repeatable) opts into private or loopback hosts; `--insecure` permits plain `http://` outside loopback and **never** disables TLS certificate verification. DNS answers are re-checked at connect time against rebinding, and cloud metadata hosts and special-purpose IP ranges remain blocked even when `--allow-destination` is set.

For a schema served by an mTLS-protected API, explicitly reuse the same identity:

```sh
harnx-openapi-tools \
  --spec-url https://api.example.com/openapi.json \
  --base-url https://api.example.com \
  --spec-tls-cert /etc/harnx/client-cert.pem \
  --spec-tls-key /etc/harnx/client-key.pem \
  --tls-cert /etc/harnx/client-cert.pem \
  --tls-key /etc/harnx/client-key.pem \
  --tls-ca /etc/harnx/ca.pem
```

Omit the spec identity flags when the schema is public, even if API operations require mTLS. Library callers can opt in with `SpecFetchPolicy::with_identity(cert, key)`.

## Trust model

- **Operator-trusted specifications**: Specifications come only from static operator configuration (a local `--spec` file or an operator-set `--spec-url`), never from model input, so they are treated as trusted configuration. When using `--spec-url`, that trust extends to the host serving the specification.
- **Startup materialization budget**: Normalization applies a fixed, non-configurable budget of `256 MiB` of estimated cloned data (`DEFAULT_MATERIALIZATION_BYTE_BUDGET`) and `10,000,000` JSON values (`DEFAULT_MATERIALIZATION_VALUE_BUDGET`). This is a best-effort guard against accidental blowup, not a security boundary. Specs with pathological content (such as extremely long media-type names or large multipart `$defs` projections) can still allocate more memory at startup. Operators who need a hard memory bound should enforce external limits (`cgroups`, `ulimit`, or container memory limits).
- **Downstream schema inlining**: After registration, the shared core inliner (`RefInliner` in `harnx-core/src/json_schema.rs`) expands every local `$ref`/`$defs` use per reference with no expansion cap, at worker discovery time and for MCP strict-mode conversion. A spec with a deep acyclic definition DAG that fits every upstream budget can still expand excessively there; bounding that expansion is tracked follow-up R9a.
- **Raw result journaling**: In NATS mode, OpenAPI responses (after `SecretRedactor` scrubbing and any `--tool-result-patch`) are written to the invocation journal before any `script_tools` wrapper projects or filters fields, so wrapper filtering does not remove unprojected response fields from NATS journals or transcripts. To keep response fields out of new journal records, drop them with a [result patch](#result-patches---tool-result-patch). Call arguments and older records are unaffected.
- **Unauthenticated `--mcp-http` listener**: `--mcp-http` serves `/mcp` without inbound authentication and defaults to binding `0.0.0.0:3011` in the shared runner. Pass `--host 127.0.0.1` to restrict it to loopback, or place it behind an authenticating proxy before exposing it on a network; a proxy only protects the endpoint if clients cannot reach the backend port directly.
