# Webhook support for harnx-pr-tools PR watching

> Deliver PR activity notifications to sessions promptly via GitHub webhooks instead of 15-minute polling.

- Issue: https://github.com/dobesv/harnx/issues/3592 (related: #3489)
- Branch: `dobesv/webhook-support-for-harnx-pr-tools-pr-watching`

## Summary
`harnx-github-pr-tools` checks watched pull requests on a 15-minute active interval and a 1-hour idle interval. A session can therefore learn about a review, comment, CI result or merge up to 15 minutes late. This change adds an opt-in GitHub webhook receiver for cluster deployments. When a signed delivery concerns a watched pull request, the receiver moves that watch's next poll to a few seconds from now. The existing leader poller then fetches, diffs and delivers on its normal 60-second wake. In the normal case a notification arrives within about 75 seconds, and events in that window are delivered together. This is a best-effort speed-up. Polling stays as the correctness backstop.

## Context

### Goals and Non-Goals
Goals:
- **G1** Add an opt-in HTTP listener in `harnx-github-pr-tools`. It is enabled by `--webhook-addr HOST:PORT` or `HARNX_GITHUB_PR_WEBHOOK_ADDR` and serves `POST /github/webhook`.
- **G2** Authenticate every delivery with `X-Hub-Signature-256`: HMAC-SHA256 over the raw request body, compared in constant time, using the secret in `HARNX_GITHUB_PR_WEBHOOK_SECRET`.
  - If an address is configured without a non-empty secret, startup fails with a clear error. There is never an unauthenticated listener.
- **G3** Treat a valid delivery for a watched PR as a trigger only. Each matching watch's `next_poll_at` is pulled forward to `now + settle`, and nothing else in the record changes.
  - The settle delay comes from `HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS`: default 15, minimum 0.
  - The leader picks the watch up on its next wake. Normal-case latency is the settle delay plus up to 60s (about 75s by default).
  - Events that arrive before that fetch are coalesced into it. Events that arrive after it trigger another fetch, and possibly another batch.
  - This is best-effort acceleration, not a guarantee. See D5.
- **G4** Keep the polling defaults and behavior unchanged. Webhooks speed things up; polling still catches anything a webhook misses.
- **G5** Update the docs (user, deployment, env vars) and add a changeset.

Non-goals (decided or out of scope):
- Local and laptop deployments (cluster only). `packages/pantheon/tool_servers/github_pr.yaml` must not set the flag. Docs may mention that a user-run forwarder can target the endpoint, without building a relay client.
- Near-instant or hard-bounded delivery. No NATS nudge subject, no in-process `Notify`, and no change to leader scheduling.
- Registering webhooks with GitHub automatically, per-repo secrets, a secondary KV index by PR, and metrics.
- Rendering or trusting payload content. Session messages still come only from the authenticated REST fetch and diff.

Expected behavior, by example:
- A reviewer submits a review on `acme/widgets#42`, which a session watches.
  - GitHub sends `pull_request_review`, and any replica receives it, verifies it, finds the watch and sets `next_poll_at = now+15s`. The reply is `200`.
  - On the first leader wake at or after that time, `Poller::poll` fetches and delivers one batch to the session, as today.
- A CI run posts many `check_run` events for `#42` within a few seconds.
  - The first event marks the watch. Later events see `next_poll_at <= now+settle` and skip without writing.
  - The session normally gets one batch. A straggler that arrives after the fetch triggers one more.
- `pull_request` `opened` for head `alice:feature-x` into `main` matches a waiting branch watch for that head and base. The leader then binds it on the next wake through the existing `Poller::open` path.
- A delivery with a missing or wrong signature gets `401` before any KV access.
- `ping` gets `200`. Unhandled event types, and `issue_comment` on an issue that isn't a PR, get `200` with no change.
- A delivery for a PR nobody watches gets `200` with `marked: 0`.

### Decisions and Design
Flow diagram, showing request validation, matching, the mark-due CAS and the unchanged leader wake: [Webhook → mark due → leader wake](visual-c6a0b1bbe95d7f874a7d6b0fa0c8fa93e33c10d6029f161f68af347907b5a4bd.html).

**User decisions**
- **D1** Cluster deployments only.
- **D2** A short delay (about a minute) is fine and preferred, because it lets events batch. No cross-replica nudge.

**Settled by existing intent**
- **D3** Polling stays with unchanged defaults (#3489).

**Agent choices**
- **D4: trigger-only semantics.** The handler pulls out identifiers and changes only `next_poll_at`, writing back the freshly read record otherwise untouched. It never changes `cursors`, `pending`, `batch_seq`, `generation`, `last_activity_at` or `expires_at`. Fetching, rate limiting, diffing, staging and idempotent delivery stay in the leader's `Poller::poll`, preserving the single-poller invariant and untrusted-content handling.
- **D5: settle and schedule rule.** Let `target = now + settle`, with settle defaulting to 15s.
  - The settle delay lets bursts coalesce and avoids polling before the REST API reflects the event.
  - For each matched watch: if `watch.next_poll_at <= target`, skip (including past-due watches, so bursts write once); otherwise set `next_poll_at = target`.
  - The webhook never moves `next_poll_at` later, so webhook traffic cannot starve the polling backstop (G4) or conflict with an in-flight poll of an already-due watch.
  - Accepted limitation: an event arriving while the leader is already fetching a past-due watch is skipped and picked up on the next regular poll (up to 15 minutes, or 1 hour if idle).
  - A watch with a staged `pending` batch is still recovered by the poller regardless of `next_poll_at`. Timing is best-effort.
- **D6: matching.**
  - Load watches with `list_all()` and filter in memory; repository identity (`repository.owner.login`, `repository.name`) is compared case-insensitively.
  - Targets: `PrNumber { owner, repo, number }` matches `number == Some(n)` (PR-keyed and bound branch watches); `PrHead { owner, repo, head_owner, branch, base }` matches waiting watches (`number: None`) by case-insensitive `head_owner`, equal `branch`, and `branch.base` being `None` or equal to `base`.
  - Multiple targets matching one watch mark it once; counts are per unique watch key.
  - Event mapping: `pull_request` (`PrNumber` + `PrHead` using `head.repo.owner.login` or `head.user.login` fallback); `pull_request_review`, `pull_request_review_comment`, `pull_request_review_thread` (`pull_request.number`); `issue_comment` (only when `issue.pull_request` is present); `check_run` / `check_suite` (`pull_requests[].number`); `ping` and all other events (`200`, no change).
- **D7: HTTP contract** for `POST /github/webhook` (404/405 for other routes/methods).
  - Pre-KV validation order: (1) body > 5 MiB -> `413`; (2) missing/invalid `X-Hub-Signature-256` (`sha256=<hex>`, constant-time `hmac::Mac::verify_slice`) -> `401`; (3) missing `X-GitHub-Event` -> `400`; (4) malformed JSON for a handled event -> `400`.
  - `list_all` errors or any watch `WriteError::Unavailable`/reread error return `503` (continuing to process remaining watches). Exhausted CAS conflicts are logged without changing status. Success returns `200` with `{"matched": n, "marked": k}`.
- **D8: CAS conflicts.** On `WriteError::Conflict`, re-read via `PrWatches::get(&watch.key())`, re-check match and D5 schedule, and retry up to 3 attempts total per watch.
- **D9: listener lifecycle.** Validate secret, settle, and GitHub credentials in `build_with` only when `webhook_addr` is set. Bind `TcpListener` on `HOST:PORT` before spawning the leader, then serve with graceful shutdown on `startup.shutdown`. Every replica runs the listener; state carries `Arc<dyn Clock>` and `PrWatches`.
- **D10: configuration surface.** `--webhook-addr` / `HARNX_GITHUB_PR_WEBHOOK_ADDR`, `HARNX_GITHUB_PR_WEBHOOK_SECRET` (env only), and `HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS` (default 15, min 0).

## Tasks
- [x] **T1: Webhook core: signature verification, event mapping, mark_due** (completed)
  - Implemented `src/webhook.rs` and `src/webhook/{signature,events,target,mark}.rs`, `config.rs` constants and `webhook_settle`, workspace `hex`/`hmac` deps, and NATS-backed tests in `tests/it/nats/webhook.rs`.
- [x] **T2: HTTP router, listener startup, CLI/env wiring, e2e tests** (completed)
  - Implemented `src/webhook/{http,listener}.rs`, `--webhook-addr` in `cli.rs`, startup wiring in `server.rs`, moved `axum` to `[dependencies]`, fixed `poller::poll_one` comment, removed temporary `qual:api` markers, and added router/e2e/startup tests.
- [x] **T3: Documentation and changeset** (completed)
  - Updated `docs/github-pr-tools.md`, `docs/deployment/tools.md`, and `docs/environment-variables.md`; added `.changeset/github-pr-webhook-receiver.md`.

## Decisions and learnings
- **Core layout and store semantics:** `verify_signature` uses `hmac::Mac::verify_slice` directly on raw bytes (with case-insensitive hex after `sha256=`) rather than `harnx_core::crypto::hmac_sha256`. `mark_due` updates only `next_poll_at` when `next_poll_at > target` and `last_error` is unset, capping retries at 3 `update_checked` calls per watch via `PrWatches::get` and skipping deleted or mismatched watches.
- **Preserving retry/rate-limit backoff on failed polls:** A watch with `last_error` set keeps its poller retry or GitHub rate-limit resume time (`next_poll_at`) until a successful poll clears `last_error`. Because rate-limit pauses are held in leader process memory, pulling `next_poll_at` forward on a failed watch could cause a new leader after lease handover to hit GitHub before the backoff ends. Skipping when `last_error.is_some()` (counted as matched, not marked, including on conflict rereads) avoids adding a schema field.
- **Missing bucket vs unavailable KV:** `PrWatches::list_all()` returns `Ok(vec![])` when the bucket stream does not exist, so 503 and pre-KV 401/400 ordering tests use `jetstream::with_prefix(client, "$NOBODY.API")` or delete the bucket between `list_all` and `update_checked` rather than relying on an uninitialized bucket.
- **Request bounds and timeout behavior:** `webhook/http.rs` layers `DefaultBodyLimit::max(5 MiB)`, a 32-permit concurrency semaphore (returning `503` when full), and an 8-second request timeout returning `503` (logged at warn with UUID-validated delivery IDs). Because `harnx_nats_common::cas::update_checked` retries transient/sealed write failures up to `RECOVERY_TIMEOUT` (15s), persistent write failures hit the 8s handler timeout (`503`) first.
- **Testability seams:** `Startup::webhook_bound` exposes the bound `SocketAddr` for port-0 listener lifecycle tests without port-reservation races. Middleware timeout/concurrency layers are tested deterministically via `tower::ServiceExt::oneshot` under `#[tokio::test(start_paused = true)]` rather than loopback sockets (documented in `docs/development/testing.md`), and crate invariants are documented in `crates/harnx-github-pr-tools/AGENTS.md`.
- **Stage/commit interleaving verified:** A NATS test injects a webhook mark between `Poller::poll` batch staging and commit, confirming the resulting CAS conflict preserves the staged batch and the next wake replays the same admission ID without duplicate prompts.
- **Known untested path:** `reread` failure after a CAS conflict in `src/webhook/mark.rs` has no deterministic mid-retry read fault seam in `PrWatches` and remains covered by code inspection.
- **Verification:** All T1/T2/T3 checks, review fixes, workspace `clippy -D warnings`, `cargo fmt --check`, `cargo xtask test` (13,169 passing), `cargo xtask quality` (0 added), nextest stress runs, and `check_changesets.py` passed.
