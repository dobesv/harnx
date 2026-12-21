# harnx-serve: serve attachment views/previews on a separate origin

**Summary:** Optional separate attachment origin for `harnx-serve`: primary `/v1/cid` preview of non-allowlisted types 303-redirects to a short-lived HMAC-signed URL on a second listener.

**Branch:** `dobesv/harnx-serve-serve-up-attachment-views-previews-o`  
**Issue:** https://github.com/dobesv/harnx/issues/3577

## Overview

`harnx-serve` opens HTML attachment previews (`GET /v1/cid/<cid>?preview=2`) inline on its own origin with no CSP, so agent-written JavaScript runs with access to the main origin's cookies, its `localStorage`, and the `/v1/agents` API. Operators get a new, optional setting: a second hostname (the "attachment base") served by a second listener.

When the setting is configured, a preview request on the primary origin works like this:
1. `harnx-serve` authorizes the request exactly as it does today.
2. If the content type isn't on a known-safe allowlist, it redirects to a short-lived, HMAC-signed URL on the attachment origin.
3. The attachment listener checks the signature and serves the bytes, without the primary origin's cookies or storage.

Without the setting, nothing changes.

## Goals and Non-Goals

### Goals
- **R1. Opt-in.** A separate attachment origin can be configured through three new settings: an attachment base URL, a listen address, and a signing secret. With no base configured, all `/v1/cid` behaviour stays exactly as it is today (D7).
- **R2. Redirect for previews of non-allowlisted types.** With a base configured, `GET /v1/cid/<cid>?preview` or `?preview=2` on the primary origin first runs existing authorization (`prepare_request` identity check and `can_access_cid` when access rules are on). If the blob's base MIME type is not on the safe allowlist (R4), it answers `303 See Other` with `Location: <attachment-base>v1/cid/<exp>/<sig>/<encoded-cid>`. Denied or missing CIDs keep today's 401/404 responses, and no URL is minted for them (D3).
- **R3. Short-lived signed credential.** The token is a timestamp plus an HMAC over the timestamp and CID, keyed by the operator-supplied secret, valid for 10 minutes (D4).
  - When a token has a valid signature but has expired, the listener responds `303 See Other` to `<normalized-public-url>/v1/cid/<encoded-cid>?preview=refresh` (preserving any path prefix from `normalize_public_url`), with the R5 headers. Only a server with an attachment origin treats `?preview=refresh` as a preview; any other server fails closed with a sandboxed download. The primary origin then re-authorizes the user and mints a fresh link, so reloading an open attachment tab keeps working (D9).
  - Tampered or malformed tokens get a uniform 404.
- **R4. Known-safe allowlist.** These types are never redirected and keep today's primary-origin responses:
  - raster images `image/png`, `image/jpeg`, `image/gif`, and `image/webp`
  - every `text/*` type except `text/html`
  - `application/json`, `application/ld+json`, `application/xml`, `application/yaml`, `application/x-yaml`, and `application/toml`
  Every other type redirects on preview, including `text/html`, `image/svg+xml`, `application/pdf`, `application/octet-stream`, and anything unknown (D5).
- **R5. Attachment listener.** Serves the original bytes with the stored `Content-Type` and `Content-Disposition: inline`, without a CSP sandbox, so JS and `localStorage` work for HTML mockups. Every response from this listener carries (D8):
  - `Content-Security-Policy: frame-ancestors 'none'`
  - `X-Frame-Options: DENY`
  - `Referrer-Policy: no-referrer`
  - `X-Content-Type-Options: nosniff`
  - `Cache-Control: private, no-store`
  It serves nothing else: no `/v1/agents`, no web assets, and no CORS headers.
- **R6. Shared secret.** The signing secret comes from an environment variable or a mounted file, shared across all replicas (D6).

### Non-Goals
- Changing behaviour when no base is configured (no new CSP, no startup error, no forced migration).
- Web UI changes (links already point at `/v1/cid/...?preview=2` on the primary origin).
- Changing non-preview `/v1/cid` requests or the session image route `GET /v1/agents/:a/sessions/:s/attachments/:cid`.
- Relative or `/v1/cid/...` sub-resource references inside an HTML attachment (accepted limitation).
- Configurable token lifetime, multiple attachment bases, per-attachment subdomains, iframe/wrapper viewers, or NATS-stored keys.
- Extracting shared code with `harnx-review`.

## Design Summary

- **Redirect only on `?preview` requests**, returning `303 See Other` with `Cache-Control: private, no-store` and `Referrer-Policy: no-referrer` in both rules-on and rules-off modes.
- **URL and token format:** `<base>v1/cid/<exp>/<sig>/<encoded-cid>`, where `<exp>` is canonical decimal Unix seconds and `<sig>` is unpadded base64url of `HMAC-SHA256(secret, "harnx-serve-attachment-v1\n" + exp + "\n" + cid)`. Verification checks the signature in constant time (`Mac::verify_slice`) before checking `now > exp`.
- **Settings:**
  - `serve_attachment_base` / `HARNX_SERVE_ATTACHMENT_BASE` / `--attachment-base`
  - `serve_attachment_addr` / `HARNX_SERVE_ATTACHMENT_ADDR` / `--attachment-addr` (default `127.0.0.1:8001`)
  - `HARNX_SERVE_ATTACHMENT_SECRET` or `HARNX_SERVE_ATTACHMENT_SECRET_FILE` / `--attachment-secret-file`
- **Startup validation:** rejects partial config (addr or secret without base; base without secret; direct secret + secret file; secret < 32 bytes after trim or containing control chars; unreadable or > 4 KiB secret file; base without `serve_public_url`; non-HTTPS non-loopback base; credentials/query/fragment/wildcard/`%`; non-root base path; base hostname matching `serve_public_url` hostname case-insensitively).
- **Host check and isolation:** attachment requests route outside `Server::handle` with no CORS, Host/authority validation against the configured base hostname (port ignored), `GET`/`HEAD` only (`405` + `Allow: GET, HEAD`), and redacted logging (`/v1/cid/<redacted>`, fixed message without CID on blob-resolution failure).

## Tasks

- [x] **T1: Attachment-origin settings, secret loading and startup validation** (`completed`)
  - Added `serve_attachment_base` and `serve_attachment_addr` to `ConfigData`, `load_serve_envs`, and `harnx-serve` CLI (`AttachmentFlags`).
  - Implemented `AttachmentOrigin` (`crates/harnx-serve/src/attachment_origin.rs`) with base validation, secret loading, startup validation, `sign`, and `verify`.
  - Added unit and precedence tests in `attachment_origin_tests.rs`, `env_split.rs`, and `bin/harnx-serve.rs`.
- [x] **T2: Primary-origin redirect and attachment listener** (`completed`)
  - Added `preview_allowed_on_primary` and the `?preview`/`?preview=2`/`?preview=refresh` `303` redirect in `crates/harnx-serve/src/cid.rs`.
  - Added `attachment_origin/listener.rs` and `listener/signed_path.rs` for Host checks, path parsing, signature/expiry checks, `refresh_url` bounce, and R5 headers.
  - Wired dual-listener accept/shutdown in `Server::run_with_attachments` (`crates/harnx-serve/src/lib.rs`) with `Attachments:` startup line.
  - Added in-process route tests (`attachment_route_tests.rs`) and subprocess NATS integration test (`tests/it/access_cid.rs`).
- [x] **T3: Documentation and changeset** (`completed`)
  - Documented flags, env vars, domain/cookie isolation, ingress Host forwarding, access-log disabling/redaction, TLS Ingress setup, rollout/rollback order, shared-host setup with `harnx-review`, NTP sync, and cache caveats in `docs/environment-variables.md`, `docs/deployment/serve.md`, `docs/deployment/web-assets.md`, `docs/cli/usage.md`, `crates/harnx-serve/docs/sessions.md`, and `crates/harnx-serve/docs/setup.md`.
  - Added `.changeset/serve-separate-attachment-origin.md`.

## Decisions and learnings

- **User decisions (D1–D9):**
  - Path-based HMAC credential minted by `harnx-serve` after primary authorization on `?preview` requests for non-allowlisted types (`D1`, `D3`, `D4`, `D5`); `oauth2-proxy` on the attachment host is optional defense in depth only.
  - Secret provided via env var or mounted file shared by replicas (`D6`).
  - Opt-in only; behaviour without `serve_attachment_base` stays unchanged (`D7`).
  - No CSP sandbox on the attachment listener so mockups can run JS and use storage; strict framing/referrer/caching headers applied (`D8`).
  - Validly signed expired tokens `303`-redirect back to `<normalized-public-url>/v1/cid/<encoded-cid>?preview=refresh` so reloading open tabs keeps working (`D9`).
  - `serve_attachment_base` remains root-only (`/`). Sharing an attachment hostname with `harnx-review` puts a path prefix on `harnx-review` and routes `/v1/cid/` and the `harnx-review` prefix at ingress.
- **PR #3593 review fixes:**
  - **Fail-closed refresh (`?preview=refresh`):** Expired-link bounce uses `attachment_origin::REFRESH_QUERY` (`preview=refresh`) instead of `preview=2`. `cid.rs` treats `preview=refresh` as a preview only when `self.attachment_origin.is_some()`, so an unconfigured replica or older binary serves a sandboxed download instead of primary-origin inline HTML during mixed rollout/rollback. Covered by `attachment_refresh_query_fails_closed_without_an_origin`.
  - **Redacted listener error log:** Blob-resolution failure on the attachment listener logs a fixed message (`attachments: blob resolution failed`) without the underlying error, avoiding CID leaks.
  - **Deployment docs:** Put the attachment host on a separate `Ingress` with `nginx.ingress.kubernetes.io/enable-access-log: "false"` (so the primary Ingress keeps access logs), added `spec.tls` blocks (noting external TLS termination as an alternative), and documented rollout/rollback order.
- **Implementation notes:**
  - `AttachmentClock::{System, Manual}` (`AttachmentOrigin::with_clock`) allows deterministic expiry/refresh tests without sleeping.
  - `Config::serve_attachment_addr` is implemented as `harnx_runtime::config::serve_attachment_addr(&ConfigData)` and `run_with_shutdown_config` groups `AccessConfig { rules, attachment_secret_file }` to keep quality metrics clean.
  - Existing `cid_route_tests.rs` was kept unmodified as D7 regression evidence; new in-process tests live in `attachment_route_tests.rs` (registered in `.config/nextest.toml` broker overrides for both `default` and `ci` profiles).
  - `crates/harnx-serve/AGENTS.md` documents the listener-isolation, fail-closed ordering, root-only base, and test-hook invariants.
- **Verification summary:**
  - T1 verification: `179/179` targeted tests passed, `cargo fmt --all -- --check` clean, `cargo clippy` clean.
  - T2 verification: `128/128` targeted tests passed (`access_nats_cid|cid_route_tests|attachment`), `cargo fmt` and `cargo clippy` clean, `0` new rustqual findings.
  - T3 verification: verified flags against `harnx-serve --help`, `scripts/check_changesets.py` passed (`Changesets OK.`), and relative markdown links/anchors verified.
  - PR #3593 review follow-up verification: build, fmt, clippy `-D warnings` clean, `nextest -p harnx-serve` `940/940` passed, quality `0` added, changesets OK.
