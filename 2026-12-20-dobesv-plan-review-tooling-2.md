# Hosted plan review with capability links, and NATS token auth for hosted harnx-review

> Enable plan review in hosted harnx-review via per-review capability tokens (GitHub sign-in still required), and support NATS token auth in hosted mode (#3576).

## Task Status

- [x] **T1: OAuth mode connects through HARNX_NATS_*** (`completed`, tags: `phase-1`)
  See Phase 1 / T1. Hosted mode uses `NatsEndpoint::from_env()` + `resolved_replicas()`; `nats_*` keys removed from `AuthConfig` with targeted legacy error; shared fixed connect message in `src/nats.rs`; token-broker process tests replace credentials test; docs + `.changeset/review-hosted-nats-env.md`. Build, fmt, clippy, xtask test, quality, changesets, and review-web e2e green.
- [ ] **T2: Remove the machine API** (`pending`, tags: `phase-2`) — See T2. Depends on T1.
- [ ] **T3: Unified cache location, no owner lock** (`pending`, tags: `phase-2`) — See T3. Depends on T1.
- [ ] **T4: Mode inference and CLI cleanup** (`pending`, tags: `phase-2`) — See T4. Depends on T2, T3.
- [ ] **T5: One runtime, one router, one security layer** (`pending`, tags: `phase-2`) — See T5. Depends on T4.
- [ ] **T6: Capability-token plan review + attachment origin** (`pending`, tags: `phase-3`) — See T6. Depends on T5.
- [ ] **T7: Rewrite deployment guide for tool server on shared NATS** (`pending`, tags: `phase-4`) — See T7. Depends on T1–T6.

## Summary
harnx-review currently behaves like two products. Local mode is a per-worker, loopback-only tool server on the agents' NATS. Hosted mode is a standalone multi-user web service with its own NATS settings in `auth.json`, an optional tool server, a machine HTTP API, and no plan review. When deployed to Kubernetes (which forces hosted mode), agents reported "plan reviews are only supported in local mode", and the server could not authenticate to token-protected NATS (#3576).

This plan drops the standalone design. harnx-review is always a harnx tool server on the same NATS as its clients, configured through the same `HARNX_NATS_*` variables as every other harnx NATS client. The only remaining difference between modes is browser access: **local** (no `--auth-config`: loopback, random port, identity from the GitHub PAT) versus **OAuth** (`--auth-config` given: GitHub OAuth sessions, optional `--addr`/`--public-base`, PAT or GitHub App). Plan review works in both modes. Links carry a per-review capability token; in OAuth mode reviewers must also be signed in with GitHub. Plan attachments (HTML mockups and images) move to a second listener with its own origin, so a mockup's scripts can never run on the review origin.

## Issue
- https://github.com/dobesv/harnx/issues/3517 (Plan review tooling; this completes it)
- https://github.com/dobesv/harnx/issues/3576 (Hosted harnx-review cannot authenticate to token-protected NATS)

## Goals and Non-Goals
Goals:
- **G1 NATS consistency (#3576).** Both modes connect with `harnx_nats_common::NatsEndpoint::from_env()` (`HARNX_NATS_URL`, `HARNX_NATS_TOKEN`, `HARNX_NATS_TLS`, `HARNX_NATS_TLS_CERT`, `HARNX_NATS_TLS_KEY`, `HARNX_NATS_TLS_CA`, `HARNX_NATS_REPLICAS`, `HARNX_NATS_IGNORE_DISCOVERED_SERVERS`). `nats_*` fields and `nats_credentials_file` leave `auth.json`. Against `nats-server -js -p <port> --auth <token>`, an OAuth-mode process with `HARNX_NATS_TOKEN=<token>` starts and `/healthz` returns 200. With a wrong token it exits non-zero within 15 seconds and prints neither the token nor URL userinfo.
- **G2 Remove standalone leftovers.** No `--harnx-tools` flag (tool server and feedback delivery always run), no `DenyAccess` 401-everything server, no machine HTTP API (`/api/machine/*`, `MachineGrant`, `machines` in auth config).
- **G3 Mode inference.** No `--local-mode` / `HARNX_REVIEW_LOCAL_MODE`. `--auth-config` (or `HARNX_REVIEW_AUTH_CONFIG`) present → OAuth mode; absent → local mode. `--addr` (or `HARNX_REVIEW_ADDR`) requires an auth config; local mode always binds `127.0.0.1:0`. Auth config does not require `--addr` (default stays `127.0.0.1:8086`). Local mode keeps refusing `--public-base` and GitHub App credentials.
- **G4 One cache model.** Cache root = `--cache-root` if given, else `dirs::cache_dir()/harnx-review`, else the per-uid temp fallback, in both modes. Startup owner lock (`.owner.lock`, `Ownership`) is deleted; per-repo cooperative locks are unchanged; `--local-cache-base` is removed.
- **G5 One runtime.** One startup pipeline, one router builder, one outer bounds/security layer around every route in both modes. Access mode supplies only the auth check, readiness, `/api/auth/session`, OAuth `/auth/*` routes and `auth_required`.
- **G6 Plan review in OAuth mode (#3517).** `reviews_link_plan` works in OAuth mode. Returned URL carries a capability token; holding it authorizes that plan review. OAuth mode still requires GitHub sign-in so comments attribute to `@login`.
- **G8 Attachment origin.** Plan attachments are served only by a dedicated attachment listener whose origin differs from the review origin, in both modes (no SPA shell, API, auth routes, sessions or cookies).
  - Local: second listener on the same loopback IP, random port (`127.0.0.1:Q`), exact Host check.
  - OAuth: `--attachment-base` / `HARNX_REVIEW_ATTACHMENT_BASE` and `--attachment-addr` / `HARNX_REVIEW_ATTACHMENT_ADDR` (default `127.0.0.1:8087`). Attachment base host must differ from `--public-base` host. Without `--attachment-base`, start with a warning, don't bind attachment listener, and show attachments as unavailable.
  - Access is authorized by a plan-scoped path credential alone (D10, D12); no GitHub sign-in on the attachment host.
- **G7 Docs.** Deployment docs describe harnx-review as a tool server on the shared NATS, with a Kubernetes example, worker-side recipe, and one consolidated NATS permission list.

Non-goals:
- NG1: Git-backed plan source (#3518).
- NG2: Anonymous reviewers or new `ReviewAuthor` variant (`ReviewAuthor::Machine` stays).
- NG3: `HARNX_NATS_TOKEN_FILE`, auth-config token field, JWT/nkey `.creds` files, tokens in NATS URLs.
- NG4: Merging `RequestGuard` and OAuth session checks into one guard; GitHub App or non-loopback in local mode.
- NG5: Deprecation aliases for removed flags/fields (removed `auth.json` keys get a targeted error).
- NG6: Per-plan access rules tied to harnx session ownership.
- NG7: Migrating review or OAuth state from a previously separate standalone NATS.
- NG8: Changing comment visibility or ownership rules.
- NG9: `allow-same-origin` for mockups, per-plan subdomains, time-limited credentials, Host-based dispatch on one listener, new previewable types (SVG/markdown/text/PDF keep 415).
- NG10: Changing agent convention that visuals are self-contained HTML.

### Repository Knowledge
Researched on `dobesv/plan-review-tooling-2` at `32a25f1b9` (`origin/main`).
- Mode selection: `--local-mode`/`HARNX_REVIEW_LOCAL_MODE` in `crates/harnx-review/src/config.rs`; `main.rs` (`run_local`) vs `startup.rs::configure`; local refusals in `local/settings.rs`.
- Hosted NATS: `auth/bootstrap.rs` built `NatsEndpoint` from `AuthConfig` with `..Default::default()` (token `None`); async-nats 0.53 ignores URL userinfo. Local mode already uses `NatsEndpoint::from_env()` + `resolved_replicas()`. Never `{:?}`-format `NatsEndpoint`.
- Hosted opens one NATS client (`startup.rs`) shared by `ReviewStore`, `Auth::open`, `ReviewTools`, `Registrations`, `Delivery`, and `tools/server.rs`.
- Plan gate: `http.rs` mounts `/plans/{plan}` only when local; `PlanReviewState.access` uses `LocalAccess`; hosted passes `ToolDeps { local: None, plans: None }` and returns `LOCAL_ONLY`.
- Store primitives (`reviews/store.rs`): `open_document` (16 retries) reuses live docs, deletes expired ones, or creates a new generation; `mutate`/`mutate_changed` check `require(target, generation)` (410 `review_gone`) and update `updated_at = now`.
- `NatsPlanSource` (`plan_source/nats.rs`) opens buckets lazily; attachment storage is best effort.
- Bug #9a: local `/api/reviews/*`, `/api/plans/*`, `/api/auth/session` were merged outside `http::router`'s `bounds` layer, skipping semaphore/64 KiB URL limit and returning 503 instead of 504 on timeout.
- Attachments: `GET {prefix}/api/plans/{plan}/attachment?url=<cid>` in `plan/view.rs`; HTML inline without CSP; images with `IMAGE_PREVIEW_CSP` + `SameOriginFraming`. `review-web` builds URLs via `planAttachmentUrl`.
- Hosted cookie `__Secure-harnx_review_<aud16>` is host-only (`Path=<public_base path>`, `HttpOnly`, `SameSite=Lax`, `Secure`); sibling subdomains could toss `Domain=<parent>` cookies.
- Logging: harnx-review has no `tracing`/`tower-http`/`log` and never logs request URIs or query strings.
- Tool discovery: workers launch tool servers only with `--manage-servers` (`should_start_tool_servers`), which assigns a private scope. Without it, `HARNX_SERVER_SCOPE` is required and workers use hosted servers (`____reviews` / `__reviews__reviews`).

### Decisions and Design
User decisions:
- D1 Capability links authorize plan review.
- D2 OAuth mode still requires GitHub sign-in on top of the link.
- D3 NATS configured via `HARNX_NATS_*` / `NatsEndpoint::from_env()`; `.creds` support dropped.
- D4 Standalone operation abandoned; harnx-review is always a tool server on the clients' NATS.
- D5 Remove the machine API.
- D6 Merge startup, router and middleware paths.
- D7 Drop `--local-mode`; mode follows `--auth-config`; `--addr` requires `--auth-config`.
- D8 Link plan to #3517 and address #3576.
- D9 Serve plan attachments from a separate origin (dedicated listener) in both modes.
- D10 Attachment credential is a path prefix covering all of the plan's attachments so relative sibling links work.
- D11 Keep HTML sandbox without `allow-same-origin`.
- D12 Attachment host requires no GitHub sign-in.
- D13 OAuth mode without `--attachment-base` starts with a warning; attachments show as unavailable.

Agent choices:
- **A1 Capability token.** Created with `auth::secrets::random_secret()` on new plan-review generations (backfilled on older docs via `mutate_changed`). Stored on `ReviewDoc` (`#[serde(default, skip_serializing_if = "Option::is_none")]`), excluded from API projections, `url`, `page_url`, feedback, and delivery messages. URL `<public_base>plans/<encoded plan_url>?token=<t>`; API calls send `X-Review-Token`.
- **A2 Attachment origin and plan-scoped path credential.** Flow diagram: [Review origin vs attachment origin: listeners, checks and outcomes](visual-4b8ae16fb389f825c92b7731e885276a4235b94a7ee3b3cc08112c3b82f0a5a4.html).
  - Credential: `base64url_nopad(sha256("harnx-review-attachments:" || token))`, compared with `constant_eq`.
  - URL: `<attachment_base>plans/<encoded plan_url>/<cred>/<kind>/<cid path>`. Raw percent-encoded path split on literal `/`, outer plan decoded once, canonical `cid:media:` rebuilt keeping `%2F` intact, resolved through `CidUrl::kv_key()` and `NatsPlanSource::linked_attachment`.
  - Outcomes: uniform 404 (unlinked/missing token/bad cred/malformed or non-media CID/unreferenced CID/missing object) -> 503 (store unavailable) -> 413 (oversized) -> 415 (non-previewable) -> 200 with A5 headers.
  - Projection keeps `AttachmentView` states, adds `href` for previewable items and `attachments_enabled: bool`; `review-web` deletes `planAttachmentUrl`.
  - `PLAN_PAGE_CSP` adds exact attachment origin to `img-src` when enabled.
  - Dedicated attachment listener supervised with review listener; 404 unknown paths, 405 non-GET/HEAD; `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Cache-Control: private, no-store`, no `Set-Cookie` / CORS / `CORP: same-origin`. Reuses outer bounds layer.
  - Local binds `<review IP>:0` with exact Host check (403 `host_rejected`); refuses `--attachment-base` / `--attachment-addr`. OAuth validates `--attachment-base` (host must differ from `--public-base`), defaults `--attachment-addr` to `127.0.0.1:8087`, warns if `--attachment-base` omitted. Deletes `{prefix}/api/plans/{plan}/attachment`.
- **A3–A4 Check order.** `GET /plans/<plan>` always serves the SPA shell. API checks: (1) outer bounds (URL length, semaphore, deadline), (2) mode auth (attaching verified `BrowserActor` extension), (3) `linked` + token check (404 `not_found` for missing/wrong token or unlinked doc), (4) generation match on mutations + `mutate` CAS (410 `review_gone`), (5) plan source error mapping.
- **A5 Attachment headers.** HTML: `Content-Security-Policy: sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'`. Images: `default-src 'none'; img-src 'self'; style-src 'unsafe-inline'; sandbox`.
- **A6 Unified headers.** Review listener (both modes): `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY`, `Cache-Control: no-store`, `nosniff`. Delete `SameOriginFraming`.
- **A7 Plan source.** Lazy `NatsPlanSource` always constructed; single best-effort startup probe of `harnx_plans` and `harnx_attachments` logs warning on failure without blocking or creating buckets.
- **A8 Removed `auth.json` keys.** `nats_*` and `machines` fail startup with targeted messages.
- **A9–A13.** `LocalAccess` returns `RepoAccess::Proven`; `--public-base` defaults to `http://<bound addr>/`; unified A11 startup order; `AUTH_RECHECK_SECONDS` moved to review policy; hosted `Backend::PatFile` keeps re-reading on use.
- **A14–A15.** Ingress access logs should strip query strings on the review host and disable/redact paths on the attachment host. Rollback follows `docs/deployment/review.md` downgrade runbook with a fresh private cache root.

Shared interfaces (T5 → T6): `AccessMode` (auth layer inserting verified `BrowserActor`, readiness, `/api/auth/session`, `/auth/*`, `auth_required`), `PlanAccess` (`read`, `write`, `attachment`, `attachment_href`), multi-listener supervision, outer bounds layer, exact-Host check, `AttachmentOrigin`.

## Prerequisites & Verification
- Rust toolchain, `PROTOC=/usr/bin/protoc` on `noexec` mounts, bubblewrap >= 0.5.0, `nats-server` 2.15.3, `pnpm` / Playwright Chromium / `git-http-backend`.
- Every task runs `cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test`, `cargo xtask quality`, `python3 scripts/check_changesets.py`, plus `review-web/` checks (`tsc -b`, `oxlint`, `vitest run`, `pnpm build`, `pnpm test:e2e`) when `review-web/` changes.

## Tasks
- **T1 (Phase 1): OAuth mode connects through `HARNX_NATS_*`** — Remove `nats_*` from `AuthConfig` (with targeted legacy-key errors), use `NatsEndpoint::from_env()` + `resolved_replicas()`, share fixed connect error in `src/nats.rs`, replace `.creds` test with `TokenBroker` (`nats-server --auth`), update docs and changeset.
- **T2 (Phase 2): Remove the machine API** — Delete `auth/machine.rs`, `reviews/api/machine.rs`, `api/machine/` CSRF exemption; add targeted `machines` error; migrate tests; keep `ReviewAuthor::Machine`.
- **T3 (Phase 2): Unified cache location, no owner lock** — Unify cache root (`--cache-root`, `dirs::cache_dir()/harnx-review`, per-uid temp); delete `Ownership`, `lock_root`, `.owner.lock`, `Service::new_shared`, `--local-cache-base`.
- **T4 (Phase 2): Mode inference and CLI cleanup** — Remove `--local-mode`, `--harnx-tools`, `DenyAccess`; infer mode from `--auth-config`; `--addr` requires `--auth-config`; update Pantheon `reviews.yaml`.
- **T5 (Phase 2): One runtime, one router, one security layer** — Multi-listener supervision, outer bounds layer, exact-Host check, `AccessMode`; unify startup (A11), router, bounds (#9a), headers; `LocalAccess` returns `RepoAccess::Proven`.
- **T6 (Phase 3): Capability-token plan review** — Dedicated attachment listener (A2/A5/A6) with `--attachment-base`/`--attachment-addr`, update `PLAN_PAGE_CSP`, delete `SameOriginFraming` and `/api/plans/{plan}/attachment`, capability tokens + `PlanAccess` + startup bucket probe, update `review-web` and Pantheon prompts.
- **T7 (Phase 4): Rewrite deployment guide** — Update `docs/deployment/review.md`, `docs/deployment/tools.md`, `docs/kubernetes-deployment.md`, `crates/harnx-review/README.md`, `packages/pantheon/README.md` with tested NATS permissions, worker scope recipe, Kubernetes manifests, and ingress/logging notes.

## Decisions and learnings

### User and review decisions
- Capability links authorize plan review while OAuth mode continues to require GitHub sign-in (D1, D2).
- NATS uses `HARNX_NATS_*` / `NatsEndpoint::from_env()` like all other harnx clients; `.creds` support is dropped (D3).
- Standalone mode is retired; machine API removed; startup/router/middleware merged; cache unified without `.owner.lock`; `--local-mode` dropped (D4–D7).
- Linked to #3517 and addresses #3576 (D8).
- Plan attachments use a dedicated attachment listener/origin with a plan-scoped path-prefix credential, sandboxed without `allow-same-origin`, no GitHub sign-in on attachment host, warning when OAuth has no `--attachment-base` (D9–D13). [Attachment origin flow diagram](visual-4b8ae16fb389f825c92b7731e885276a4235b94a7ee3b3cc08112c3b82f0a5a4.html).
- Momus review returned `[OKAY]` after three rounds (request-scoped `BrowserActor`, path-prefix attachment credentials, status matrix, generation fencing, lazy plan source, NATS identity `____reviews`, worker scope recipe, rollback notes, keeping hosted `Backend::PatFile` re-reading).

### Phase 1 (T1) implementation decisions & gotchas
- `AuthOptions` gained `replicas: usize` (manual `Default = 1`); startup passes `NatsEndpoint::from_env()?.resolved_replicas()` to store, tools, `NatsConnection`, and `AuthOptions`.
- Dropped the `[1, 3, 5]` replica restriction to match local mode and other harnx clients; JetStream validates replicas.
- `AuthConfig::load` parses JSON into `serde_json::Value` first and checks `LEGACY_NATS_KEYS` (all 8 `nats_*` keys) before `from_value` so legacy keys return the targeted error while other unknown keys keep "invalid review auth configuration".
- Shared `crates/harnx-review/src/nats.rs::connect` maps any error to a fixed message (no URL, token, or cause); local mode uses it too.
- Removed `.creds` support along with `auth/bootstrap.rs`, the `async-nats` `nkeys` feature, and the unused `nkeys` workspace dependency.
- Added `TokenBroker` (`tests/it/nats_auth/token_broker.rs`) using `nats-server --auth` with authenticated readiness and clean `HARNX_NATS_*` env handling.
- Build env note: `PROTOC=/usr/bin/protoc` avoids vendored `protoc` permission errors on `noexec` mounts.

### Codebase learnings for upcoming phases
- **Tool discovery (`crates/harnx-runtime`)**: Workers launch tool servers only when `--manage-servers` is on (`should_start_tool_servers`), assigning a private scope (`resolve_worker_scope`). Without `--manage-servers`, workers require `HARNX_SERVER_SCOPE` and discover hosted `harnx-review` (`__reviews__reviews`). `packages/pantheon/tool_servers/reviews.yaml` currently passes `--local-mode --addr 127.0.0.1:0` and sorts after `__reviews__reviews` (`pantheon__reviews__reviews`) if both share a scope.
- **Exact NATS permissions for hosted `harnx-review`**: read/write/watch on review and OAuth KV buckets (`harnx_review_documents`, `harnx_review_viewed`, `harnx_review_registrations`, `harnx_review_oauth_flows`, `harnx_review_browser_sessions`), `_INBOX.>` and `$JS.ACK.>`; tool registry/invocation KVs (`harnx_tool_registry`, `harnx_tool_invocations`) and subjects `harnx.v1.<scope>.tools.__reviews__reviews.>` + `control`; session delivery (`harnx_leases` read, `harnx_sessions` meta read + activity/admissions/runs/invocations write, session-log streams, `WORK_NOTIFY_<cluster>` / `LOCAL_WORK_NOTIFY_V2`); read-only `KV_harnx_plans` and `OBJ_harnx_attachments`.
- **Logging & CAS**: `crates/harnx-review` has no HTTP access logging. `ReviewStore::open_document` retries 16 times; `mutate`/`mutate_changed` enforce `require(target, generation)` (410 `review_gone`) and always update `updated_at = Utc::now()` when `apply` returns `true`.
- **Deferred to T7**: Kubernetes/prod token examples in `docs/deployment/review.md` must set `HARNX_NATS_TLS=true` (plus `HARNX_NATS_TLS_CA` for private CAs) rather than plaintext `HARNX_NATS_TOKEN`; optionally document that non-Unicode `HARNX_NATS_*` values fail startup.
