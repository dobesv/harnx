# Access control

[Documentation](../README.md) · [Configuration Guide](../configuration-guide.md)

Authorize agents, sessions, attachments, and plans.

## Access Control (`access.yaml`)

`harnx-serve` and `harnx-a2a-server` support optional, identity-based access control rules defined in `access.yaml`. `harnx-slack-gateway` uses the same rules but doesn't start without them, unless it is told to let everyone in (see [Who may use which agent](../slack-gateway.md#who-may-use-which-agent)).

When access rules are enabled, incoming requests are matched against the rules by caller identity. The servers decide which agents the caller can see, which sessions they can create or access, and which attachments they can retrieve or supply to a prompt. When no rules file is configured, access control is disabled and servers remain open as before.

### File Location and Options

**Restart required**: Access rules are compiled once at server startup. Modifying, adding, or removing rules requires a server restart; there is no hot-reload. To revoke access immediately, remove the rules file or update its contents and restart both `harnx-serve` and `harnx-a2a-server`.

- **Default location**: `<user-config-dir>/harnx/access.yaml`. If this file exists, access control is enabled automatically. If it does not exist, access control remains disabled.
- **Explicit path**: Pass `--access-rules <PATH>` on the CLI or set the `HARNX_ACCESS_RULES` environment variable. When an explicit path is provided, the file must exist; startup fails if the file is missing or invalid.
- **Identity source requirement**: When access rules are enabled, servers require a trusted identity source (`serve_user_id_sources` or `--user-id-source` in `harnx-serve`, `--user-id-header` in `harnx-a2a-server`). If rules are enabled without configured identity sources, startup fails immediately.

### Rule Format

An `access.yaml` file defines a list of rules under the `rules` key:

```yaml
rules:
  - agents:
      - sisyphus
      - daedalus
      - "coding/*"
    scopes:
      - prompt
    users:
      - "alice@example.com"
      - "bob@example.com"
```

Each rule contains:
- **`agents`** *(required list of strings)*: Globs matching agent references.
- **`scopes`** *(optional list of strings)*: Granted permissions. Allowed values are `prompt` and `admin`. If omitted, defaults to `[prompt]`. An empty list (`scopes: []`) is a configuration error.
- **`users`** *(optional list of strings)*: Globs matching caller user identity strings. Omitted or empty matches nothing.
- **`groups`** *(optional list of strings)*: Globs matching caller group memberships. Omitted or empty matches nothing.
- **`roles`** *(optional list of strings)*: Globs matching caller role memberships. Omitted or empty matches nothing.

At least one selector category (`users`, `groups`, or `roles`) must be non-empty. Unknown YAML fields are rejected (`deny_unknown_fields`).

#### Group and Role Memberships

In addition to user identity, callers can supply group and role memberships via trusted HTTP headers configured on the server:
- `harnx-serve`: `serve_group_headers` / `serve_role_headers` in `config.yaml`, environment variables `HARNX_SERVE_GROUP_HEADERS` / `HARNX_SERVE_ROLE_HEADERS` (comma-separated header specs), or repeatable `--group-header <NAME>` / `--role-header <NAME>` CLI flags. Non-empty CLI flags replace config and environment settings.
- `harnx-a2a-server`: repeatable `--group-header <NAME>` and `--role-header <NAME>` CLI flags.

Header and membership rules:
- **No defaults**: No trusted group or role headers are enabled by default. Unconfigured membership headers sent by clients are ignored.
- **Shared header specs**: `header:NAME` or bare `NAME` keeps each whole trimmed field as one opaque membership without splitting or unquoting. `header-csv:NAME` enables quoted comma lists. Prefixes are case-insensitive; non-header kinds such as `cookie:`, `forge-fit`, and `bearer-claim:` fail startup.
- **List parsing (`header-csv:` only)**: All configured membership headers contribute values. Repeated fields of each name are comma-joined before parsing. Commas outside double quotes separate items, except backslash-escaped commas (`\,`), which stay literal. Unquoted items are trimmed, empty items (including `""`) are dropped, and order and duplicates are preserved.
- **Quoted items**: Double-quote an entire item to include commas. Inside quotes, `\"` becomes `"` and `\\` becomes `\`; other escapes stay literal, so RFC 4514 `\,` survives. Whitespace inside quotes is preserved. After a closing quote, only whitespace and a comma or the end of the list are allowed.
- **Fail closed on malformed values**: Invalid header bytes or malformed `header-csv:` lists (unterminated quotes or junk after a closing quote) reject the request immediately with HTTP 401 Unauthorized (JSON-RPC `-32000` for A2A) without echoing header contents.
- **Distinct namespaces**: Users, groups, and roles occupy completely distinct namespaces. The same string value in different namespaces never matches across categories.
- **OR within rules, union across rules**: A rule matches when its `agents` pattern matches AND at least one selector category (`users`, `groups`, or `roles`) matches the caller's request. Scopes are unioned across all matching rules.
- **Request-local authorization**: Groups and roles are evaluated fresh per request for access control, and live authorization never relies on persisted memberships. Revoking or changing a membership takes effect on the caller's next HTTP request. For agent customization, the caller's resolved principals at session creation are snapshotted into the read-only `user_principals` session property (`__user__` in templates, `$user` in agent `patches`); access rules never consult that snapshot for authorization.
- **User ownership unchanged**: Groups and roles grant access scopes, but they never satisfy session ownership. Sessions are owned solely by immutable user IDs. Callers with `prompt` scope can only access sessions where `user_id == caller.user_id`. Callers with `admin` scope (granted by any user, group, or role rule) can access sessions across all users.
- **User identity required**: Memberships do not satisfy required caller authentication. When access rules are enabled, protected routes still require a valid user identity.
- **Reverse proxy trust**: Upstream proxies must authenticate callers and replace or strip all configured user, group, and role headers before forwarding requests.

To send two DN-format group IDs plus a plain group, configure `serve_group_headers: ["header-csv:X-Groups"]` or `--group-header header-csv:X-Groups`, then send:

```http
X-Groups: "CN=admins,OU=eng,O=Acme", "CN=ops,O=Acme", plain-group
```

The resulting group IDs are `CN=admins,OU=eng,O=Acme`, `CN=ops,O=Acme`, and `plain-group`. A `groups: ['CN=admins,OU=*,O=Acme']` access-rule selector matches the first full group ID. An unquoted `CN=Smith\, Alice` is also one item, with the backslash preserved. This quoting syntax applies to `header-csv:` for both user IDs and memberships, not opaque `header:` values or configured `users.yaml` memberships.

#### Reusable Groups with YAML Anchors

Standard YAML anchors (`&name`) and aliases (`*name`) allow defining reusable user lists and agent groups within the `rules` list:

```yaml
rules:
  - agents: &core_agents
      - sisyphus
      - daedalus
    scopes:
      - prompt
    users: &engineers
      - "alice@example.com"
      - "bob@example.com"

  - agents: *core_agents
    scopes:
      - admin
    users:
      - "lead@example.com"
```

### Glob Matching Semantics

- **Case-sensitive**: Both `agents` and `users` patterns are case-sensitive.
- **Whole string**: Patterns match the entire identity or agent string, not substrings.
- **Wildcard spans commas**: The `*` wildcard matches any sequence of characters, including commas (`,`) and slashes (`/`).
- **Quoting DN strings**: When matching LDAP/X.500 Distinguished Names containing commas, wrap the pattern in quotes:
  ```yaml
  users:
    - "CN=*,OU=engineering,O=mycorp"
    - "CN=alice,OU=dev,O=mycorp"
  ```

  For Atlassian Forge Invocation Tokens (`forge-fit` identity source in `harnx-a2a-server`):
  ```yaml
  users:
    # Match any authenticated user from a specific Jira/Confluence cloud instance:
    - "CN=*,OU=d0d52620-3203-4cfa-8db5-f2587155f0dd,O=atlassian.com"

    # Match both user calls and automated/no-user calls from that instance:
    - "*OU=d0d52620-3203-4cfa-8db5-f2587155f0dd,O=atlassian.com"
  ```
  Because `*` spans commas, `*OU=...` matches both user identities (`CN=<principal>,OU=<cloudId>,O=atlassian.com`) and org-only automation identities (`OU=<cloudId>,O=atlassian.com`). See [Finding Cloud ID and Account ID in the A2A Server README](../../crates/harnx-a2a-server/docs/identity.md#finding-cloud-id-and-account-id) for how to locate these IDs.

### Agent References

- **`harnx-serve`**: Evaluated against the client display reference:
  - Bare name (`sisyphus`) for agents on the default cluster.
  - Suffix form (`sisyphus@shared`) for agents on remote clusters.
- **`harnx-a2a-server`**: Evaluated against the internal agent reference (`Export::agent_ref()`, e.g. `coder` or `coder@cluster`), **never** against public export aliases (such as `alias=coder`). This ensures a single `access.yaml` file functions consistently across both servers.
- **`harnx-slack-gateway`**: Evaluated against the bare name (`coder`), because a gateway serves one cluster only. A rule for `coder@shared` never matches there, and a rule for `coder` opens the agent of that name on the gateway's cluster.

### Scopes and Permissions

Caller scopes on an agent are the union of all matching rules. A request matching no rules receives no scopes.

| Scope | Granted Permissions |
|---|---|
| `prompt` | View the agent; create new sessions; list, read, prompt, and manage sessions owned by the caller (`user_id == caller`). |
| `admin` | View the agent; list, read, prompt, update metadata, compact, and cancel sessions owned by any user, as well as legacy sessions without an owner. Does **not** grant permission to create new sessions. |

Holding either `prompt` or `admin` makes the agent visible in agent listings and detail routes. Creating a new session or context always requires `prompt` scope. Callers with only `admin` scope cannot create sessions.

### HTTP and JSON-RPC Status Responses

When access rules are enabled:

- **Missing caller identity**: HTTP `401 Unauthorized` (JSON error payload `{ "error": { "message": "missing user identity", ... } }` in `harnx-serve`, or JSON-RPC code `-32000` in A2A).
- **Hidden agent**: An agent on which the caller holds no scopes returns HTTP `404 Not Found` (or JSON-RPC `-32001` `task not found` in A2A). The response is identical to an unknown agent, preventing enumeration. In `harnx-serve`, both hidden and unknown agents answer with the same HTTP error body, which carries `"code": "agent_not_found"` as a stable machine-readable discriminator; other errors, including other 404s, have no `code`, and JSON-RPC responses keep their numeric codes.
- **Foreign or forbidden session**: Accessing a session owned by another user without `admin` scope returns HTTP `404 Not Found` (or JSON-RPC `-32001`).
- **Session creation without `prompt`**: Attempting to create a session with only `admin` scope returns HTTP `403 Forbidden` (`session creation requires prompt scope`) in `harnx-serve`, or JSON-RPC code `-32010` in `harnx-a2a-server`.
- **Client-chosen session IDs in harnx-serve**: Callers with `prompt` scope can create a session with a client-chosen ID by sending a first prompt to `POST /v1/agents/{agent}/sessions/{session}`, or reserve a server-generated short ID via `POST /v1/agents/{agent}/sessions`:
  - **Qualifying first prompts**: For JSON-RPC (`Content-Type: application/json`), a `session/prompt` request with nonblank `text` or non-empty `attachment_refs`, and no `resume` entries (attachment-only prompts still require a `text` field, which may be `""`). Attachment refs are validated before reservation (denials, malformed refs, or `>32` `cid:media` refs return the guard's HTTP `404 Not Found`; preflight broker outages return HTTP `503`, leaving the ID unclaimed). On unseen IDs, broker outages during metadata reservation also return HTTP `503` with the guard's JSON error body, not JSON-RPC `-32003` (including post-connect KV write timeouts, broken pipes, or no responders), without admitting the prompt, though a reservation outage after canonical KV creation committed can leave the ID claimed by the caller so a same-caller retry resolves as owned. For SSE (`Accept: text/event-stream`), a valid AG-UI run input with no `resume` decisions whose last supported message (after dropping unknown roles) is a nonblank `user` message.
  - **Scope enforcement**: Callers without `prompt` scope (such as `admin`-only callers) receive HTTP `403 Forbidden` (`session creation requires prompt scope`) on a qualifying creating prompt to an unseen ID, with nothing created.
  - **Non-creating requests return 404**: Any other request on an unseen ID — non-prompt JSON-RPC methods, blank or `resume`-bearing prompts, promptless or `resume`-bearing SSE runs, malformed bodies, non-`POST` methods, and deeper subroutes — returns HTTP `404 Not Found` for refused requests, like a session the caller cannot access. For `POST /v1/agents/{agent}/sessions/{session}` (with a claimable ID and no deeper segments), both unseen and foreign-owned IDs reject a declared `Content-Length` over 20 MiB immediately with the guard's `404` before reading any body bytes, and otherwise run the same bounded body read (20 MiB cap, 30-second deadline) before deciding; bodies over the cap or unfinished at the deadline return HTTP `404` either way (never `413`). Any ingress or reverse proxy in front of `harnx-serve` must allow request bodies of at least 20 MiB and at least a 30-second upload time for claim-candidate `POST` requests. For refused `404` outcomes, status, body, and application headers are identical across unseen and foreign IDs; this parity doesn't cover every partial-outage outcome. Processing time can differ slightly for `prompt`-scope callers because only the unseen-ID path parses the buffered body and checks `cid:media` refs (an accepted limitation since `prompt`-scope callers already learn existence from create versus `404`).
  - **Session ID format**: `{session}` must be a safe path segment (non-empty, no `/`, `\`, `.`, or `..`) with no leading or trailing whitespace and satisfy the runtime's `SessionRef` format (`[A-Za-z0-9_-]+`, at least 6 characters, matching attachment uploads); refused IDs (such as `demo`, `pr.12`, or whitespace-padded IDs) receive the opaque guard HTTP `404` without claiming or falling back to a generated ID.
  - **ID reuse after deletion**: Session deletion purges canonical metadata (`sessions/<owner>/meta`) last. A partially deleted session stays with its old owner until deletion is re-run (`harnx delete session` or a later retention GC pass), and retrying deletion rewrites the invocation journal's 1-hour tombstone, which refuses journaled tool calls on the reused ID for another hour without delaying the claim itself. Once fully deleted, anyone with `prompt` scope can reuse the ID. See the [`harnx-serve` README](../../crates/harnx-serve/docs/identity.md#behavior-under-rules) for upgrade ordering and deletion limitations.

### CID Attachments and Plans (`/v1/cid/*`)

Attachments and plans addressed by canonical `cid:` URLs embed an owning session reference. When access rules are enabled:
- The server checks the caller's session permissions before resolving the blob or updating activity timestamps.
- Unauthorized callers receive HTTP `404 Not Found` (with no ETag leaked).
- Temp or inline sessions without a named agent (`SessionRef.agent == None`) return `404`.
- **Prompt attachment refs**: On existing, accessible sessions, a `cid:media:` ref supplied to the JSON-RPC `session/prompt` control plane is authorized the same way, against the session that uploaded it (matching owner, alias expansion, or admin scope on that agent, normalized for the destination cluster), before the prompt is admitted. At most 32 `cid:media` refs are accepted per prompt; a longer list is rejected with `-32602` (HTTP 400) before any broker work. An unauthorized, unattributed, or undecodable source returns the generic JSON-RPC error `-32005` (`attachment not found`) for the whole ref list, with no session log append or turn activation; only confirmed broker outage during the check returns `-32003` (HTTP 503), logged server-side at `warn`. Prompts without `cid:media` refs do no extra broker work. Same-session refs, a caller's own cross-session refs, and admin callers work; without access rules a ref is a bearer capability. For creating prompts on unseen IDs, pre-reservation attachment validation maps unauthorized, malformed, and `>32` `cid:media` refs to the guard's HTTP `404 Not Found` (and broker outage to HTTP `503`).
- **Cache policy**: Responses emit `Cache-Control: private, no-store`.
- **Cache purge recommendation**: Enabling access rules does not invalidate entries previously cached by shared reverse proxies or CDNs. When turning on access rules in an existing deployment, purge shared HTTP caches for `/v1/cid/*`.

### Routes Left Open

Access rules protect `/v1/agents` and `/v1/cid/*` routes. Other endpoints remain open:
- Health and readiness endpoints (`/healthz`, `/readyz`).
- Model listings and utility endpoints (`/v1/models`, `/v1/embeddings`, `/v1/rerank`).
- Static Web UI assets and the browser SPA shell.
- Preflight CORS requests (`OPTIONS`).

### Not Yet Supported

- **`harnx-mcp-server`**: Access rules apply only to `harnx-serve`, `harnx-a2a-server` and `harnx-slack-gateway`.
- **ALB JWT payload decoding**: Decoding signed `x-amzn-oidc-data` JWT headers into user DNs is still not implemented; use the raw identity header `x-amzn-oidc-identity`. (`harnx-a2a-server` supports decoding and verification for `Authorization: Bearer` token sources like `forge-fit` and `bearer-claim:CLAIM`, but not `x-amzn-oidc-data` headers.)
