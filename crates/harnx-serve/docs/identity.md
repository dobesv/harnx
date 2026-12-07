# HTTP identity and access control

[Documentation](../../../docs/README.md) · [harnx-serve](../README.md)

Resolve trusted request identity and enforce session access rules.

## Request Identity

`harnx-serve` can associate incoming requests with an opaque user identity string, storing it in canonical session metadata (`user_id`).

### Configuration

Identity sources can be configured via `serve_user_id_sources` in `config.yaml`, the `HARNX_SERVE_USER_ID_SOURCES` environment variable, or repeated `--user-id-source` CLI flags. CLI flags replace configuration file sources when supplied.

Each source is an ordered entry:
- `header:NAME` — reads one opaque, trimmed value from HTTP request header `NAME` (case-insensitive header name); no comma splitting or unquoting.
- `header-csv:NAME` — parses a quoted comma-separated list and selects its first item (legacy first-item identity behavior). An empty first item or malformed list fails closed. See [Group and Role Memberships](#group-and-role-memberships) for quoting syntax; the parser is shared.
- `cookie:NAME` — reads cookie `NAME` from `Cookie` request headers (case-sensitive cookie name).
- `NAME` (bare name) — alias for `header:NAME`.

Sources are evaluated in declaration order. The first present source wins:
- If the first matching source contains a valid, non-empty value, that value becomes the request's user identity.
- **Fail closed**: If the first matching source is present but empty or malformed, `harnx-serve` immediately rejects the request with HTTP `401 Unauthorized`. It does not fall back to subsequent sources.
- If no configured source is present on the request, session creation falls back to cluster or global defaults.

### Common Proxy Configurations

#### oauth2-proxy
`oauth2-proxy` authenticates requests and passes identity in headers such as `X-Forwarded-Email` or `X-Forwarded-User`. While it sets a session cookie (`_oauth2_proxy`), the cookie value is encrypted and cannot be parsed directly by `harnx-serve`. Use the forwarded headers:

```bash
harnx-serve \
  --user-id-source "header:X-Forwarded-Email" \
  --user-id-source "header:X-Forwarded-User"
```

#### AWS Application Load Balancer (ALB) OIDC
AWS ALB authenticates callers via OIDC and injects `x-amzn-oidc-identity` (the user's identity/subject claim) and `x-amzn-oidc-data` (a signed JWT payload). Use the raw identity header `x-amzn-oidc-identity`, since `x-amzn-oidc-data` is an unparsed JWT:

```bash
harnx-serve \
  --user-id-source "header:x-amzn-oidc-identity"
```

#### AWS Application Load Balancer (ALB) mTLS

For ALB mTLS verify mode, use the client certificate subject header:

```bash
harnx-serve \
  --user-id-source "header:X-Amzn-Mtls-Clientcert-Subject"
```

`header:` and bare-name identity sources use the whole trimmed value of the first header field. Commas and backslashes remain intact: `X-Amzn-Mtls-Clientcert-Subject: CN=alice,OU=eng,O=Acme Corp` resolves to `CN=alice,OU=eng,O=Acme Corp`. Escaped commas, such as `CN=Smith\, Alice,OU=eng`, are preserved without DN parsing or unescaping. `header-csv:` explicitly selects the first list item instead. Both modes inspect only the first repeated field for user IDs; group/role headers collect all repeated fields.

### Security Warning

`harnx-serve` does not authenticate identity headers or cookies; it treats resolved values as opaque strings. The upstream proxy must authenticate callers and **replace, not append to**, client-supplied identity headers. Appending a trusted field leaves an untrusted first field in control; comma-joining values changes the identity rather than selecting the trusted value. Cookie sources must also contain only proxy-trusted identity values.

`user_id` is visible in session listings to callers permitted to view those sessions. When access rules are disabled, there is no per-user listing authorization. Use a non-secret account identifier, not access tokens, signed JWTs, or secret-bearing session cookies such as `_oauth2_proxy`. Values are stored as-is, not decrypted or verified; they remain in session metadata until the session is removed.

### Precedence and Immutability

When a session is first created:
1. Request identity (resolved from configured sources) takes highest precedence.
2. If absent, the destination cluster's configured `user_id` in `nats_servers/<cluster>.yaml` applies.
3. If absent, the global `user_id` from `config.yaml` or `HARNX_USER_ID` applies.
4. Nonblank explicit initializer properties (such as the A2A server's resolved user) and inherited identities take precedence over cluster and global defaults. Sub-agents and handoff-created sessions inherit the source session's `user_id`, unless its inheritance flag is disabled. If there is no inheritable nonblank identity, the destination defaults apply. Handoffs don't copy execution-context properties such as the source branch.

Blank explicit or inherited identity strings count as absent. Invalid request identity values still fail closed; they don't trigger default fallback.

Session user identity is stored once when the session metadata is created. It is immutable and never overwritten by subsequent prompts, handoffs into an existing session, or reconnecting callers. Concurrent creators use the identity of the first successful metadata creation. Promptless subscriptions and control commands don't create metadata; cancelling a never-prompted attached session is an idle no-op, and compacting it returns session not found.

### Group and Role Memberships

In addition to user identity, `harnx-serve` can extract group and role memberships from trusted HTTP request headers for use in access rules:
- Configured via `serve_group_headers` and `serve_role_headers` in `config.yaml`, the `HARNX_SERVE_GROUP_HEADERS` and `HARNX_SERVE_ROLE_HEADERS` environment variables (comma-separated header specs), or repeated `--group-header` and `--role-header` CLI flags. Non-empty CLI flags replace configuration file and environment settings.
- **Shared header specs**: `header:NAME` or bare `NAME` keeps each whole trimmed field as one opaque membership, without splitting commas or unquoting. `header-csv:NAME` enables quoted comma lists. Prefixes are case-insensitive. Unsupported source kinds (`cookie:`, `forge-fit`, `bearer-claim:`) and invalid names fail startup. By default, no membership headers are trusted.
- **List parsing (`header-csv:` only)**: All configured headers contribute values. Repeated fields of each name are comma-joined before parsing. Commas outside double quotes separate items, except backslash-escaped commas (`\,`), which stay literal. Unquoted items are trimmed; empty items (including `""`) are dropped. Order and duplicates are preserved.
- **Quoted items**: Double-quote an entire item to include DN commas. Inside quotes, `\"` becomes `"` and `\\` becomes `\`; other escapes stay literal, so RFC 4514 `\,` is preserved. Whitespace inside quotes is part of the value. After a closing quote, only whitespace and a comma or the end of the list are allowed.
- **Fail closed**: Invalid header bytes or malformed `header-csv:` lists (unterminated quotes or junk after a closing quote) reject the request with HTTP `401 Unauthorized` without echoing header contents.
- **Request-local authorization**: Memberships are evaluated on each request for access control and are not used for authorization persistence. Membership changes or revocations take effect on the next HTTP request. For prompt and tool tailoring, a snapshot of resolved caller principals (`user_id`, expanded `users`, `groups`, `roles`) is captured at session creation into the read-only `user_principals` session property (`__user__` in templates, `$user` in agent `patches`); access control never consults this snapshot. See [Customizing Agents by Caller](../../../docs/configuration/layout.md#customizing-agents-by-caller-patches-and-__user__) and the [Agent Guide](../../../docs/agents/patches.md#agent-patches-patches).
- **User ownership**: Groups and roles do not satisfy required user identification, do not act as user aliases, and never satisfy session ownership. Sessions are owned solely by immutable user IDs. Admin scope granted by group or role rules retains administrative access across all sessions.

**Migration:** Bare group/role names used to split comma lists. Change `X-Groups` to `header-csv:X-Groups` (and similarly for roles) wherever a proxy sends multiple memberships in one field. Use `header:X-Groups` for a single DN group with commas.

For example, configure `serve_group_headers: ["header-csv:X-Groups"]` or pass `--group-header header-csv:X-Groups`; this header supplies two DN groups and one plain group:

```http
X-Groups: "CN=admins,OU=eng,O=Acme", "CN=ops,O=Acme", plain-group
```

The group values are `CN=admins,OU=eng,O=Acme`, `CN=ops,O=Acme`, and `plain-group`. Access-rule `groups:` globs match each full value. The same list syntax applies to `header-csv:` user-id sources, which select only the first item; `header:` and bare names never unquote or split commas.

### User Aliases (`users.yaml`)

`harnx-serve` supports optional user alias configuration via `users.yaml` in the configuration directory (`~/.config/harnx/users.yaml`). See the [User Aliases section in the Configuration Guide](../../../docs/configuration/identity.md#user-aliases-usersyaml) for schema, matching semantics, and examples.

- **Startup loading**: Loaded once at startup via `config_paths::local_path("users.yaml")`. Missing `users.yaml` preserves default singleton identity behavior. An invalid present file fails startup immediately with path context. Modifying the file requires a server restart; there is no live reload.
- **Caller authorization expansion**: An authenticated caller's identity expands into the first matching entry's `identities` list for agent access checks and session visibility under access rules. Overlapping entries do not merge (no transitive union).
- **Configured groups and roles**: Entries can declare optional `groups` and `roles`. When a caller matches an entry, its configured memberships are merged into the request memberships (appended after header values and deduped) for matching against `access.yaml` rules. Configured values apply even when no membership headers are configured.
- **Session ownership preserved**: Session creation (via `POST /v1/agents/{agent}/sessions` or a first prompt to `/v1/agents/{agent}/sessions/{session}`) stores the incoming caller's raw `user_id` in session metadata, never an alias entry name or other group identities. Configured groups and roles never grant session ownership. (For prompt and tool tailoring, resolved caller principals are snapshotted into the read-only `user_principals` property, but access control never uses that snapshot to grant ownership). Stored session owners are never expanded.
- **Behavior without access rules**: When `access.yaml` is absent, `harnx-serve` operates without access restrictions; `users.yaml` alone does not restrict endpoints or session access.
- **Security notice**: Because alias mappings expand caller permissions, `users.yaml` should be modified only by trusted operators.



## Access Control (`access.yaml`)

`harnx-serve` supports optional identity-based access control rules gating agent visibility, session access, and attachment downloads. See the comprehensive [Access Control section in the Configuration Guide](../../../docs/configuration/access-control.md#access-control-accessyaml) for full syntax and examples.

### Enabling Rules
- Place `access.yaml` in your harnx configuration directory (`~/.config/harnx/access.yaml`), or pass `--access-rules <PATH>` (env `HARNX_ACCESS_RULES`).
- When access rules are enabled, `harnx-serve` **requires** at least one trusted caller identity source via `--user-id-source` or `serve_user_id_sources` in `config.yaml`. Startup fails closed if rules are enabled without configured identity sources.
- When no rules file or flag is provided, access control is disabled and `harnx-serve` operates without authorization checks.

### Behavior Under Rules
- **Authentication**: Unauthenticated requests to `/v1/agents*` and `/v1/cid/*` return HTTP `401 Unauthorized`. Endpoints outside these paths (`/v1/models`, healthz, OPTIONS, and static web assets) remain open.
- **Agent Visibility**: Agents for which the caller has no scopes are hidden from `GET /v1/agents` and return HTTP `404 Not Found` across all sub-routes, identical to an unknown agent. Both answers carry `"code": "agent_not_found"` in the HTTP error body, a stable discriminator clients can match instead of the message text; no other error carries a `code`, and JSON-RPC responses keep their numeric codes.
- **Session Scopes**:
  - `prompt`: Authorizes creating sessions on the agent and accessing sessions owned by the caller.
  - `admin`: Authorizes viewing, operating, compacting, and cancelling sessions owned by any user (and legacy unowned sessions). Does not grant creation permission.
  - Callers holding only `admin` scope receive HTTP `403 Forbidden` (`session creation requires prompt scope`) when attempting to create a session.
- **Client-Chosen Session IDs and First-Prompt Creation**: Callers with `prompt` scope can create a session with a client-chosen ID by sending a first prompt to `POST /v1/agents/{agent}/sessions/{session}`, or reserve a server-generated short ID via `POST /v1/agents/{agent}/sessions`:
  - **Qualifying first prompts**: For JSON-RPC (`Content-Type: application/json`), a `session/prompt` with nonblank `text` or non-empty `attachment_refs` and no `resume` entries (attachment-only prompts still need a `text` field, which may be `""`). Attachment ref checks run before reservation, so unauthorized, malformed, or `>32` `cid:media` refs (guard HTTP `404`) and preflight broker outages (HTTP `503`) leave the ID unclaimed. A broker outage during metadata reservation also returns HTTP `503` (including post-connect KV write timeouts, broken pipes, or no responders) without admitting the prompt, though it can occur after canonical KV creation committed before the ack arrived, leaving the ID claimed by the caller; retrying as the same caller resolves it as owned. For SSE (`Accept: text/event-stream`), a valid AG-UI run input with no `resume` decisions whose last supported message (after dropping unknown roles) is a nonblank `user` message.
  - **Scope check**: Callers without `prompt` scope (such as `admin`-only callers) receive HTTP `403 Forbidden` (`session creation requires prompt scope`) on a qualifying creating prompt to an unseen ID, with nothing created.
  - **Non-creating requests stay hidden**: All other requests on an unseen ID return HTTP `404 Not Found` like an inaccessible session for refused (404) outcomes; this parity doesn't cover every partial-outage outcome. No metadata, session actors, or transcript streams are created. This includes every non-prompt JSON-RPC method (`session/get`, `session/history`, `session/cancel`, `session/compact`, HITL, interaction, and surface-action RPCs), blank or `resume`-bearing `session/prompt` calls, promptless or `resume`-bearing SSE runs, malformed bodies, non-`POST` methods, and deeper subroutes (`/history`, `/events`, `/attachments`, `/metadata`). For `POST /v1/agents/{agent}/sessions/{session}` (with a claimable ID and no deeper segments), both unseen and foreign-owned IDs reject a declared `Content-Length` over 20 MiB immediately with the guard's `404` before reading any body bytes, and otherwise run the same bounded body read (20 MiB cap, 30-second deadline) before deciding; bodies over the cap or unfinished at the deadline return HTTP `404` either way (never `413`). Any ingress or reverse proxy in front of `harnx-serve` must allow request bodies of at least 20 MiB and at least a 30-second upload time for claim-candidate `POST` requests.
  - **Session ID format**: `:session` must be a safe path segment (non-empty, no `/`, `\`, `.`, or `..`) with no leading or trailing whitespace and satisfy the runtime's `SessionRef` format (`[A-Za-z0-9_-]+`, at least 6 characters, matching attachment uploads). Refused IDs — such as `demo`, `pr.12`, or whitespace-only/whitespace-padded IDs — receive the same opaque guard HTTP `404` without claiming or falling back to a generated ID.
  - **Race safety and orphan refusal**: Concurrent first prompts on the same ID race atomically in NATS KV (`SessionMetadataStore::create`). One creator wins and owns the session; competing callers are authorized against the winning record and get HTTP `404` if unauthorized. Creating prompts also return `404` without claiming the ID if a `SESSION_` transcript stream already exists without canonical metadata (orphan), or if the server already has a live session actor for that key with no canonical metadata on leader reread.
  - **Deletion and ID reuse**: Session deletion purges the canonical metadata record (`sessions/<storage_key>/meta`) last. If deletion fails mid-cascade, the canonical record remains with its old owner so other prompt-only callers continue to get `404` until `harnx delete session` is re-run or retention GC collects it on a later pass. If the final purge is skipped because the record revision changed, `harnx delete session` prints `Incomplete deletion of remote session` to stderr and exits `1`. Retrying deletion also rewrites the invocation journal's one-hour tombstone, which refuses journaled tool calls on the reused ID for another hour (it does not block claiming the ID). Once fully deleted, anyone with `prompt` scope can reuse the ID.
  - **Limitations**:
    - For refused `404` outcomes, the final response (status, body, and application headers) is identical between unseen and foreign IDs, and both run the same bounded body read; this parity doesn't cover every partial-outage outcome. Processing time can still differ slightly for callers with `prompt` scope because only the unseen-ID path parses the buffered body and checks `cid:media` refs. This is an accepted limitation because `prompt`-scope callers already learn whether an ID exists from create versus `404`.
    - Deletions that failed before canonical-last ordering may have left media or plans without a canonical metadata record. After upgrading, another user could claim that ID and read those leftovers through `/v1/cid/*`, and a later retry could delete the new claimant's session. Operators should finish retrying any such incomplete deletions with `harnx delete session <session_id> --agent <agent> --cluster <cluster>` before enabling or upgrading to a `harnx-serve` with client-chosen claims.
    - A client still holding an SSE stream on another `harnx-serve` process during an operator delete can still observe live NATS advisory events from a later claimant of the same ID until its next durable cut check detects the changed `created_at` (actors and observers now pin `created_at` and retire on `ObserverIdentityLost`, and guarded `session/get` and AG-UI SSE runs check `AuthorizedIncarnation` and fail closed with `503`, while deferred creates and key-only RPCs like `session/prompt`, `session/cancel`, and `session/compact` do not carry `AuthorizedIncarnation` across handoff).
    - A worker still running at deletion time can write into a later claimant's session.
    - Reusing an ID within an hour of deletion can make journaled tool calls fail because the invocation journal retains a one-hour deletion tombstone, and retrying deletion rewrites that tombstone for another hour.
    - A prompt sent while deletion is already in flight keeps the existing race and may append to a session being torn down.
  - **Upgrade order**: On clusters that use access rules, upgrade every component that deletes sessions (`harnx` CLI, and `harnx-worker` instances running retention or orphan GC) and let any in-flight old cleanup runs finish **before** upgrading `harnx-serve`. Older deleters purge the canonical metadata record first and can leave new claimable partial deletions. When rolling back, roll back `harnx-serve` **before** rolling back the deleters. There is no feature flag.
- **Session Listings**: `GET /v1/agents/{agent}/sessions` filters results before pagination, showing only sessions the caller is authorized to access.
- **Prompt Attachment Refs**: On existing, accessible sessions, `cid:media:` refs supplied to the JSON-RPC `session/prompt` are authorized against the session that uploaded them before the prompt is admitted — the caller needs the same access to that source session that the session routes require (matching owner, alias expansion, or admin scope on the source agent, normalized for the destination cluster). At most 32 `cid:media` refs are accepted per prompt (HTTP 400 / `-32602` over the cap). An unauthorized, unattributed, or otherwise unreadable source returns the generic `-32005` `attachment not found` (HTTP 404) for the whole list, before any log append or turn activation; only confirmed broker outage during the check returns `-32003` (HTTP 503). Prompts without `cid:media` refs do no extra broker work. For creating prompts on unseen session IDs, pre-reservation attachment validation maps unauthorized, malformed, and `>32` `cid:media` refs to the guard's HTTP `404 Not Found` (not `400` / `-32602` or `-32005`), and broker outage to HTTP `503`.
- **CID Attachments**: `/v1/cid/*` validates caller access against the owning session embedded in the CID. Protected responses emit `Cache-Control: private, no-store`. Shared proxy caches should be purged when enabling rules.
