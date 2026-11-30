# A2A caller identity and access control

[Documentation](../../../docs/README.md) · [harnx-a2a-server](../README.md)

Configure identity sources, owner checks, and access rules.

## Access Control (`access.yaml`)

`harnx-a2a-server` supports optional identity-based access control rules gating agent exports, Agent Cards, and task/context lifecycles. See the [Access Control section in the Configuration Guide](../../../docs/configuration/access-control.md#access-control-accessyaml) for full configuration details.

### Enabling Rules
- Pass `--access-rules <PATH>` on the CLI or set `HARNX_ACCESS_RULES`. If unspecified, the server automatically checks `<config-dir>/access.yaml`.
- When access rules are enabled, `--user-id-header` is **required**. Startup fails closed if rules are active without configured identity headers.
- When no rules file or flag is present, access control is disabled and standard A2A behavior applies.

### Caller Identity Sources

Configure caller identity sources with `--user-id-header <SPEC>`. The flag is repeatable; sources are evaluated in order and the first present source wins.

| Source Syntax | Wire Location | Resolved Identity | Description |
|---|---|---|---|
| `NAME` or `header:NAME` | Header `NAME` | Header value | Reads the whole trimmed value of the first header field, preserving commas and backslashes without unquoting. Fails closed on empty or invalid values. |
| `header-csv:NAME` | Header `NAME` | First list item | Explicit legacy first-item user-id behavior. Parses the first field with the shared quoted-list parser; an empty first item or malformed list fails closed. |
| `cookie:NAME` | Cookie `NAME` | Cookie value | Cookie names are case-sensitive. Must carry a proxy-verified user ID, not a token. |
| `forge-fit` | `Authorization: Bearer <FIT>` | X.500 DN | Base64url-decodes Atlassian Forge Invocation Token payload and formats a DN. Bare `forge-fit` is the source name, not a header name. |
| `bearer-claim:CLAIM` | `Authorization: Bearer <JWT>` | Claim value | Reads named top-level string claim from the decoded token payload. |

For AWS ALB mTLS verify mode, configure `--user-id-header header:X-Amzn-Mtls-Clientcert-Subject`. A subject value of `CN=alice,OU=eng,O=Acme Corp` becomes the full user ID; RFC 2253 escaped commas such as `CN=Smith\, Alice,OU=eng` are preserved without DN parsing or unescaping. Repeated identity header fields still use only the first field. Use `header-csv:NAME` only to select the first comma-list item instead. Header prefixes are case-insensitive. Both user-id and group/role options use these same header specs; membership lists require `header-csv:`. The proxy must replace client-supplied identity headers, not append fields or comma-join values.

#### Forge DN Format

The `forge-fit` source formats caller identity into an X.500 Distinguished Name (DN) ordered CN-first:

- **User invocations** (`principal` claim present and not `"unidentified"`):
  `CN=<principal>,OU=<context.cloudId>,O=atlassian.com`
  Example: `CN=655362:312d3308-8954-42b0-aa38-771a10c88656,OU=d0d52620-3203-4cfa-8db5-f2587155f0dd,O=atlassian.com`
- **Automation and anonymous invocations** (`principal` claim absent or `"unidentified"`):
  `OU=<context.cloudId>,O=atlassian.com`
  Example: `OU=d0d52620-3203-4cfa-8db5-f2587155f0dd,O=atlassian.com`

Component values are validated against control characters, leading/trailing whitespace, and DN delimiter characters (`,`, `=`, `+`, `<`, `>`, `#`, `;`, `"`, `\`). Any invalid character fails closed (HTTP 401 / JSON-RPC `-32000`).

#### Shared-Owner Caveat for Org-Only Identities

All calls lacking a user principal from the same Atlassian site/cloudId (system automations, scheduled triggers, lifecycle events, anonymous callers) resolve to the same org-only identity `OU=<cloudId>,O=atlassian.com`. Because A2A session ownership is keyed to the exact resolved identity string, these automated tasks share a single owner: any task or trigger from that site can view, prompt, or manage other sessions owned by that org-only identity under `prompt` scope.

#### Fallthrough and Fail-Closed Precedence

- Sources are evaluated in `--user-id-header` order. The first source present in the request wins.
- If `Authorization` is absent or uses a scheme other than `Bearer`, the bearer source is skipped and resolution falls through to the next configured source.
- If a bearer source is selected and an `Authorization: Bearer` token is present, resolution never falls through. If the token is malformed, missing required claims, expired, or fails verification, the request fails closed immediately with HTTP 401 / JSON-RPC `-32000`. Later sources are never tried.
- Earlier sources take precedence. For example, with `--user-id-header header:X-User-Id --user-id-header forge-fit`, a valid `X-User-Id` header takes precedence even if an invalid bearer token is also sent.
- If no configured source matches (the end of the source list is reached), the request is rejected with HTTP 401 / JSON-RPC `-32000`. When identity sources are configured, this rejection protects all endpoints under `/agents/{name}`, including Agent Cards when access rules are enabled (when access rules are disabled, Agent Cards remain public).
- With zero sources configured (no `--user-id-header` flags), the server runs in shared anonymous mode and accepts requests without identity checks.
- There is no separate "require a token" flag. The verification flags do not make a token mandatory by themselves; they ensure any present token is verified. A token becomes mandatory when the bearer source is the only configured `--user-id-header` source, because a request omitting the token reaches the end of the source list and is rejected with HTTP 401 (see [Built-in Bearer Token Verification](bearer-verification.md#built-in-bearer-token-verification)).

#### Access Control and Alias Examples for Forge DNs

In `access.yaml`:

```yaml
rules:
  # Allow all authenticated Jira users from a specific site
  - agents:
      - triage-agent
    scopes:
      - prompt
    users:
      - "CN=*,OU=d0d52620-3203-4cfa-8db5-f2587155f0dd,O=atlassian.com"

  # Match both user calls and automated/no-user calls from the same site
  # (*OU matches CN=...,OU=... and OU=... because * spans commas)
  - agents:
      - triage-agent
    scopes:
      - prompt
    users:
      - "*OU=d0d52620-3203-4cfa-8db5-f2587155f0dd,O=atlassian.com"
```

In `users.yaml`, map a specific Forge DN to display metadata, alias groups, and roles:

```yaml
- name: Forge Jira Lead
  identities:
    - "CN=655362:312d3308-8954-42b0-aa38-771a10c88656,OU=d0d52620-3203-4cfa-8db5-f2587155f0dd,O=atlassian.com"
  groups:
    - engineering
  roles:
    - admin
```

#### Finding Cloud ID and Account ID

To configure allow lists in `access.yaml` or user mappings in `users.yaml`, operators need the site's Cloud ID (`OU`) and the user's Account ID (`CN`):

- **Cloud ID (`OU`)**: Identifies the Atlassian site (UUID format).
  - Query `https://<site>.atlassian.net/_edge/tenant_info` (an unauthenticated endpoint returning JSON with `cloudId`).
  - Read `context.cloudId` from a Forge invocation payload or app logs.
  - Check the site's settings in Atlassian Administration (`admin.atlassian.com`).
- **Account ID (`CN`)**: Identifies the user within Atlassian (e.g. `655362:312d3308-...`).
  - Open the user's profile in Jira; the URL is `https://<site>.atlassian.net/jira/people/<accountId>`.
  - Call the Jira REST API `GET /rest/api/3/myself`, which returns the caller's `accountId`.
  - Look up the user in Atlassian Administration (`admin.atlassian.com`) under Directory > Users.

Atlassian account IDs are global across sites, while `OU` pins the specific site. Combining them as `CN=<id>,OU=<cloudId>,O=atlassian.com` restricts the user's access to that single site.

For security and privacy, `harnx-a2a-server` logs resolved caller identities only at `debug`, in the separate request-target caller event described under [request logging](setup.md#request-logging). Tokens and other token claims aren't logged. Without enabling debug logs, operators can inspect the resolved identity in session metadata after a test call: `harnx info session <agent> <session-id> --format json` records the identity under `extensions["dev.harnx.session_properties"].user_id.value`.

### Behavior Under Rules
- **Authentication**: All endpoints under `/agents/{name}`, including Agent Cards and discovery GET requests, require trusted caller identity and return HTTP `401 Unauthorized` (JSON-RPC error code `-32000`) if missing. (When access rules are disabled, Agent Cards remain public).
- **Agent Reference Matching**: Rules are evaluated against the internal agent reference (`Export::agent_ref()`, such as `coder` or `coder@cluster`), **never** against public export aliases (such as `alias=coder`).
- **Hidden Exports**: Exports for which the caller has no scope return HTTP `404 Not Found` for HTTP discovery and JSON-RPC `-32001` (`task not found`) for RPC requests, preventing enumeration.
- **Context and Task Permissions**:
  - `prompt`: Authorizes creating new contexts/tasks and continuing own contexts.
  - `admin`: Authorizes listing, reading, and continuing tasks in existing contexts across all users (and legacy unowned contexts). Does not grant creation permission.
  - Context creation without `prompt` scope returns JSON-RPC permission error code `-32010` (`session creation requires prompt scope`).
  - Accessing another user's context without `admin` scope returns JSON-RPC `-32001` (`task not found`).
- **ListTasks Scoping**: `ListTasks` requires `contextId`. Callers with `prompt` scope can list tasks in their own contexts; callers with `admin` scope can list tasks in any authorized context.
- **Group and Role Memberships**: Configure repeatable `--group-header <SPEC>` and `--role-header <SPEC>` flags. `header:NAME` or bare `NAME` keeps each whole trimmed field as one opaque membership, with no comma splitting or unquoting. `header-csv:NAME` enables the same quoted-list parser as user-id sources, but contributes every item rather than only the first. Prefixes are case-insensitive; non-header kinds (`cookie:`, `forge-fit`, `bearer-claim:`) fail startup.
  - **Migration:** Change `--group-header X-Groups` to `--group-header header-csv:X-Groups` when a proxy sends a comma-separated list (similarly for roles). Bare names no longer split lists.
  - With `header-csv:`, repeated fields of each name are comma-joined before parsing. Commas outside double quotes separate items, except escaped commas (`\,`), which stay literal. Unquoted items are trimmed; empty items (including `""`) are dropped. Order and duplicates are retained.
  - Double-quote an entire item to include DN commas. Inside quotes, `\"` becomes `"`, `\\` becomes `\`, and other escapes stay literal, preserving RFC 4514 `\,`. Whitespace inside quotes stays part of the value. After a closing quote, only whitespace and a comma or the end of the list are allowed.
  - Invalid bytes or malformed `header-csv:` quoting fail closed with JSON-RPC `-32000` (HTTP 401), without echoing header contents.
  - Memberships are evaluated per request for access control and are not used for authorization persistence. For agent prompt and tool customization, a snapshot of resolved caller principals (`user_id`, expanded `users`, `groups`, `roles`) is captured at session creation (and with first-message reservations) into the read-only `user_principals` session property (`__user__` in templates, `$user` in agent `patches`); access rules never consult that snapshot. See [Customizing Agents by Caller](../../../docs/configuration/layout.md#customizing-agents-by-caller-patches-and-__user__) and the [Agent Guide](../../../docs/agents/patches.md#agent-patches-patches).
  - Memberships never satisfy context ownership (tied solely to caller `user_id`), but rules granting `admin` allow task management across contexts.

  For example, `--group-header header-csv:X-Groups` accepts two DN groups and a plain group:

  ```http
  X-Groups: "CN=admins,OU=eng,O=Acme", "CN=ops,O=Acme", plain-group
  ```

  Access-rule `groups:` globs match each full DN. For a single unquoted DN group, use `--group-header header:X-Groups` instead.
- **User Aliases (`users.yaml`)**: Optional user alias configuration loaded once at startup from `<config-dir>/users.yaml`. See the [User Aliases section in the Configuration Guide](../../../docs/configuration/identity.md#user-aliases-usersyaml) for schema, semantics, and examples.
  - An authenticated caller's identity expands into the first matching entry's `identities` list for agent export visibility and context access.
  - Optional `groups` and `roles` declared on the matched entry are merged into caller memberships (appended after header values and deduped) and matched against `access.yaml` rules, even without membership headers configured.
  - Stored owner identities in A2A bindings are never expanded. New contexts record the caller's raw incoming identity in the binding. Configured groups and roles never grant context ownership and are not stored in task bindings. For prompt and tool customization, resolved caller principals are snapshotted into the session's read-only `user_principals` property, but that snapshot is never consulted for context or session authorization.
  - When access rules are disabled, owner isolation still applies: callers can access bindings where the stored owner is in their expanded identities. Anonymous access (`None` stored owner and `None` caller) succeeds; mixed anonymous/authenticated access fails.
  - Missing `users.yaml` preserves singleton identity behavior. An invalid present file fails startup immediately with path context. Modifying the file requires a server restart; there is no live reload.
  - Because alias mappings grant authorization, `users.yaml` should be edited only by trusted operators.
