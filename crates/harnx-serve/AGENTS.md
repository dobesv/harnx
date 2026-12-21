# HTTP frontend guidance

Use the [server reference index](README.md) for endpoint and deployment contracts.

- Caller identity, session claims, ownership, and deletion:
  [identity and storage](../../docs/development/identity-and-storage.md).
- Durable state, advisory wake-ups, state derivation, and attach/follow memory bounds:
  [sessions](../../docs/development/sessions.md), [HTTP contracts](../../docs/development/web.md), [observer memory](../../docs/development/observer-memory.md).
- History, think tags, and compaction snapshots:
  [rendering](../../docs/development/rendering.md).
- Tool and sub-agent progress projection:
  [progress](../../docs/development/progress.md).

Loopback HTTP tests must disable ambient proxies; see [testing](../../docs/development/testing.md#http-test-clients-and-proxy-environments).

## Attachment-origin invariants

- **Listener isolation (`src/lib.rs`, `src/attachment_origin/`):** `Server::run_with_attachments` routes attachment-listener connections directly to `attachment_origin::serve`, bypassing `Server::handle` so the attachment listener never runs primary identity checks or `set_cors_header`. Both listeners bind before readiness flips and share one accept loop and drain timeout; keep signed paths out of logs (`/v1/cid/<redacted>`) and metrics (`attachments:/v1/cid/*`).
- **Fail-closed token minting and verification (`src/cid.rs`, `src/attachment_origin.rs`, `src/attachment_origin/listener/signed_path.rs`):** Primary `GET /v1/cid/*` runs `can_access_cid` and `harnx_blob_store::resolve` before `preview_allowed_on_primary` redirects to `AttachmentOrigin::signed_url`, so denied or missing CIDs return `404` without minting a token. On the attachment listener, `host_matches` rejects missing hosts, multiple `Host` headers, userinfo `@`, and mismatched `:authority`/`Host` hostnames (ignoring port), and `AttachmentOrigin::verify` checks the constant-time HMAC signature (over canonical decimal `exp`) before expiry so tampered expired links return `404` (`Verdict::Invalid`) instead of redirecting back to `serve_public_url`.
- **Root-only base:** Keep `serve_attachment_base` root-only (`/`). Sharing an attachment hostname with `harnx-review` puts a path prefix on `harnx-review`'s `--attachment-base` and routes paths at ingress rather than adding prefix support here.
- **Testing:** Use `AttachmentClock::Manual` (`AttachmentOrigin::with_clock`) to test expiry and refresh without sleeping. New broker-backed test modules whose names do not match `test(/nats/)` (such as `attachment_route_tests`) must be added to the broker override filter in both `default` and `ci` profiles in `.config/nextest.toml` (see [testing](../../docs/development/testing.md#broker-backed-tests-and-wall-clock-margins)).
