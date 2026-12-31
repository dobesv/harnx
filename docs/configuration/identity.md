# Session identity and user aliases

[Documentation](../README.md) · [Configuration Guide](../configuration-guide.md)

Resolve caller identity and configure user aliases, groups, and roles.

### Session User Identity

Harnx can record an opaque user identity string (such as a username, email, or account ID) in canonical session metadata (`user_id`). The identity is stored once when the session is created and is never overwritten on subsequent prompts or turns.

Harnx treats user identity as an opaque string; it does not authenticate users itself. Upstream authentication proxies or callers provide the identity. `user_id` is visible in session listings to anyone who can list that agent's sessions; listing is not authorized per user. Don't configure secret-bearing cookies or headers (such as `_oauth2_proxy`, access tokens, or signed JWTs) as sources. Their values would be stored and exposed as-is.

A trusted proxy must authenticate callers and **replace, not append to**, client-supplied identity headers. `header:NAME` and bare `NAME` select the whole trimmed value of the first header field, with commas and backslashes preserved. Repeated fields use only the first field, so appending a trusted field after an untrusted one still allows spoofing; comma-joining values changes the identity rather than selecting the trusted value. `cookie:NAME` selects an exact, case-sensitive cookie name, whose value must also come from the trusted proxy.

For example, with `serve_user_id_sources: ["header:X-Amzn-Mtls-Clientcert-Subject"]` behind an AWS ALB in mTLS verify mode, `X-Amzn-Mtls-Clientcert-Subject: CN=alice,OU=eng,O=Acme Corp` resolves to the full identity `CN=alice,OU=eng,O=Acme Corp`. RFC 2253 escaped commas such as `CN=Smith\, Alice,OU=eng` remain unchanged; Harnx doesn't parse or unescape DNs. The same header semantics apply to `harnx-a2a-server --user-id-header header:X-Amzn-Mtls-Clientcert-Subject`.

Comma handling is explicit and identical for user-id and group/role header specifications:

- `header:NAME` or bare `NAME`: one opaque, trimmed item per field; no comma splitting or unquoting.
- `header-csv:NAME`: a quoted comma-separated list. User IDs select the first item (legacy first-item behavior); memberships use every item. An empty first user-id item or any malformed list fails closed. User IDs inspect only the first repeated field; memberships collect all fields and join them with commas before list parsing.
- Prefixes are case-insensitive. Identity sources also support `cookie:NAME`, `forge-fit`, and `bearer-claim:CLAIM` where available; these kinds are rejected for memberships at startup.

**Migration:** Existing group/role configurations using comma-separated lists must change `X-Groups` to `header-csv:X-Groups` and `X-Roles` to `header-csv:X-Roles`. Bare names now preserve commas as part of a single membership. This applies to config keys, environment variables, and both servers' CLI flags. Use `header-csv:NAME` for user IDs only when the legacy first-list-item behavior is intended.

- **user_id** (env: `HARNX_USER_ID`, including from `.env`): Global default user identity for new sessions.
- **user_id** in `nats_servers/<cluster>.yaml`: Default user identity for new sessions created on that NATS cluster.
- **serve_user_id_sources** (env: `HARNX_SERVE_USER_ID_SOURCES`): An ordered list of HTTP headers or cookies that `harnx-serve` checks to resolve user identity from incoming requests.

#### Precedence

When a new session is created, user identity resolves in priority order:

1. **Request identity**: Resolved by `harnx-serve` from configured `serve_user_id_sources` (or `--user-id-source` flags).
2. **Cluster default**: Configured `user_id` in `nats_servers/<cluster>.yaml` for the destination cluster.
3. **Global default**: Configured `user_id` in `config.yaml`, or the `HARNX_USER_ID` environment variable / `.env` file.

Nonblank explicit or inherited identities (for example, A2A caller identities, sub-agents, or handoff-created sessions inheriting the source's `user_id`) take precedence over destination defaults. Inheritance respects the source property's inheritance flag. Blank explicit or inherited strings count as absent, so defaults apply; invalid HTTP identity sources still return 401 instead of falling back. Handoffs copy user identity, not execution-context properties such as the source branch.

Once metadata is written at session creation, the identity is immutable, including on handoff into an existing session. For concurrent creators, the first successful metadata creation wins. Promptless subscriptions and control commands don't bind session ownership.

#### Caller Principals Snapshot (`user_principals`)

When a session is created, Harnx snapshots the creator's resolved caller principals into the read-only session property `user_principals` in addition to `user_id`. This snapshot customizes prompt templates (`__user__`) and agent configuration (`patches`):

- **Snapshot shape**:
  - `user_id`: Raw caller identity string, or `null`.
  - `users`: List of expanded user identities from `users.yaml` aliases (includes `user_id`), or empty.
  - `groups`: List of group memberships resolved from request headers and `users.yaml`, or empty.
  - `roles`: List of role memberships resolved from request headers and `users.yaml`, or empty.
- **Sources**:
  - `harnx-serve`: Resolved from `serve_user_id_sources`, `serve_group_headers`, `serve_role_headers`, and `users.yaml`.
  - `harnx-a2a-server`: Resolved from `--user-id-header`, `--group-header`, `--role-header`, and `users.yaml`. The snapshot is stored with the initial message reservation and retained during recovery.
  - `harnx-slack-gateway`: Resolved from the Slack user, as `slack:<team>:<user>`, and `users.yaml`.
  - Local CLI, TUI, and ACP: Sessions run without request headers and receive `user_id`-only or anonymous principals (`user_id: null`, empty lists).
  - Legacy sessions: Existing sessions without a stored snapshot fall back to `user_id`-only principals (or anonymous).
- **Inheritance**: Sub-agent and handoff sessions inherit the parent session's `user_principals` property verbatim.
- **Fixed for session life**: Principals are captured once at session creation. If another caller prompts the session, the session keeps the creator's tailoring. Group membership updates apply to new sessions only.
- **Customization, not access control**: `user_principals` customizes prompts and tools. Model tool dispatch rejects names outside the completion's declared tools before middleware or providers run, but `user_principals` and `patches` do not replace resource-level authorization (see [Agent patches caveats](../agents/patches.md#caveats-and-boundaries) and [Agent tools](../agents/tools.md#tools)). Authorization checks (`access.yaml` and A2A owner binding) continue to use live request memberships.

Example `config.yaml`:

```yaml
# Global default identity for new sessions
user_id: alice

# Identity sources for harnx-serve (first match wins)
serve_user_id_sources:
  - "header:X-Forwarded-User"
  - "header:X-Forwarded-Email"
  - "cookie:session_user"

# Trusted group lists for harnx-serve (all items contribute)
serve_group_headers:
  - "header-csv:X-Forwarded-Groups"

# Trusted role lists for harnx-serve (all items contribute)
serve_role_headers:
  - "header-csv:X-Forwarded-Roles"
```

## User Aliases (`users.yaml`)

`harnx-serve`, `harnx-a2a-server` and `harnx-slack-gateway` support optional user alias configuration defined in `users.yaml`.

User aliases expand an authenticated caller's identity into an alias group's identities for HTTP and A2A access checks, agent permissions, and session access, without rewriting stored session ownership or A2A binding records.

### Location and Lifecycle

- **Default location**: `<user-config-dir>/harnx/users.yaml`. Discovered via standard configuration directory resolution (`config_paths::local_path("users.yaml")`). Standard global configuration directory controls—such as `HARNX_CONFIG_DIR`, `XDG_CONFIG_HOME`, or `--config-dir` in `harnx-a2a-server`—apply normally to locate `users.yaml`.
- **No alias-specific overrides**: There are no alias-specific CLI flags (such as `--users-file`) or dedicated environment variables (such as `HARNX_USERS_FILE`) for specifying an alternative `users.yaml` path.
- **Optional startup-only loading**: The file is loaded once at server startup. If `users.yaml` is missing, alias expansion is skipped and each caller retains their single authenticated identity.
- **Fail-on-invalid behavior**: If `users.yaml` exists but is invalid (e.g. malformed YAML, empty file, whitespace-only, comment-only, null document, non-sequence root, missing required fields, or unknown fields), the server fails startup immediately with path context.
- **No live reload**: Modifying `users.yaml` requires restarting `harnx-serve`, `harnx-a2a-server` and `harnx-slack-gateway`. Runtime edits have no effect on running servers.

### Security and Authorization

Alias entries directly alter access control boundaries: mapping caller identity `alice` into an entry containing `bob` allows `alice` to access agents and sessions permitted to `bob`.

**Trusted operator edit only**: Because alias mappings grant authorization, `users.yaml` must be protected with appropriate filesystem permissions and modified only by trusted operators. The server trusts the identity header set by the upstream proxy; forged identity inherits that alias's groups and roles, so the proxy must strip client-supplied identity headers.

### Schema and Format

The configuration file must be a top-level YAML sequence of entries. Mapping roots, scalar roots, null documents, and empty documents are rejected.

Each entry is a YAML mapping with two required fields and two optional fields:

| Field | Type | Description |
|---|---|---|
| `name` | String | Human-readable label for the alias entry. Used for display and documentation only; **never** treated as an authenticated principal or caller identity. Required. |
| `identities` | List of strings | Set of user identity strings associated with this alias. An empty list (`[]`) is valid and acts as a no-op entry. Required. |
| `groups` | List of strings | Optional list of group names assigned to callers matching this entry. Defaults to `[]`. |
| `roles` | List of strings | Optional list of role names assigned to callers matching this entry. Defaults to `[]`. |

Unknown fields in an entry are rejected (`deny_unknown_fields`).

#### Example `users.yaml`

```yaml
- name: Core Team
  identities:
    - "alice@example.com"
    - "alice-corp"
    - "alice-dev"
  groups:
    - developers
    - backend
  roles:
    - admin

- name: Operations Team
  identities:
    - "bob@example.com"
    - "bob-ops"
  groups:
    - ops

- name: Cross-Department Contractor
  identities:
    - "contractor@example.com"
```

An empty sequence (`[]`) is valid. Duplicate identities within an entry (e.g. `[alice, bob, bob]`) are silently accepted without error.

### Resolution Semantics

When an authenticated caller makes a request, the server expands the caller's identity using the following rules:

1. **Ordered scan**: The server scans `users.yaml` entries in order from top to bottom.
2. **First-match wins**: The lookup stops at the **first** entry whose `identities` list contains the exact caller identity string. The caller's effective identities expand to all strings in that entry's `identities` list, and any configured `groups` and `roles` from that entry are assigned to the caller.
3. **Exact and case-sensitive**: Identity matching is exact and case-sensitive. No normalization, trimming, or lowercasing is applied.
4. **No transitive union**: Overlapping entries do not merge. If entry 1 contains `[alice, bob]` and entry 2 contains `[bob, carol]`, caller `bob` matches entry 1 and receives `[alice, bob]` (and entry 1's groups/roles). Entry 2 is ignored for `bob`.
5. **Unmatched callers**: If a caller's identity does not match any entry in `users.yaml`, the caller retains their singleton authenticated identity and receives no configured groups or roles.
6. **Anonymous callers**: An unauthenticated or anonymous caller (`None`) is never expanded against `users.yaml` and receives no configured groups or roles.

### Integration with Servers and Access Control

#### Caller expansion only, stored ownership preserved
Alias expansion applies **only** to the incoming caller during request authorization:
- In `harnx-serve`, new sessions (created via `POST /v1/agents/{agent}/sessions` or a first prompt to `/v1/agents/{agent}/sessions/{session}`) record the caller's raw incoming identity (`user_id`) in session metadata, not an alias entry name or other identities in the group. The session's read-only `user_principals` property records the caller's principals snapshot (`user_id`, expanded `users`, `groups`, `roles`) for prompt and tool customization.
- In `harnx-a2a-server`, new contexts and tasks record the caller's raw incoming identity as the stored owner in the A2A binding. Stored owner identities are never expanded.
- In `harnx-slack-gateway`, new sessions record the Slack user as `slack:<team>:<user>`. List that ID in an entry to connect a person's Slack sessions with their other identities. See [Who may use which agent](../slack-gateway.md#who-may-use-which-agent).
- When an authorized caller later accesses or resumes a session, their expanded caller identities are checked against the stored session owner. Configured groups and roles never grant session or context ownership.

#### Behavior without access rules
- **`harnx-serve`**: When access rules (`access.yaml`) are not configured, `harnx-serve` operates without access restrictions. Sessions and agents remain open, and `users.yaml` does not restrict requests.
- **`harnx-slack-gateway`**: Doesn't start without access rules, unless `--allow-everyone` is given. Everyone in the Slack workspace may then use every agent and session.
- **`harnx-a2a-server`**: When access rules are absent, `harnx-a2a-server` still enforces owner isolation on stored bindings. A caller is permitted to access a binding if the stored owner is contained in the caller's expanded identities. Anonymous access (`None` stored owner and `None` caller) succeeds. Mixed caller/stored ownership (one anonymous, one authenticated) is denied.

#### Configured groups and roles
In `harnx-serve`, `harnx-a2a-server` and `harnx-slack-gateway`, configured `groups` and `roles` on the matched alias entry participate in request authorization:
- **Comma-separated values**: Configured list items such as `"a, b"` are split on commas. These values do not use the `header-csv:` quoting parser.
- **Merged with header memberships**: When membership headers (`--group-header`, `--role-header`, `serve_group_headers`, `serve_role_headers`) are configured and present, header values come first and retain their exact order and duplicates. Configured values from `users.yaml` are normalized (split on commas, trimmed, empty tokens dropped) and appended without adding duplicates of values already present.
- **Applies without membership headers**: If no membership headers are configured on the server (or none are supplied in the request), matching an alias entry still assigns its configured groups and roles to the caller.
- **Header failures fail closed**: Malformed membership headers (such as non-UTF-8 bytes) fail closed immediately with HTTP 401 Unauthorized (or JSON-RPC `-32000`). Configured groups and roles do not bypass or mask header validation failures.
- **Matched against access rules**: Effective groups and roles match `groups:` and `roles:` selectors in `access.yaml`. The user, group, and role namespaces remain completely distinct.
- **Access control evaluation and customization snapshot**: Configured memberships grant access scopes (such as `prompt` or `admin`), but they never grant session ownership and are evaluated live per request. At session creation, resolved identity and memberships are snapshotted into the read-only `user_principals` session property for prompt and tool tailoring (`__user__` and `patches`); access rules never consult that snapshot for authorization. Anonymous and unmatched callers get no configured memberships.
