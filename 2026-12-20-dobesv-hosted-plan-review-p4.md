# Hosted plan review with capability links, and NATS token auth for hosted harnx-review

**Summary:** Enable plan review in hosted harnx-review via per-review capability tokens (GitHub sign-in still required), and support NATS token auth in hosted mode (#3576).

## Tasks

- [x] **T1: OAuth mode connects through HARNX_NATS_*** (`completed`) — Hosted mode uses `NatsEndpoint::from_env()` + `resolved_replicas()`; `nats_*` keys removed from `AuthConfig` with targeted legacy error; shared fixed connect error in `src/nats.rs`; token-broker process tests replace `.creds` test; docs and `.changeset/review-hosted-nats-env.md` updated.
- [x] **T2: Remove the machine API** (`completed`) — Machine API routes and `MachineGrant` removed; `machines` key rejected with targeted error (`machine_grants_get_the_targeted_error_from_load`); tests migrated to agent `reviews` tools via `tests/support/review_agent.rs`; packaged fixture gained `POST /__fixture/agent`; docs and `.changeset/review-remove-machine-api.md` updated.
- [x] **T3: Unified cache location, no owner lock** (`completed`) — Shared cache root resolution (`--cache-root`, else `dirs::cache_dir()/harnx-review`, else per-uid temp); removed `Ownership`, `lock_root`, `.owner.lock`, `Service::new_shared`, and `--local-cache-base`; docs and `.changeset/review-unified-cache-root.md` updated.
- [x] **T4: Mode inference and CLI cleanup** (`completed`) — Mode inferred from `--auth-config`; `--addr` requires `--auth-config`; `--local-mode`, `--harnx-tools`, and `DenyAccess` removed; Pantheon `reviews.yaml`, docs, and changesets updated.
- [x] **T5: One runtime, one router, one security layer** (`completed`) — Unified `Runtime`, `AccessMode`, `Bounds`, and multi-listener supervision in `tools/server.rs`; shared security headers and bounds on all routes; `LocalAccess` returns `RepoAccess::Proven`.
- [x] **T6: Capability-token plan review + attachment origin** (`completed`) — Capability tokens, `PlanAccess`, dedicated attachment listener (`--attachment-base`, `--attachment-addr`), `PLAN_PAGE_CSP` update, `SameOriginFraming` removal, `reviews_link_plan` trace exclusion, review-web token/href handling, and e2e/integration tests.
- [x] **T7: Rewrite deployment guide for tool server on shared NATS** (`completed`) — Rewrote `docs/deployment/review.md` and related docs for shared NATS, added restricted-user permission integration test + doc drift test, refused colon in base paths, fixed deferred phase-3 items, and reconciled runtime constraints in repo docs.

## Plan Overview

harnx-review currently behaves like two products. Local mode is a per-worker, loopback-only tool server on the agents' NATS. Hosted mode is a standalone multi-user web service with its own NATS settings in `auth.json`, an optional tool server, a machine HTTP API, and no plan review. When deployed to Kubernetes (which forces hosted mode), agents reported "plan reviews are only supported in local mode", and the server could not authenticate to token-protected NATS (#3576).

This plan drops the standalone design. harnx-review is always a harnx tool server on the same NATS as its clients, configured through `HARNX_NATS_*`. The only remaining difference between modes is browser access: **local** (no `--auth-config`: loopback, random port, identity from the GitHub PAT) versus **OAuth** (`--auth-config` given: GitHub OAuth sessions, optional `--addr`/`--public-base`, PAT or GitHub App). Plan review works in both modes. Links carry a per-review capability token; in OAuth mode reviewers must also be signed in with GitHub. Plan attachments (HTML mockups and images) move to a second listener with its own origin, so a mockup's scripts can never run on the review origin.

### Issues
- https://github.com/dobesv/harnx/issues/3517 (Plan review tooling; phase 3 completes it)
- https://github.com/dobesv/harnx/issues/3576 (Hosted harnx-review cannot authenticate to token-protected NATS)

### Goals and Non-Goals
Goals:
- **G1 NATS consistency (#3576).** Both modes connect with `harnx_nats_common::NatsEndpoint::from_env()` (`HARNX_NATS_URL`, `HARNX_NATS_TOKEN`, `HARNX_NATS_TLS`, `HARNX_NATS_TLS_CERT`, `HARNX_NATS_TLS_KEY`, `HARNX_NATS_TLS_CA`, `HARNX_NATS_REPLICAS`, `HARNX_NATS_IGNORE_DISCOVERED_SERVERS`). `nats_*` fields and `nats_credentials_file` leave `auth.json`. Against `nats-server -js -p <port> --auth test123`, OAuth mode with `HARNX_NATS_TOKEN=test123` starts and `/healthz` returns 200; a wrong token exits non-zero within 15s without printing the token or URL userinfo.
- **G2 Remove standalone leftovers.** No `--harnx-tools` flag, no `DenyAccess` 401-everything server, no machine HTTP API (`/api/machine/*`, `MachineGrant`, `machines` in auth config).
- **G3 Mode inference.** No `--local-mode` / `HARNX_REVIEW_LOCAL_MODE`. `--auth-config` (or `HARNX_REVIEW_AUTH_CONFIG`) present → OAuth mode; absent → local mode. `--addr` (`HARNX_REVIEW_ADDR`) requires an auth config; local mode binds `127.0.0.1:0`. Auth config alone defaults to `127.0.0.1:8086`. Local mode refuses `--public-base` and GitHub App credentials.
- **G4 One cache model.** Cache root = `--cache-root` if given, else `dirs::cache_dir()/harnx-review`, else per-uid temp fallback, in both modes. Startup owner lock (`.owner.lock`, `Ownership`) deleted; per-repo cooperative locks unchanged; `--local-cache-base` removed.
- **G5 One runtime.** One startup pipeline, one router builder, one outer bounds/security layer around every route in both modes. Access mode supplies auth check, readiness, `/api/auth/session`, OAuth `/auth/*` routes, and `auth_required`.
- **G6 Plan review in OAuth mode (#3517).** `reviews_link_plan` works in OAuth mode. Returned URL carries a capability token; OAuth mode still requires GitHub sign-in so comments attribute to `@login`.
- **G8 Attachment origin.** Plan attachments are served only by a dedicated attachment listener whose origin differs from the review origin, in both modes (no SPA shell, API, auth routes, sessions, or cookies).
  - Local: second listener on same loopback IP, random port (`127.0.0.1:Q`), exact Host check.
  - OAuth: `--attachment-base` / `HARNX_REVIEW_ATTACHMENT_BASE` and `--attachment-addr` / `HARNX_REVIEW_ATTACHMENT_ADDR` (default `127.0.0.1:8087`). Attachment host must differ from `--public-base` host. Without `--attachment-base`: warn at startup, don't bind attachment listener, show attachments as unavailable.
  - Access to attachment URL is authorized by plan-scoped path credential alone (D10, D12); no GitHub sign-in on attachment host.
- **G7 Docs.** Deployment docs describe harnx-review as a tool server on shared NATS, with Kubernetes example, worker recipe, and consolidated NATS permission list.

Non-goals:
- NG1: Git-backed plan source (#3518).
- NG2: Anonymous reviewers or new `ReviewAuthor` variant (`ReviewAuthor::Machine` stays for agent tool replies).
- NG3: `HARNX_NATS_TOKEN_FILE`, auth-config token field, NATS credentials-file (JWT/nkey), tokens in NATS URLs.
- NG4: Merging `RequestGuard` and OAuth session checks into one guard; GitHub App or non-loopback in local mode.
- NG5: Deprecation aliases for removed flags/fields (removed `auth.json` keys get targeted errors).
- NG6: Per-plan access rules tied to harnx session ownership.
- NG7: Migrating review/OAuth state from a separate standalone NATS.
- NG8: Changing comment visibility or ownership rules.
- NG9: `allow-same-origin` for mockups, per-plan subdomains, time-limited attachment credentials, Host-based dispatch on one listener, or new previewable types (SVG/markdown/text/PDF keep returning 415).
- NG10: Changing agent convention that visuals are self-contained HTML.

### Decisions and Design
User decisions:
- D1: Capability links authorize plan review.
- D2: OAuth mode still requires GitHub sign-in on top of the link.
- D3: NATS configured via `HARNX_NATS_*` via `NatsEndpoint::from_env()`; credentials-file auth dropped.
- D4: Standalone operation abandoned; harnx-review is always a tool server on clients' NATS.
- D5: Remove the machine API.
- D6: Merge startup, router, and middleware paths in this plan.
- D7: Drop `--local-mode`; mode follows auth config; `--addr` requires auth config, not vice versa.
- D8: Link plan to #3517 and address #3576.
- D9: Serve plan attachments from a separate origin (dedicated listener) in both modes.
- D10: Path-prefix attachment credential covering all of a plan's attachments so relative sibling links work.
- D11: Keep HTML sandbox without `allow-same-origin` for now.
- D12: Attachment host doesn't require GitHub sign-in; leaked attachment URL exposes that plan's attachments until review generation expires.
- D13: OAuth mode without `--attachment-base` starts with a warning; attachments show as unavailable.

Agent design choices:
- **A1 Capability token.** Created with `auth::secrets::random_secret()` on new plan-review generation in `open_document` (legacy docs backfilled via `mutate_changed` CAS). Stored on `ReviewDoc` as `#[serde(default, skip_serializing_if = "Option::is_none")]`, excluded from API projections/feedback/delivery. Returned only by `reviews_link_plan` as `<public_base>plans/<encoded plan_url>?token=<t>`. Browser API calls send `X-Review-Token`.
- **A2 Attachment origin and plan-scoped path credential.** Flow diagram: [Review origin vs attachment origin: listeners, checks and outcomes](visual-4b8ae16fb389f825c92b7731e885276a4235b94a7ee3b3cc08112c3b82f0a5a4.html).
  - Credential: `cred = base64url_nopad(sha256("harnx-review-attachments:" || token))`, compared with `constant_eq`.
  - URL: `<attachment_base>plans/<encoded plan_url>/<cred>/<kind>/<cid path>`, matching raw percent-encoded path and splitting on literal `/`, rebuilding canonical `cid:media:` via `CidUrl::kv_key()` and `NatsPlanSource::linked_attachment`.
  - Outcomes in order: uniform 404 (unlinked plan, doc without token, bad/stale credential, malformed/non-media CID, unreferenced CID, missing object); 503 store/attachment unavailable; 413 oversized; 415 non-previewable MIME; 200 with A5 headers.
  - Projection keeps `AttachmentView` states, adds `href` for previewable attachments and plan-level `attachments_enabled: bool`. `PLAN_PAGE_CSP` adds exact attachment origin to `img-src` when enabled.
  - Listener supervised alongside review listener; `GET`/`HEAD` only; headers `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Cache-Control: private, no-store`, no `Set-Cookie`/CORS/`Cross-Origin-Resource-Policy: same-origin`. Old `{prefix}/api/plans/{plan}/attachment` deleted (404).
- **A3 Token checked in both modes.**
- **A4 Check order and status matrix.** `GET /plans/<plan>` always serves the content-free SPA shell. API checks: (1) outer bounds (URL limit, semaphore, 504 deadline), (2) mode auth inserting request-scoped `VerifiedBrowser`, (3) plan lookup + token check (else uniform 404 `not_found`), (4) generation check (404 on mismatch, 410 `review_gone` on concurrent recreation), (5) plan source error mapping.
- **A5 Attachment content headers.** HTML: `Content-Security-Policy: sandbox allow-scripts allow-popups allow-forms; frame-ancestors 'none'`. Raster images: `IMAGE_PREVIEW_CSP` minus `frame-ancestors 'self'`.
- **A6 Unified headers.** Review listener (both modes): `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY`, `Cache-Control: no-store`, `nosniff`. `SameOriginFraming` deleted in T6.
- **A7 Plan source.** Lazy `NatsPlanSource` always constructed; one best-effort startup probe of `harnx_plans` and `harnx_attachments` warns on failure without blocking or latching.
- **A8 Removed `auth.json` keys.** `nats_*` and `machines` fail startup with targeted migration messages.
- **A9 `LocalAccess` returns `RepoAccess::Proven`.**
- **A10 Public base.** `--public-base` if given, else `http://<bound addr>/` (loopback only).
- **A11 Startup order.** Parse config → bind review/attachment listeners → connect NATS → build access mode → open Service, ReviewStore, plan source, ReviewTools, Delivery → build router.
- **A12** `AUTH_RECHECK_SECONDS` moves to `ReviewPolicy::MAX_AUTH_INTERVAL`.
- **A13** Hosted `Backend::PatFile` keeps re-reading on use; local keeps read-once.
- **A14 Ingress logging.** Document query-string stripping on review host and disabling/redacting path logs on attachment host.
- **A15 Rollout and rollback.** Coupled binary/assets; rollback drains writers and redeploys previous image/config.

### Shared Interfaces (T5 → T6)
- `AccessMode` (`Local(Arc<LocalAccess>)` / `OAuth(Arc<Auth>)`) supplies auth middleware inserting request-scoped `VerifiedBrowser`, readiness hook, `/api/auth/session`, OAuth `/auth/*` routes, and `auth_required`.
- `PlanAccess` (`src/reviews/api/plan/access.rs`) checks `X-Review-Token` (constant-time) and generation after the outer auth layer verifies `VerifiedBrowser`.
- Listener building blocks: multi-listener supervision (`tools/server.rs::serve_with_http`), reusable `Bounds` layer, and exact `HostCheck`.

## Decisions and learnings

- **Flow diagram:** [Review origin vs attachment origin](visual-4b8ae16fb389f825c92b7731e885276a4235b94a7ee3b3cc08112c3b82f0a5a4.html)
- **Repository findings:** `async-nats` 0.53 ignores URL userinfo; `NatsEndpoint` `Debug` includes token so errors must never format it; `SameOriginFraming` is dead weight once attachments move off the review origin; local API routes previously bypassed `http::router` bounds (#9a); `packages/pantheon/README.md` claim about user config overriding package tool servers by name is stale (`loader_split.rs` doesn't dedupe).
- **Repo conventions:** Never run bare `cargo test` (`cargo xtask test` / `cargo nextest run`); changesets in `.changeset/*.md` use bare `knope` keys; `review-web/` checks run from `review-web/` (`tsc -b`, `oxlint`, `vitest run`, `pnpm build`, `umask 0002 && pnpm test:e2e`).
- **T1 (NATS env):** `AuthOptions` gained `replicas: usize`; `AuthConfig::load` checks `LEGACY_NATS_KEYS` before `from_value` for targeted errors. Dropped `[1,3,5]` replica restriction and `nkeys` dep. Shared `src/nats.rs::connect` emits fixed errors. (`PROTOC=/usr/bin/protoc` needed on `noexec` mounts.)
- **T2 (Machine API removal):** Added `tests/support/review_agent.rs::ReviewAgent` invoking real `ReviewTools` initialized with the fixture's `ReviewPolicy`. Packaged fixture exposes `POST /__fixture/agent`. Removed 64 KiB `read_machine_feedback`; all feedback reads page at 32 KiB. `check_mutation(auth, headers)` dropped its path parameter.
- **T3 (Unified cache root):** `config::default_cache_root()` resolves `dirs::cache_dir()/harnx-review` or per-uid `<temp>/harnx-review-<uid>`. Removed `Ownership`, `lock_root`, `.owner.lock`, `Service::new_shared`, `--local-cache-base`, and `CacheLocation`. Per-repo `flock` locks unchanged.
- **T4 (Mode inference):** `Cli.addr` is `Option<SocketAddr>` with `requires = "auth_config"`; free function `config::oauth_addr(&Cli)` avoids `srp_struct`. `main::run` dispatches on `auth_config.is_some()`. `ReviewPolicy::MAX_AUTH_INTERVAL` (30s) replaces `Auth::stream_recheck_interval`. `DenyAccess` replaced by test-only `fixtures::DenyFixture`.
- **T5 (One runtime & router):** Unified `RuntimeSettings`/`Runtime::start` (`src/runtime.rs`, `src/runtime/cli.rs`), `AccessMode` (`src/access.rs`) inserting `VerifiedBrowser`, `Bounds` + `HostCheck` (`src/listener.rs`), and multi-listener supervision (`tools/server.rs::serve_with_http`). Deleted `startup.rs`, `local/routes.rs`, `local/settings.rs`, and `LocalRuntime`. `validate_public_base` accepts all `127.0.0.0/8` loopback IPs; Unix temp fallback `harnx-review-<uid>` created `0700` with owner/mode validation; listener/tool panics cancel siblings via `stop.drop_guard()`; local writes reject duplicate `x-csrf-token` headers.
- **T6 (Hosted plan review & attachment origin):** `PlanAccess` enforces `X-Review-Token` and generation; `AttachmentState` and `runtime/attachments.rs` run the separate attachment listener (`<base_path>healthz`, `503 attachment_unavailable` on byte-read failures, `hide(env = true)` on `attachment_base`). `reviews_link_plan` is excluded from trace capture (`BUILTIN_EXCLUDED_SUFFIXES`). `ReviewTarget.token` is browser-only; feedback/delivery omit tokens. `review-web` keeps `?token=` across OAuth login, sends `X-Review-Token`, queues initial loads during 429 cooldown, clears state on token change, uses server `href`, and removes the local badge. Packaged e2e proves cross-origin image load and HTML sandbox isolation.
- **T7 (Deployment guide, permission tests, and doc maintenance):**
  - Restricted NATS permission test (`crates/harnx-review/tests/it/data/nats-permissions.conf` + `local_mode::permissions::harnx_review_works_with_the_documented_nats_permissions`) proves registration, discovery, `reviews_link_plan`, attachment read, comment, Submit, session-log delivery, and `cluster.east.sessions.notify` wake under a restricted user; `documented_permissions_match_the_test_config` parses the `HARNX_REVIEW_PERMISSIONS` map in `docs/deployment/review.md` and fails on drift (mapped via `.config/affected.toml`).
  - `harnx-review` authenticates to NATS by token or client cert (`HARNX_NATS_TLS_CERT`/`KEY`); restricted per-user ACLs require listener-wide mTLS + `verify_and_map`, documented in `docs/deployment/review.md` and `docs/nats/setup.md`. `healthz` shares the 32-request cap (liveness probe tuned accordingly).
  - Refuses `:` in `--public-base` / `--attachment-base` paths at startup instead of panicking during route registration (`.changeset/review-base-path-colon.md`), fixes `state-api.md` error wording, `view.rs` `InvalidUrl` diagnostic, and `nats_auth/attachments.rs` port binding.
  - Reconciled durable docs (`crates/harnx-review/README.md` listener supervision contract, `harnx-nats-common` + `docs/development/nats.md` `NatsEndpoint` `{:?}` secret guard, `AGENTS.md`/`releases.md` immutable released changelogs, `docs/AGENTS.md` executable permission block).
