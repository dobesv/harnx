# Session and attachment endpoints

[Documentation](../../../docs/README.md) · [harnx-serve](../README.md)

Create and list sessions or upload and retrieve attachments.

## AG-UI (Agent User Interaction Protocol)

`harnx-serve` implements AG-UI as a content-negotiated, permalinkable REST surface under `/v1/agents`. SSE subscription and JSON-RPC control both use same canonical session URL.

The AG-UI surface allows modern web interfaces to interact with `harnx` agents using a real-time event stream and a JSON-RPC control plane.

Harnx session identity and AG-UI thread identity are deliberately separate.
The `:session` path segment is the canonical Harnx session ID (either
server-generated or client-chosen) used by URLs, the NATS stream, and canonical
session metadata. AG-UI's `ThreadId` type requires a UUID, so
`ag_ui::derive_thread_id` deterministically maps a session ID to UUID v5 at the
wire boundary (and passes legacy UUID session IDs through). The derived UUID is
never used as a persistence or routing key.

### Endpoints

| Method | Path | Accept / Content-Type | Purpose |
| :--- | :--- | :--- | :--- |
| `GET` | `/v1/agents` | `application/json` | List all configured agents. |
| `GET` | `/v1/agents/:agent` | `application/json` | Agent details (name, description, active sessions). |
| `GET` | `/v1/agents/:agent/sessions` | `application/json` | List sessions for the agent. |
| `POST` | `/v1/agents/:agent/sessions` | `application/json` | Reserve a server-generated short session ID; optional metadata patch body is applied to the initial record. |
| `GET` | `/v1/agents/:agent/sessions/:session` | `application/json` | Legacy active-history message array. Use JSON-RPC `session/get` for the compaction-aware default snapshot. |
| `GET` | `/v1/agents/:agent/sessions/:session/history` | `application/json` | Read-only transcript page, selected by compaction or inclusive sequence range. |
| `GET` | `/v1/agents/:agent/sessions/:session/metadata` | `application/json` | Read redacted canonical session metadata. |
| `PATCH` | `/v1/agents/:agent/sessions/:session/metadata` | `application/json` | Update title, variables, or explicit session overrides. |
| `PUT` | `/v1/agents/:agent/sessions/:session/metadata/extensions/:namespace` | `application/json` | Atomically replace one extension namespace. |
| `DELETE` | `/v1/agents/:agent/sessions/:session/metadata/extensions/:namespace` | `application/json` | Delete one extension namespace. |
| `GET` | `/v1/agents/:agent/sessions/:session/events` | `Accept: text/event-stream` | Notify passive clients when any frontend updates the session. |
| `POST` | `/v1/agents/:agent/sessions/:session` | `Accept: text/event-stream` | **Subscription Plane**: SSE event stream. |
| `POST` | `/v1/agents/:agent/sessions/:session` | `Content-Type: application/json` | **Control Plane**: JSON-RPC 2.0 interface. |
| `POST` | `/v1/agents/:agent/sessions/:session/attachments` | `multipart/form-data` | Upload attachments; returns `cid:media:` refs. |
| `GET` | `/v1/agents/:agent/sessions/:session/attachments/:cid` | `image/*` | Retrieve attachment blob by content-ID. |
| `GET` | `/v1/cid/:encoded_cid` | `*/*` | Resolve `cid:` URL (bearer capability when rules are off; session-authorized when rules are on). |

### CID Resolution

`GET /v1/cid/:encoded_cid` serves content-addressed blobs addressed by canonical `cid:` URLs:
- `{encoded_cid}` is the full `cid:media:` or `cid:plan:` URL, percent-encoded.
- **Authorization**:
  - **Rules disabled**: Bearer capability; the URL itself authorizes access without session checks.
  - **Rules enabled**: The server validates caller permissions against the owning session embedded in the CID. Inline/temporary sessions (`SessionRef.agent == None`) and unauthorized callers return HTTP 404 (with no ETag leaked).
- Resolves via `harnx_blob_store::resolve`, which handles both media object store and plan KV rendering.
- **Security headers**:
  - CID handler responses (blob `200`/`304` and CID `400`/`404` responses) set `X-Content-Type-Options: nosniff`.
  - Except for inline HTML, CID handler responses (including CID `400`/`404` errors) apply the default CSP (`sandbox`, scripts blocked, inline styles and same-origin images allowed).
  - Pre-dispatch errors—such as `401` from request-identity middleware when access rules are enabled—return `application/json` without `nosniff` or CSP.
- **Content-Disposition**:
  - `inline`: `text/plain` and non-SVG raster images (`image/jpeg`, `image/png`, `image/gif`, `image/webp`).
  - HTML downloads by default. Existing Web UI attachment links append `?preview=2` to open `text/html` inline in a new tab, without another action. Without an [attachment origin](../../../docs/deployment/serve.md#separate-attachment-origin), both exact query forms `?preview` and `?preview=2` return the original bytes and MIME on the primary origin with no server-injected CSP, wrapper, sandbox or sanitization (policies authored in the HTML remain intact). Store the canonical CID in plan links so each client can choose its viewer.
  - SVG, PDF, markdown and other types use `attachment` on the primary origin. When an attachment origin is configured, `?preview` and `?preview=2` for non-allowlisted types redirect to that origin instead (see below).
- **Caching**:
  - **Rules disabled**: `cid:media` emits `public, max-age=31536000, immutable`; `cid:plan` emits `no-cache` with ETag (`If-None-Match` returns `304 Not Modified`).
  - **Rules enabled**: Protected responses (including conditional `304 Not Modified` on plans) emit `Cache-Control: private, no-store`. Shared reverse proxies and CDNs should be purged when enabling access rules.

Errors: CID resolution returns `400` for malformed CIDs and `404` if the blob is not found or the caller is unauthorized. With access rules enabled, missing or invalid caller identity returns `401` in pre-dispatch middleware before CID resolution.

#### HTML execution and trust

- **Without an attachment origin (default):** When `serve_attachment_base` (`--attachment-base` / `HARNX_SERVE_ATTACHMENT_BASE`) is unset, opening `?preview` or `?preview=2` HTML intentionally runs its JavaScript, including agent-produced HTML, with the primary serving site's logged-in read and write authority (cookies, `localStorage`, and `/v1/agents`). Inline HTML omits `Content-Security-Policy` and `X-Frame-Options`, allowing top-level and framed execution unless restricted by an upstream proxy. A separate tab and `noopener noreferrer` separate the opener; they do not isolate the serving origin. Authorization still checks whether the caller can retrieve the attachment, not whether its code is safe. There is no confirmation or trust gate.
- **With an attachment origin configured:**
  - Non-preview `/v1/cid` requests (downloads and in-page fetches) and previews of known-safe types—raster images (`image/png`, `image/jpeg`, `image/gif`, `image/webp`), any `text/*` other than `text/html`, and structured-data types (`application/json`, `application/ld+json`, `application/xml`, `application/yaml`, `application/x-yaml`, `application/toml`)—stay on the primary origin unchanged.
  - After existing authorization (`can_access_cid` when access rules are on) and blob resolution succeed, `?preview` and `?preview=2` requests for any other type (including `text/html`, `image/svg+xml`, `application/pdf`, `application/octet-stream`, and unknown types) return `303 See Other` (`Cache-Control: private, no-store`, `Referrer-Policy: no-referrer`) to `<attachment-base>v1/cid/<exp>/<sig>/<encoded-cid>`. Denied or missing CIDs still return `401`/`404` without minting a link.
  - The second listener (`--attachment-addr` / `HARNX_SERVE_ATTACHMENT_ADDR`, default `127.0.0.1:8001`) serves `GET` and `HEAD` for valid signed paths with the stored `Content-Type`, `Content-Disposition: inline`, and no `sandbox` CSP (so scripts and origin-local `localStorage` still work for HTML mockups), isolated from primary-origin cookies, storage, and `/v1/agents`. Every response from this listener carries `Content-Security-Policy: frame-ancestors 'none'`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, and `Cache-Control: private, no-store`, with no CORS headers.
- **10-minute links and automatic expiry bounce:** Signed attachment links expire after 10 minutes (`600` seconds). Reloading an open attachment tab after the link expires does not break: a validly signed but expired token returns `303 See Other` back to `<serve_public_url>/v1/cid/<encoded-cid>?preview=refresh` (preserving any path prefix in `serve_public_url`). Only a server with an attachment origin treats `?preview=refresh` as a preview; any other server serves a sandboxed download. The primary origin re-authorizes the user and redirects to a fresh 10-minute link; if the user's proxy session expired, the primary proxy handles login. Tampered or malformed tokens return `404`.
- **Sub-resource limitation:** The attachment listener serves only `GET`/`HEAD /v1/cid/<exp>/<sig>/<encoded-cid>`. An HTML attachment that references other CIDs via `/v1/cid/...` or relative asset paths gets `404` for those sub-resources on the attachment origin, so interactive HTML attachments should be self-contained. Browser policies, attachment-authored CSP, and external dependency failures still apply.

See [Deploying harnx-serve](../../../docs/deployment/serve.md#separate-attachment-origin) for cookie-isolation, NTP clock-sync, ingress, log-redaction, and cache-rollout requirements.

#### HTML preview upgrades and rollback

Deploy matching server and Web UI assets, following [version pinning](../../../docs/deployment/overview.md#version-pinning). If deploying separately, upgrade the server first: old servers recognize only exact `?preview` and download `?preview=2` instead of rendering it. The version changes the cache key, not execution permissions.

Unprotected media can be cached for a year with `immutable`. New Web UI links use `?preview=2` to avoid legacy cached sandbox headers. Saved legacy `?preview` URLs have the same updated server semantics, but may need browser/proxy cache eviction or a reload that fetches a fresh response. Changing server headers cannot update an already-fresh cached entry.

Roll back with matching assets and server binary. While upgraded, both `?preview` and `?preview=2` unprotected responses can be cached for a year without CSP, so reverting alone leaves any fresh cached `?preview` or `?preview=2` entry active without hitting the reverted server. A rollback intended to restore isolation must invalidate or evict both exact `?preview` and `?preview=2` URLs from browser and shared caches; migrating Web UI links to a new query key avoids stale hits for new clicks, but does not invalidate already-cached `?preview` or `?preview=2` URLs. Protected responses remain `private, no-store`; this migration does not change cache lifetimes or ETags.

### Attachment Retrieval

`GET /v1/agents/:agent/sessions/:session/attachments/:cid` returns attachment blob bytes:
- `{cid}` must be canonical `cid:` + 64 hex characters (URL-encoded as `cid%3A<hex>`).
- Validates CID membership in the session log before storage access — session scoping is the access control.
- When access rules are enabled, callers must also have permission to access the session.
- Reads local content-addressed cache first, falls back to NATS ObjectStore.
- MIME allowlist: `image/png`, `image/jpeg`, `image/webp`, `image/gif`. Returns `415 Unsupported Media Type` for other types.
- Headers: `Content-Type: <mime>`, `X-Content-Type-Options: nosniff`, `Cache-Control: private, max-age=86400`.

### Attachment Upload

`POST /v1/agents/:agent/sessions/:session/attachments` accepts a `multipart/form-data` body of `attachment` parts (filename plus part `Content-Type`):
- Session ID requirement: because uploaded attachments embed a `SessionRef`, `:session` must match `[A-Za-z0-9_-]+` and be at least 6 characters long.
- Accepted part types: `image/png`, `image/jpeg`, `image/webp`, `image/gif`, `application/pdf`, `text/plain`; anything else is `415 Unsupported Media Type`. The whole request is capped at 20 MiB (`413 Payload Too Large`).
- Success returns `200` with `{"attachment_refs": ["cid:media:...", ...], "attachments": [{"cid": "..."}, ...]}`.
- Each accepted part is written to the shared `harnx_attachments` NATS object store before its ref is returned; the serving pod's local copy is only that pod's warm cache. Refs are usable on any replica and survive pod restarts.
- Parts are processed in order and the first error wins; a failed request returns no refs even if earlier parts were stored (stored parts are content-addressed and harmless).
- If the object-store write fails, the response is `503` (broker unreachable) or `500` (other store error) with an `{"error": ...}` body and no refs. With access rules on, the upload additionally re-reads the session's metadata before buffering the body to prove the session still exists; a session that was deleted or replaced by then returns `404` `{"error": "session no longer exists"}` with no refs, and that read does touch the broker even for requests that later fail validation. With access rules off, validation errors (`400`/`413`/`415`) that occur before the first accepted part never touch the broker, so they are returned unchanged even when the broker is down. Once a part is accepted, the broker has been used: a later part's validation error still wins (the request returns no refs), but a broker failure storing that part can surface first.
- Sessions that have a metadata record (rules on or off) are also re-checked after each stored part: a session deleted or replaced between the put and that re-read returns `404` `{"error": "session no longer exists"}` with no refs, and the object version that part just wrote is removed from the object store (`purge_media_version`: its metadata message and that version's chunks — never a newer same-CID version and never a dedup hit). A failed re-read is not treated as deletion: it returns `503`/`500` and purges nothing. Sessions that were never created through the API store unrechecked and their blobs have no garbage collection.

### Session Creation

`POST /v1/agents/:agent/sessions` reserves a server-generated short session ID and returns `201` with `{"session_id": "<id>"}`. The request body is optional: no body (or a zero-byte body) reserves the session with the agent's configured defaults, and nothing about the response changes.

When a body is sent, it must be the same metadata patch payload the session metadata endpoint accepts, and it is applied to the session's canonical metadata when the reserved ID is first created — not as a follow-up update after reservation:

```json
{
  "title": { "value": "Batch run", "manual": true },
  "variables": { "batch": "nightly" },
  "overrides": { "model": "openai:gpt-4o" }
}
```

Every field is optional (all three may be omitted — `{}` is a no-op):

- `title`: stored trimmed. `manual` defaults to `false`; send `"manual": true` to mark the title manual, which suppresses later generated titles. A blank `value` clears the title.
- `variables`: when supplied, replaces the agent's configured variables wholesale (no merge); omitted or `null` keeps them. Values are stored as-is in the canonical session metadata record — durable until the session is removed — and are not treated as secrets; the metadata read endpoint redacts values to names and a set/unset flag.
- `overrides`: when supplied, replaces the explicit session override pins wholesale; omitted or `null` keeps them. A named-agent session is created with no explicit pins — the agent's configured overrides are runtime fallbacks, not persisted pins — so omitting `overrides` and sending `{"overrides": []}` both leave the explicit pin set empty.

Bodyless creation:

```sh
curl -X POST http://127.0.0.1:8000/v1/agents/my-agent/sessions
```

Creation with an explicit manual title and variables:

```sh
curl -X POST http://127.0.0.1:8000/v1/agents/my-agent/sessions \
  -H "content-type: application/json" \
  -d '{"title": {"value": "Batch run", "manual": true}, "variables": {"batch": "nightly"}}'
```

Contract details:

- No `Content-Type` is required for either empty or nonempty bodies.
- Legacy sequence forms the patch types accept stay accepted, including `[]` (no-op) and `{"overrides": []}` (empty override replacement).
- Identity fields (`user_id`, `session_id`, …), other record fields, and unknown keys are not writable here: they are rejected with `400`. The stored owner is never taken from the body. With access rules on, it is the authenticated caller; with rules off, an unauthenticated creation falls back to the server's configured default user ID, or stores no owner if none is configured.
- Malformed JSON, `null`, primitive values, and non-deserializable shapes return `400` without reserving a session. Bodies over 256 KiB return `413`. Validation runs before any reservation work, so an invalid body fails fast instead of waiting on reservation retries.
- Permissions are unchanged: `POST` on the collection requires `prompt` scope; admin-only callers receive `403` and nothing is created.

### Session Listing and Pagination

`GET /v1/agents/:agent/sessions` lists sessions for the specified agent. It supports optional keyset pagination via query parameters while remaining backward-compatible with unpaginated callers:

- **Unpaginated Mode (no query parameters)**:
  - If no query parameters are provided (e.g. `GET /v1/agents/:agent/sessions`), the response is a plain JSON array of session summary objects (`[SessionRef, ...]`), preserving existing behavior and compatibility.
- **Paginated Mode (`limit` and/or `cursor` query parameters)**:
  - If `limit` and/or `cursor` are specified, the response envelope is:
    ```json
    {
      "sessions": [ ... ],
      "next_cursor": "<opaque_base64url_cursor>"
    }
    ```
  - When the final page is reached, `next_cursor` is `null`.

#### Query Parameters

| Parameter | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `limit` | positive integer | `50` (if `cursor` only) | Page size clamped between `1` and `200`. Values `<= 0` or non-integers return `400 Bad Request`. |
| `cursor` | string | `None` | Opaque base64url JSON token encoding the sort key of the last item from the previous page. Bounded to max 1024 bytes; must pass strict version check (`v: 1`). Malformed or invalid cursors return `400 Bad Request`. |

Duplicate `limit` or `cursor` parameters return `400 Bad Request`. Other query parameters are ignored; without `limit` or `cursor`, the response remains the legacy array.

#### Keyset ordering

Sessions sort by:
1. `modified` timestamp descending (most recently active sessions first). Exact nanosecond timestamp precision is preserved in the cursor sort key rather than truncating to formatted milliseconds.
2. Sessions with a `modified` timestamp sort ahead of sessions with `None`.
3. Ties in `modified` timestamp (including both `None`) are broken deterministically by session `id` descending.

The cursor selects sessions strictly after `(modified, id)`, not a numeric offset. Inserting or deleting sessions, including the cursor's session, doesn't skip or duplicate surviving sessions whose sort keys haven't changed. New sessions ahead of the cursor appear on the next first-page refresh.

Pages aren't a frozen snapshot. Activity can move a session across the cursor between requests. Clients should deduplicate by `session_id` and restart at the first page when reconciling live changes.

#### Note on `GET /v1/agents/:agent` (`agent_json`)

The agent detail endpoint `GET /v1/agents/:agent` embeds a `sessions` array. This embedded list remains the complete, unpaginated array of all sessions for that agent so that clients retrieving the full agent resource do not receive truncated or partial data. Incremental loading is performed exclusively through `GET /v1/agents/:agent/sessions`.

### Canonical session metadata

The metadata response contains immutable session/agent identity, creation and
activity timestamps, title state, explicit overrides, extension namespaces,
and the current KV revision. Variable values and inline agent instructions are
redacted; variables are represented by name and whether a value is set.

`PATCH` accepts a typed object containing any of `title`, `variables`, and
`overrides`. Identity, agent source, and creation time cannot be changed. A
title can be cleared with `{"title":{"value":null}}`. Extension `PUT` replaces
one namespace as a single CAS update; namespaces are limited to 64 KiB and the
combined extension map to 256 KiB. Successful writes publish a session
invalidation advisory so attached clients can reload authoritative state.
