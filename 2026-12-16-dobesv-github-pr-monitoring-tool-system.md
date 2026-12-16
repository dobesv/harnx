# GitHub PR tool server (harnx-github-pr-tools) with PR watching

> Separate github_pr tool server (first feature: PR watching) built on credentials and session delivery factored out of harnx-review, based on merged #3508 (issue #3489)

## Summary
Add a native NATS tool server, `harnx-github-pr-tools` (toolset `github_pr`), meant as the home for GitHub pull request tools. Its first feature is PR watching: a harnx session registers interest in a pull request, and a lease-gated background loop polls it and delivers new comments, submitted reviews, CI failures, merge conflicts and merged/closed transitions to that session as one ordinary User prompt per poll. An idle session wakes; a busy session gets the prompt mid-turn as steering.

Polling is cheap on rate limits: every read is a conditional REST request, so an unchanged PR costs no primary quota. Watches poll every 15 minutes, drop to hourly after an hour of quiet, and expire three days after registration. The GitHub API base URL is configurable, so deployments can route through Prow's ghproxy.

The work builds on #3488, which merged as PRs #3503, #3504, #3505 and #3508 (`origin/main` `a0554ef93`). Those added GitHub credentials, session-route capture and prompt delivery inside harnx-review, plus per-server `linger`. This plan first moves the credentials and delivery into two shared crates, switching harnx-review to them with no behavior change, then builds the new server on them. The server is separate from harnx-review because watching PRs isn't review; the name is generic so other PR tools can be added later.

## Issue
https://github.com/dobesv/harnx/issues/3489

## Context

### Goals and Non-Goals
Goals:
- **G1 Register.**
  - `watch_pull_request` takes `pr_url`, `repo` + `number`, or `repo` + `branch`.
  - The target session comes only from the attested tool invocation context, as in harnx-review's `tools/caller.rs`.
  - `unwatch_pull_request` and `list_pull_request_watches` act only on the invoking session's watches.
- **G2 Poll, with idle back-off (U7).**
  - One active poller per broker, lease-gated. It wakes every 60 seconds and polls only due watches.
  - Active interval: `HARNX_GITHUB_PR_WATCH_POLL_SECONDS`, default 900, minimum 60.
  - A watch becomes idle when nothing on the PR has changed for `HARNX_GITHUB_PR_WATCH_IDLE_AFTER_SECONDS` (default 3600). Idle watches poll every `HARNX_GITHUB_PR_WATCH_IDLE_POLL_SECONDS` (default 3600, never below the active interval).
  - "Changed" means the snapshot fingerprint (D5) differs: a new or edited comment or review, a new head SHA, a PR state or `updated_at` change, a definite `mergeable` change, or a different check-run/status result set. Any change, or re-registering, makes the watch active again.
- **G3 Events.** Each event is delivered once:
  - new issue comments, inline review comments and *submitted* reviews;
  - check runs and commit statuses on the current head SHA with a failing result, once per check-run `id` / status `id` (a rerun that fails again has a new id and is reported again);
  - a transition of REST `mergeable` to `false` (conflicting);
  - PR merged or closed.
  Accepted gaps are listed in D5 and D6.
- **G4 Delivery.** One User prompt per watch per poll, through the shared delivery crate, which follows #3508's delivery path. Merged/closed is the last entry.
- **G5 Stop.** A watch is deleted on:
  - explicit unwatch;
  - PR merged/closed, after its final batch;
  - TTL expiry (`HARNX_GITHUB_PR_WATCH_TTL_SECONDS`, default 259200 = 3 days from the last registration (U8); calling `watch_pull_request` again renews it; PR activity does not);
  - the session is missing or was recreated under the same id (session GC).
- **G6 Credentials.** Cloud: GitHub App. Local: `GH_TOKEN`/`GITHUB_TOKEN`, falling back to `gh auth token`.
- **G7 Deployment.** Locally: a worker-managed tool server that keeps running between turns (`linger: never`). Cloud: a shared Deployment.
- **G8 Shared logic.** GitHub credentials and session delivery live in shared crates used by harnx-review and `harnx-github-pr-tools`. harnx-review behavior doesn't change.
- **G9 Rate-limit economy (U6).**
  - All GitHub reads are REST `GET`s with `If-None-Match` when an ETag is known (`304` doesn't count against primary quota).
  - Every due poll reads six resources (D5) conditionally.
  - Requests are serialized (one in flight per poller), and watches on the same PR in one tick share responses.
  - Rate-limit responses pause the affected credential bucket (D5) using the server's hint, never shortened. Without a hint: 60 seconds, doubling on consecutive hits, up to one hour.
  - A bucket also pauses until `x-ratelimit-reset` when `x-ratelimit-remaining` falls below `HARNX_GITHUB_PR_WATCH_MIN_RATE_REMAINING` (default 500).
- **G10 ghproxy (U6).**
  - `--github-api-url` / `HARNX_GITHUB_API_URL` (default `https://api.github.com`) sets the REST base for every request the server makes, including App installation lookup and token minting. No GraphQL.

Non-goals: GitHub webhook ingress (U1); other PR tools; changing `wait_for_pr_stable`; reporting passing/pending CI; watching a branch before it has an open PR; any UI; wiring `HARNX_GITHUB_API_URL` into harnx-review.

### Decisions and Design
Flow diagram: [registration and poll flow, revision 2](visual-55d163d456b804b75252eca0151f158341b18277956a648650e1570bd326adbc.html).

**User decisions**
- U1: Polling only for now.
- U2: Cloud uses GitHub App credentials.
- U3: Local uses `GH_TOKEN`.
- U4: Build on #3488's merged work (#3508).
- U5: Separate tool, factor common logic into shared crates.
- U6: Avoid using up rate limits; support Prow ghproxy.
- U7: Reduce polling on PRs idle for an hour.
- U8: Stop monitoring after three days (interpreted as 3 days from last registration; unconfirmed by user).
- U9: Name the server for GitHub PRs generally (`github-pr-tools`).

**Agent choices (Daedalus)**

**D1. Shared crate `harnx-github` (new): client core and credentials.**
- Move client setup (`.no_proxy()`, redirect `none`), `Endpoints` (API base settable), `Github::send`, `Secret`, `read_token_file`, `Backend`, `RepoContext`, `TokenSlots`, `InstallationBindings`, `resolve_installation`, credential operations with 401/404 retry, and `rate_limit.rs` out of `harnx-review`.
- Decouple from `harnx-review` errors and rich `model` types; keep `harnx-review` HTTP responses identical.
- Extend `Github::send` with extra headers (`If-None-Match`), `accept_not_modified`, `follow_redirects`, `max_body_bytes` (default 1 MiB; watcher uses 8 MiB with `per_page` halving 100→50→25→10), and a send-boundary policy hook (`before_send` / `after_response`) covering every request including lookup and mint.
- Confirm installation binding after the first successful `pulls/{n}` read so quiet polls reuse the cached binding and token.
- Must not depend on `harnx-runtime`.

**D2. Shared crate `harnx-session-delivery` (new, depends on `harnx-runtime`): route capture and prompt delivery.**
- `capture_route(&Jetstream, storage_key, session_cluster: Option<&str>)` matching #3508 `tools.rs` (`local-` vs cluster, `session_not_leased`/`session_cluster_unset`/unavailable).
- `DeliveryRoute`, `DeliveryTarget`, `deliver_text` matching #3508's `Sessions::prompt` logic (read-only metadata open, `created_at` check, initializer rebuild with overrides/tool_context/parent, `session_replicas`, external + steering admission).
- `harnx-review` keeps its registrations bucket, admission-id scheme, 64 KiB formatting and HTTP error mapping, and calls this crate.

**D3. Registration and route.**
- `watch_pull_request` requires attested context, calls `capture_route`, and stores route and `session_created_at`.
- Cloud needs `--session-cluster` / `HARNX_GITHUB_PR_SESSION_CLUSTER`.
- Re-registering with the same `session_created_at` refreshes route, `expires_at` and schedule while keeping generation, cursors and `pending`. Different incarnation replaces the record.

**D4. Credentials, chosen at startup (U2/U3).**
- App mode when `GITHUB_APP_ID` and `GITHUB_APP_PRIVATE_KEY` (PEM path) are set (`GITHUB_APP_INSTALLATION_ID` optional); otherwise `GH_TOKEN`, `GITHUB_TOKEN`, then `gh auth token`. Without credentials the server starts and tools return `github_credentials_missing`.
- 401, 403 (non-rate-limit) or 404 never delete a watch: log, record `last_error`, keep until TTL or unwatch.

**D5. Snapshot, diff and rate limits (REST only, G9/G10).**
- Per due poll, conditional `GET`s (`If-None-Match`): `pulls/{n}`, `commits/{head_sha}/check-runs?filter=all&per_page=100`, `commits/{head_sha}/statuses?per_page=100`, `issues/{n}/comments`, `pulls/{n}/comments`, `pulls/{n}/reviews` (`per_page=100`, no `since`/`sort`, paginated by `page=1,2,…`, no `Link`/redirect following).
- Tick memo (max 64 MiB; disabled for the rest of the wake if exceeded) + cross-tick ETag/body LRU.
- Outcomes: `Complete`, `Transient`, `RateLimited{bucket, resume_at}`, `NotAccessible`, `Paused`. Closure on `pulls/{n}` settles terminal batch even if lists return `NotFound`, `TooLarge`, or permanent errors, adding an incomplete-activity notice if needed.
- Cursors track seen comment/review ids (PENDING held back), failing check-run/status ids, `conflict_reported`, `terminal`, and snapshot fingerprint (`mergeable: null` keeps last definite value and doesn't count as change).
- Self-comments carrying the session's attribution marker and posted with the watch server's GitHub identity (`GET /user` login or App `performed_via_github_app`) are marked seen and skipped.
- Rate-limit policy: honor header hint (never shortened), else 60s doubling to 3600s, reset after complete unthrottled fetch. Low-remaining guard pauses bucket after current watch's fetch.

**D6. Delivery and poll loop.**
- Staged batch: CAS-write `pending` with `next_poll_at`, `deliver_text` with admission id `ghpr-watch-<generation>-<batch_seq>`, CAS-commit (or delete if `terminal`).
- Pending resolution at wake start re-delivers using the same admission id (idempotent replay re-publishes activation).
- Per wake: check session metadata/incarnation → resolve `pending` → check terminal/expired → check due/bucket pause → fetch → diff → stage/deliver/commit or update cursors/schedule.
- `NatsSessionLease::acquire_scoped` leader loop with restart backoff (5s doubling to 300s, resetting after a 300s+ run) and per-watch `catch_unwind` panic isolation.

**D7. Storage (`harnx-blob-store::pr_watches`, new).**
- Bucket `harnx_pr_watches`, key `w.<storage_key>.<hex16(sha256("owner/repo#number"))>`, runtime-free.

**D8. Server, packaging and agent wiring.**
- Crate/binary `harnx-github-pr-tools`, toolset `github_pr`, operations `watch_pull_request`, `unwatch_pull_request`, `list_pull_request_watches`.
- Uses shared toolset runner (`harnx_toolset_server`), MCP HTTP port 3012, `--list-tools`, `--session-cluster`, `--github-api-url`.
- `packages/pantheon/tool_servers/github_pr.yaml` with `linger: never`.
- Added to `review` release shard in `.github/workflows/release.yaml` (out of `worker` shard due to `harnx-runtime` LTO RSS) and `docker/harnx.Dockerfile`.
- Agent wiring in `sisyphus.md`, `atlas.md`, `shared/quality-review.md`, and `shared/pr-watch.md`.

## Tasks

- [x] **T1: `harnx-github` crate (`completed`)**
  - Extracted client, credentials, installations, and rate-limit handling into `crates/harnx-github`; switched `harnx-review` with no behavior change (30/30 `harnx-github`, 236/236 `harnx-review`, 0 `harnx-runtime` deps).
- [x] **T2: `harnx-session-delivery` crate (`completed`)**
  - Extracted `capture_route`, `DeliveryRoute`, `DeliveryTarget`, and `SessionDelivery::deliver_text` into `crates/harnx-session-delivery`; switched `harnx-review` (4463 passed across delivery, review, and runtime).
- [x] **T3: Watch storage in `harnx-blob-store` (`completed`)**
  - Added `crates/harnx-blob-store/src/pr_watches` and shared `kv_bucket` helper (53/53 blob-store tests passing, runtime-free).
- [x] **T4: GitHub snapshot, diff, render and rate-limit policy (`completed`)**
  - Implemented `credentials`, `pr_ref`, conditional `watch::github` fetcher, `diff`, `message` renderer, and `ratelimit` policy in `crates/harnx-github-pr-tools` (85 tests x20 stress passing).
- [x] **T5: Poller, tools and server (`completed`)**
  - Implemented `watch_pull_request`, `unwatch_pull_request`, `list_pull_request_watches`, lease-gated poller with staged batches and panic isolation, metrics, CLI/MCP hosting on port 3012 (100/100 tests passing).
- [x] **T6: Packaging, docs, agent wiring (`completed`)**
  - Added `review` release shard entry, Dockerfile entry, `KNOWN_TOOLSET_NAMES`, `.config/affected.toml`, `packages/pantheon/tool_servers/github_pr.yaml`, agent prompts, docs, and changesets.

## Decisions and learnings

### T1 (`harnx-github`)
- `RepoContext` uses plain `owner`/`name`/`id` fields; `harnx-review` keeps its model-typed `RepoContext` and converts.
- Added `Bucket::Supplied` for caller-supplied browser tokens.
- `ClientOptions` struct avoids builder boilerplate; `GithubRequest`/`GithubResponse` names avoid workspace quality collisions.
- `follow_redirects: false` on `ClientOptions` covers installation lookup as well; callers use `ById` after the first read so renamed repos don't hit 3xx redirects.

### T2 (`harnx-session-delivery`)
- `capture_route` returns `DeliveryRoute` only while `session_metadata` provides `created_at`, preserving `harnx-review`'s error ordering.
- `SessionDelivery::row_exists` was removed after review round 2 switched `resolve_pending` to always re-deliver idempotently via the deterministic admission ID (re-publishing activation if a wake was cut).

### T3 (`harnx-blob-store::pr_watches`)
- Shared `kv_bucket::ensure_marker_bucket` deduplicated bucket creation with `plans`.
- Read paths probe `KV_harnx_pr_watches` (`STREAM_NOT_FOUND`) before opening read-only, returning empty/`None` on missing buckets.

### T4 (`watch` core)
- `per_page` halving is remembered per `(PrRef, list)` in-process without growing back.
- `Fetcher::fetch` uses a counter (`in_fetch`) rather than a boolean so concurrent registration and poller fetches don't prematurely clear `in_fetch`.
- `ReadError::Permanent` covers non-transient 4xx, malformed list bodies, and page-limit overruns; on closed PRs it settles with the incomplete-activity notice while on open PRs it remains transient.

### T5 (`harnx-github-pr-tools` server & poller)
- Test fixtures must create the lease bucket with `harnx_runtime::nats_lease::ensure_lease_bucket` because plain KV buckets lack per-message TTL required by `acquire_scoped`.
- Watch registration runs inside `ignoring_low_remaining_pauses`; hard 429/403 pauses still refuse registration and report `latest_hard_pause`.
- Corrupt stored routes hold the watch in `DeliveryPending` with `last_error` without blocking other watches.
- Each watch poll runs under `catch_unwind`; panics defer `next_poll_at` and record `last_error` while preserving any already-staged pending batch.
- Self-attribution suppression requires both the `<!-- coding-agent:v1 ... -->` marker and matching the server's own GitHub identity (`GET /user` login cached lazily, or `performed_via_github_app` matching `GITHUB_APP_ID`).
- Prompt rendering wraps GitHub-sourced fields in `<untrusted-github-activity>` with closing tags escaped, and registration returns `current_summary` only.
- Tick memo drops all memoised pages and disables memoisation for the rest of the wake if the 64 MiB capacity budget is exceeded.

### T6 (Packaging, docs, and post-review merge)
- Main documentation lives at `docs/github-pr-tools.md` (matching flat `docs/` convention) plus sections in `docs/deployment/tools.md`, `docs/environment-variables.md`, `docs/healthz.md`, `docs/metrics.md`, and `docs/development/tool-servers.md`.
- `harnx-github-pr-tools` is placed in the `review` release shard alongside `harnx-review` because both link `harnx-runtime`.
- After `origin/main` moved to `13ba8d045` (PR #3510 splitting review feedback workflows), `origin/main` was merged into the branch, moving the watch instructions into `packages/pantheon/agents/shared/pr-watch.md` and wiring it into `atlas.md`, `sisyphus.md`, and `shared/quality-review.md`.

### Open gaps accepted at delivery (review cycle 3)
1. Leader restart backoff (doubling, 300s cap, reset) lacks a direct unit test.
2. Parsing `GITHUB_APP_ID` into `Backend::App` and wiring it into `Fetcher::with_app` is untested.
3. `RateLimitPolicy::latest_hard_pause` on 429 during registration lacks a dedicated non-overlapping test.
4. A non-numeric `GITHUB_APP_ID` silently disables self-attribution.
5. Own-comment detection compares `login` rather than numeric user id (breaks after account rename).
6. Unverified whether GitHub sends `performed_via_github_app` on reviews and inline review comments.
7. No poller-level test verifies server self-comment suppression end-to-end.
8. 3-day `HARNX_GITHUB_PR_WATCH_TTL_SECONDS` from registration isn't confirmed by the user.
9. Combined `review` release shard fat-LTO memory usage wasn't measured.
10. In the reviews-variant prompt, `shared/pr-watch.md` steps 2 and 4 still refer to "the bounded recipe", which is only defined in the bash variant.
