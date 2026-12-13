# Standalone GitHub diff review with NATS and waiter polling (#3304)

## Summary

Rust/Pierre review service (`harnx-review`), React/Pierre browser UI (`review-web/`), NATS KV shared commit-keyed annotations and live SSE updates, GitHub user OAuth repository verification, standalone agent helper/tools, and `wait_for_pr_stable` polling. No harnx session/runtime coupling or batch journal.

Issue: https://github.com/dobesv/harnx/issues/3304

## Architecture and Design

### Goals and Non-Goals

- **R1 URLs and comparisons:** `<public-base>/<owner>/<repo>/compare/<base>...<head>` with GitHub three-dot merge-base semantics, branch names with slashes, and immutable commit SHAs. Omitted base defaults to remote default branch. Assets, API routes, and links work at a configured reverse-proxy subpath or localhost port.
- **R2 Repository sources:** GitHub App installation credentials or PAT; on-demand full-object disk clone caches avoid per-file API requests. Configured existing local checkouts are used when explicitly enabled. Cloud reviews read pushed GitHub refs, never sandbox files. Optional `WORKTREE` comparison in a configured local checkout preserves uncommitted/untracked review without index changes.
- **R3 Shared comments:** File-level and old/new line-range annotations with quoted context and pinned comparison anchors. All saved comments (including unsubmitted) are readable by every repo-authorized user; same-user multi-device support, optimistic edit conflicts, replies, completion/reopen, and content-keyed viewed/collapse state.
- **R4 Readiness, not delivery:** Explicit `Submit` marks author-owned comment versions ready for agents without separating into an immutable batch journal or submission sequence. Agents read submitted state for repository + head commit SHA. Repeated reads on the same commit may return the same feedback.
- **R5 Agent workflow:** Extend `wait_for_pr_stable` before its no-PR gate while preserving existing GitHub exit conditions, JSONL progress/result separation, and user-message interruption. Provide standalone URL/list/reply/resolve client operations and bash-tool YAML wrappers, plus an executable cloud-bash route.
- **R6 Authentication/authorization:** Private mTLS/OAuth reverse proxy plus GitHub browser OAuth (`github-app` user auth or `oauth-app` login). Every browser user proves repository Contents-read access independently from backend App/PAT credentials before cached content or annotation access. Agents use separately scoped machine bearer keys (`reviews:read`, `reviews:reply`, `reviews:resolve`).
- **R7 NATS and live updates:** Shared durable NATS KV supports multiple replicas; KV watch drives authenticated HTTP SSE invalidations and authorized authoritative rereads. Browsers never connect to NATS.
- **R8 PR links:** Show view-PR link and state when an open PR exists; otherwise branch compare links to GitHub's prefilled open-PR page.
- **R9 Bounded operation:** Bounded records/outputs/cache/git processes; inactive review and auth expiry; idle clone eviction; packaging matching `harnx-serve`.

Non-goals: Crit fork/TUI; edits to harnx session/runtime admission/activation or worker envelopes; native NATS tool registration/MCP; sandbox port exposure; own git commit/push/squash or API PR creation; CI checks in review UI; cross-repository fork compares; durable event journal/CRDT; private saved drafts.

### Key Design Decisions (D1–D9)

- **D1 Layout:** Standalone `crates/harnx-review` axum HTTP service, separate `review-web/` React/Vite/`@pierre/diffs` app, executable Python HTTP helper (`packages/pantheon/scripts/harnx-review-client.py`) and thin YAML wrappers (`review_url`, `review_comments`, `review_reply`, `review_resolve`).
- **D2 Git and immutable content:** Configured `github.com` repos only; argument-safe subprocesses with askpass/env credentials (never in URLs/argv/logs), hooks/external diff/submodules disabled. Per-replica bare cache with active-handle locks, atomic clone publication, 7-day idle eviction, 30s fetch throttle, and private `0o700` cache root creation/ancestor verification. Configured `--local-repo`/`--local-root` only in `configured-local` mode. Pinned blob reads and 1 MiB file cap.
- **D3 State and Submit:** Logical review key is immutable GitHub repository ID + head commit SHA (`WORKTREE` uses an ephemeral local identity). Bounded NATS KV `ReviewDoc` (`<=512 KiB`, `<=300` comments, `<=16 KiB` body/reply, 30d inactive expiry with random retention generation). CAS mutations return `409` on conflict. Editing/deleting a comment in an author's ready state or adding new feedback clears that author's readiness until resubmission; replies/completion do not. Empty explicit approval supported. Viewed state is keyed by GitHub user + generation + comparison context/blob IDs.
- **D4 Auth boundaries:** Reverse proxy mTLS/OAuth strips identity headers; backend not publicly exposed around it. Browser OAuth uses PKCE + state + pre-auth browser cookie bound to single-use NATS flow record; `HttpOnly` `SameSite=Lax` cookie scoped to base path; CSRF protection on mutations. `GET /repos/{owner}/{repo}/commits/{ref}` verifies Contents-read for both user and service credentials (`<=60s` cached grant, bounded by token expiry). OAuth tokens encrypted in NATS via `harnx-credentials` `Keyring`/`envelope`, refreshed with distributed lease + CAS. Machine keys stored as SHA-256 hashes with per-repo grants; no access to browser OAuth records or file/diff endpoints.
- **D5/D6 HTTP/Client and Live Updates:** Relative to configured public base (`api/compare`, `api/file`, `api/reviews/<repo-id>/<head>`, `.../submit`, `.../viewed`, `.../events`, `api/machine/...`). Watch KV before initial authoritative read; SSE sends invalidation hints only; full reread on watch error, overflow, reconnect, and periodic reconciliation; periodic auth recheck terminates expired/revoked SSE streams.
- **D7 Waiter integration:** Optional `HARNX_REVIEW_BASE_URL` polls review service every loop before the no-PR gate on an explicitly pinned pushed head SHA (`review_submitted`). Preserves existing GitHub exits and interruption. Bounded retries (3 attempts) fail explicitly (`review_channel_unavailable`) rather than masking errors as healthy/no-feedback. Supports `--max-wait-seconds` (cloud recipe default 300s) for bounded built-in bash execution with per-request deadline enforcement; `64 KiB` output bound.
- **D8 Packaging:** `xtask` install, `.github/workflows/release.yaml`, and `docker/harnx.Dockerfile` build/install `harnx-review` and `review-web` assets (`<data_dir>/review-web-assets`, `/usr/local/share/harnx/review-web-assets` in container) with base-relative Vite assets and runtime base config.
- **D9 Cross-task contracts:** `github-only` vs `configured-local` source modes; `local_commit` target distinction preventing unpublished local quotes from leaking via `commit` machine queries; cold-replica missing-commit fetch and `410 snapshot_unavailable` with unsaved draft preservation; single two-replica/NATS/mock-GitHub/prefix-proxy packaged E2E fixture.

## Tasks

- [x] `polling-t1-service` (COMPLETED): T1: Rust service, GitHub credentials/cache and pinned diff API
- [x] `polling-t2-auth` (COMPLETED): T2: Browser OAuth, repository authorization and machine grants
- [x] `polling-t3-state` (COMPLETED): T3: Shared annotations/readiness/viewed state and live updates
- [x] `polling-t4-client` (COMPLETED): T4: Client helpers and `wait_for_pr_stable` polling
- [x] `polling-t5-ui` (completed): T5: Browser UI and complete packaging
- [ ] `polling-t6-docs` (IN_PROGRESS): T6: Deployment/docs/workflow and verification (docs/changeset/isolated startup done; final delivery pending)
- [x] `review-fix-credentials` (COMPLETED): Isolate tool-scoped credentials from generic Bash
- [x] `review-fix-provenance` (COMPLETED): Preserve local versus pushed review provenance
- [x] `review-fix-browser-isolation` (COMPLETED): Fence browser private state by actor and comparison
- [x] `review-fix-cloud-fixture` (COMPLETED): Writable scratch in capable-host cloud mount fixture
- [x] `review-fix-backend-coverage` (COMPLETED): Substantive backend route and configuration coverage
- [x] `review-fix-prompt-coverage` (COMPLETED): Rendered review guidance and tool-selection assertions
- [x] `review-fix-browser-coverage` (COMPLETED): Browser review workflow interaction coverage
- [x] `review-fix-windows` (closed): Unix-only worktree constant platform gate
- [x] `aristarchus-final-review-cycle2` (completed): Fresh final full-branch review cycle 2 (REQUEST_CHANGES)
- [x] `cycle2-helper-boundary` (COMPLETED): Isolate sandbox helper startup environment
- [x] `cycle2-warm-cache-quota` (COMPLETED): Recover rejected warm-cache fetches safely
- [x] `cycle2-browser-correctness` (COMPLETED): Cycle 2 browser correctness follow-ups
- [x] `cycle2-sse-idle` (COMPLETED): Reduce healthy idle SSE rereads without weakening recovery
- [x] `cycle2-key-recipe` (COMPLETED): Cycle 2 docs: newline-free machine-key hash recipe
- [x] `cycle3-cache-privacy` (COMPLETED): Enforce private cache filesystem permissions
- [x] `cycle3-stale-editor` (COMPLETED): Preserve editor's original content version across SSE/refetch
- [x] `cycle4-capture-privacy` (COMPLETED): Private `0o700` subprocess capture storage
- [x] `cycle4-csrf-drafts` (COMPLETED): Recover same-actor CSRF without draft loss
- [x] `cycle4-nats-creds` (COMPLETED): Configured NATS `.creds` real-broker coverage
- [x] `cycle4-pending-drafts` (COMPLETED): Prevent text loss during pending saves
- [x] `aristarchus-final-review-cycle5` (DONE): Fresh full-branch review cycle 5 (REQUEST_CHANGES)
- [x] `cycle5-throttle-classification` (COMPLETED): Distinguish GitHub throttling (`429`) from denied access
- [x] `cycle5-throttle-ui` (COMPLETED): Preserve browser drafts during GitHub throttle cooldown
- [x] `aristarchus-final-review-cycle6` (DONE): Fresh full-branch review cycle 6 (NEEDS_DISCUSSION)
- [x] `cycle6-account-race-discussion` (closed): Reproduce and fix cross-account CSRF/draft race
- [x] `aristarchus-final-review-cycle7` (DONE): Fresh full-branch review cycle 7 (REQUEST_CHANGES, 4 coverage blockers)
- [x] `cycle7-backend-tests` (closed): Backend tests for browser completion and OAuth prior-session revocation
- [x] `cycle7-frontend-tests` (closed): UI tests for same-actor CSRF adoption on SSE reconnect and `X-CSRF-Token` on all writes
- [x] `aristarchus-review-cycle8` (DONE): Focused review cycle 8 of cycle-7 test fixes (APPROVE)
- [x] `aristarchus-review-integration` (done): Focused integration review after rebase onto `origin/main` (`APPROVE`)

## Decisions and learnings

- **Polling over session push:** Replaced earlier sandbox Crit launcher and runtime-admission push design with standalone polling via `wait_for_pr_stable`, NATS KV shared storage, and commit-hash review identity (dropping custom batch sequences and historical round reconstruction).
- **Crypto reuse:** `harnx_credentials::envelope` and `Keyring` are already public in `crates/harnx-credentials/src/lib.rs`, avoiding visibility changes in core credential crates.
- **Tool credential isolation & helper startup boundary:** Removed generic `--env` passthrough from `coding`/`pantheon` bash server configs so secrets stay scoped to specific templates; isolated unsandboxed helper startup via clean environment and private child-env stdin transport in `crates/harnx-bash-tools` and `crates/harnx-sandbox-common`. Subprocess capture dirs use `0o700` at creation.
- **Cache privacy & quota recovery:** Rejected warm-cache fetches stage separately so oversized fetches cannot leave overbudget clones or undercount reservations; cache roots require `0o700` and non-writable/private ancestors (enforced in production and `packaged_smoke_fixture`).
- **Provenance & local isolation:** `local_commit` and `commit` targets are distinct so unpublished local commits cannot be exposed via pushed-SHA machine APIs.
- **SSE & browser draft/auth safety:** SSE emits a reconcile tuple (`revision`, `generation`, `readiness_version`) to avoid idle refetch storms while preserving authoritative recovery; editors track their original `content_version` baseline and pending-save snapshots so concurrent edits are not lost. GitHub `403` rate-limit responses map to retryable `429 github_rate_limited` rather than `repository_access_denied`, retaining drafts during cooldown. `ReviewApiClient` holds no mutable global CSRF field—every non-GET requires an explicit `RequestScope { csrfToken, signal }` bound to the accepted session, eliminating cross-account CSRF/draft races, and `logout` / actor changes / genuine `403` or `404 ref_unavailable` scrub drafts.
- **Docs & rebase integration:** Added `review-web/AGENTS.md` and updated `docs/development/web.md`, `AGENTS.md`, `crates/AGENTS.md`, `docs/development/README.md`, `docs/deployment/review.md`, and `crates/harnx-review/README.md`. Rebased onto `origin/main` (`adc4ee688`) resolving `Cargo.lock`, `crates/harnx-bash-tools/README.md`, `packages/pantheon/agents/atlas.md`, and `pr_waiter.rs` template count (`16`); integration review and cycle-8 review both approved with no blockers.
- **Verification limits:** Automated tests run against temp Git remotes, `git-http-backend`, mocked GitHub REST/OAuth, pinned `nats-server 2.15.3`, and Playwright Chromium under `umask 0002` (with `PROTOC=/usr/bin/protoc` on `noexec` mounts). Live GitHub API/OAuth, reverse-proxy mTLS, Windows cross-builds, Docker image builds, and outside-sandbox/user-namespace Pantheon mount checks remain outside sandbox execution.
