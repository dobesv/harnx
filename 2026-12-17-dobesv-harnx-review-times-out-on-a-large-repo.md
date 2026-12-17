# harnx-review: avoid reviews_link timeouts on large repos

**Summary:** API-only `reviews_link`; one shared cache at `~/.cache/harnx-review` with in-place warm fetches and cross-process locks; detached background clone; `503 preparing` + UI waiting state. Also fixes #3526 (no cache permission checks) and raises idle TTL to 14 days.

## Summary
`reviews_link` times out on large repositories such as SmartestEdu/app (a few hundred MB). It clones the repository and diffs trees before returning, within a 60s tool timeout. When the call times out, the git child is killed and the staged clone deleted, so retries never succeed. Separately, every local-mode harnx-review process uses its own cache directory and deletes dead siblings' caches, so clones are never reused across workers or restarts.

This plan:
- makes `reviews_link` build the review URL from the GitHub API alone;
- moves cloning into a detached background job;
- replaces per-process caches with one shared cache per OS user (by default `~/.cache/harnx-review`), safe for concurrent processes, where warm updates fetch into the existing clone in place;
- has the browser get a fast retryable `preparing` response and show a "Cloning repository" waiting state.

Agents get review links immediately, and each repository is cloned once per host and reused.

It also fixes #3526, folded in at the user's request because the cache root is being restructured anyway. harnx-review refuses to start under `umask 0002` because `cache/privacy.rs` enforces a `0700` cache root and non-group-writable ancestors. Those permission checks are removed from the code and moved into documentation as operator guidance. Finally, the idle-TTL reclaim default goes from 7 days to 14 days, so idle clones are kept longer.

## Issue
- https://github.com/dobesv/harnx/issues/3525 (primary)
- https://github.com/dobesv/harnx/issues/3526 (folded in; see G7, D11, T5)

## Context

### Goals and Non-Goals
Goals:
- **G1** `reviews_link` returns a valid review URL without cloning or diffing, well within the 60s tool timeout, for any repo size. Failure behavior (unauthorized, missing ref) stays the same as today, including `ref_unavailable` when the requested head branch doesn't exist.
- **G2** Cloning and fetching run in background jobs that aren't cancelled when the tool call or HTTP request that triggered them ends.
- **G3** One clone per repository per OS user per host. It is shared by all concurrently running local-mode harnx-review processes and kept across restarts. It is removed only by quota (LRU) eviction, the idle-TTL reclaim (default raised to 14 days, U6), or oversize removal. It lives in a directory that is clearly a cache: by default `dirs::cache_dir()/harnx-review`, which is `~/.cache/harnx-review` on Linux. User decisions U1, U3.
- **G4** While a repository is being cloned (by any process), the routes that read it (compare, snapshot reopen, file reads, `POST /api/machine/url`) return quickly with a retryable `503 preparing` instead of blocking until the 180s HTTP deadline.
- **G5** The review UI shows a clear waiting state while it gets `preparing`, retries automatically, and loads the comparison once the clone is ready.
- **G6** Warm updates (refresh of branch heads, fetch of a missing commit) fetch into the existing clone in place. Readers keep serving already-published commits during a warm fetch. A failed or cancelled warm fetch leaves the existing clone usable. The one exception is a fetch that pushes the repo over the size cap: the repo is then removed, as today. User decision U4.
- **G7** (#3526) harnx-review starts and works normally under `umask 0002`, with group-writable ancestors, a pre-created group-writable cache root, a cache path that goes through a symlinked directory (e.g. `~/.cache` -> elsewhere), and in sandboxes or containers whose primary group isn't a user-private group. The code no longer checks or enforces cache directory modes or ownership. The docs tell multi-user hosts how to keep the cache private themselves. User decision U5.

Non-goals:
- Shallow, blobless, `--filter` or partial fetches, or turning off `GIT_NO_LAZY_FETCH`. These break the README provenance rules.
- Raising the 2 GiB per-repo or 10 GiB total cache caps. SmartestEdu/app is well under them.
- Sharing one cache across hosted replicas, network volumes, different OS users, or distributed locking.
- Progress percentages, SSE, job-queue frameworks or new config knobs. Changing the default of the existing `--cache-idle-seconds` flag is not a new knob.
- Any new permission checks on secret files (token, private key, client secret, keyring). None exist today, and adding some is out of scope.
- Any migration or cleanup code for the old per-process `instances/` layout. It was only ever deployed on the user's machine; the user deletes it manually (U3).

### Decisions and Design
Visual: [Clone preparation flow and compare waiting-state mockup](visual-6f0b1643288fc11f88fd3d44ae6a9700733f4bf5659f9ecdfe562b497c144622.html).
- Section 1 shows the three compare-view states: copy and placement in `.rv-loading-panel`. Styles come from the `review-web/src/styles/review.css` tokens. The error-panel colours are only illustrative; use the app's existing error display.
- Section 2 shows the request flow. Where the diagram and D4/D7 differ, the text wins:
  - Warm updates fetch in place, not in a stage.
  - The failure-record check happens only before electing a cold clone.

User decisions:
- **U1** Share clones as much as possible across processes and restarts on a host.
- **U2** The trigger repo is SmartestEdu/app, a few hundred MB, so the size caps stay.
- **U3** No legacy migration or cleanup pass. The old `instances/` folders get deleted manually. The shared cache lives in `~/.cache/harnx-review` (`dirs::cache_dir()/harnx-review`).
- **U4** Warm updates fetch into the existing clone in place rather than renaming away (G6, D4).
- **U5** Fold #3526 into this plan. Remove the cache-directory permission checks from the tool and put the guidance in the documentation instead.
- **U6** Idle cleanup default raised from 7 days to 14 days.

Agent decisions:
- **D1 API-only link.** Validate request, `authorize`, concurrently resolve head (`refs/heads/<name>` or 40-hex OID) and base on GitHub, call `comparison_merge_base`, build `BranchContext` and `snapshot_url`, `open_review` and `registrations.put`, and kick preparation best-effort. No `cache.acquire`, `comparison_files` or `pr_links`. Missing branch -> `ref_unavailable`; unrelated histories -> `invalid`; GitHub phase runs under `LINK_GITHUB_SECONDS = 40`.
- **D2 Shared root and layout.** Local mode uses `<base>/harnx-review` (`--local-cache-base`/`HARNX_REVIEW_LOCAL_CACHE_BASE`, else `dirs::cache_dir()`, else `user_temp_dir()`). Explicit local `--cache-root` shares the same semantics. Remove `CacheLocation::Instances`, `InstanceClaim` and `src/cache/instances.rs`. `.owner.lock` is held shared by local mode and exclusive by hosted mode. Layout: `<repo_id>/`, `.owner.lock`, `.maintenance.lock`, `.locks/<repo_id>.{read,write}`, `.failures/<repo_id>.{json,condemned}`, `.clone-<repo_id>-<nonce>`, `.evict-<repo_id>-<nonce>`.
- **D4 Locking and in-place warm fetches.** Lock order: `write` -> `maintenance` -> `read` exclusive. Readers hold shared `.read` lease across git reads and drop it before waiting on any writer (handoff rule). Warm updates happen in place under `write`: recover -> `maintenance` + admission -> fetch objects only -> `check_size` (condemn before publishing if over cap) -> release `maintenance` -> publish refs (`inventory_generation` / `publishing` seqlock in `harnx-review-binding.json`) -> update `last_fetch`. Named-branch reads verify published reachability (`was_published`). Condemned repos wait for `read` exclusive (without `maintenance`) and delete in place.
- **D5 Binding sidecar.** Only writers rewrite `harnx-review-binding.json` via unique temp rename. LRU marker uses mtime of `<repo>/harnx-review-used` touched on open_ready (fallback to binding `last_used`). Binding adds `inventory_generation` and `publishing` for the missing-branch seqlock.
- **D6 Sweep and quota.** Sweep tries `maintenance` and cleans only new-format `.clone-<repo_id>-*` (with `write` try-lock), `.evict-*` tombstones, and condemned/temp-file recovery. `StorageBudget` counts published repos, condemned repos, `.evict-*` tombstones, and `.clone-*` stages. `policy::CACHE_IDLE_SECONDS = 14 * 86_400` referenced by `--cache-idle-seconds` Clap default.
- **D7 Preparation and `preparing`.** Read first under shared read lease; on missing repo/SHA, start or join detached `tokio::spawn` job owning `WriteLease`, wait bounded `PREPARE_WAIT_MILLIS = 3000`, then revalidate or return `503 preparing`. Freshness refreshes start detached without delaying reads. Applies to GET/POST compare, snapshot reopen, `POST /api/reviews/open`, file reads, comment creation, and `POST /api/machine/url` (`Source::Local` and `WORKTREE` unchanged). Write-capable git runs under a `harnx-review` supervisor inheriting lock fds (`FETCH_TIMEOUT_SECONDS = 1800` + 2s kill grace, `PR_SET_CHILD_SUBREAPER` on Linux). Per-process job cap `WRITER_JOBS = 4`. Repo-wide cold/oversize failures persist in `.failures/<repo_id>.json` (`PREPARE_FAILURE_BACKOFF_SECONDS = 180`); `lock_busy` and `git_failed` stay unpersisted. Machine client (`packages/pantheon/scripts/harnx-review-client.py`) `url` retries `preparing` up to 240s, returning `review_preparing` on expiry; `comments`/`reply`/`resolve` stay single-attempt.
- **D8 `preparing` wire contract.** HTTP 503 with JSON `{"error":"preparing","message":"cloning repository; retry shortly","retry_after_seconds":2}` and `Retry-After: 2`.
- **D9 UI.** `review-web` compare and snapshot reopen retry `preparing` with capped backoff up to `PREPARING_MAX_WAIT_MS = 35m`, showing `"Cloning repository. Large repositories can take a few minutes; this page will update when it's ready."` in `.rv-loading-panel`. `FileFetchScheduler` releases its `inFlight` slot and drains before sleeping in `preparingWait`. Comment creation shows `"Repository is updating; try again in a moment"` without replaying.
- **D10 Hosted mode.** Shares D1, D4, D7, D8, D9 while keeping exclusive `.owner.lock`.
- **D11 No cache permission enforcement (#3526, U5).** Collapse root preparation into `prepare_root(path)` (create missing with `0o700`, canonicalize following symlinks, require dir, open `.owner.lock` with `O_NOFOLLOW`). Remove ancestor mode/owner checks and `libc` NSS calls; keep path-safety guards (worktree confinement, asset traversal, `O_NOFOLLOW` locks, non-symlink `.locks`/`.failures`, credential-free git env).

## Prerequisites
- Rust toolchain, `git-http-backend`, `nats-server` 2.15.3, Node/pnpm.
- Manual post-upgrade cleanup: `rm -rf ~/.cache/harnx-review/instances` after stopping old workers.

## Tasks
- [x] **T1: API-only `reviews_link`** — `completed`. Implemented `Service::pin_from_github` (`src/service/link.rs`), `ReviewTools::link` bounded by `policy::LINK_GITHUB_SECONDS = 40` -> `github_timeout`, branch-only resolution (`refs/heads/<name>`), and `Service::kick_preparation` hook. Verified by Argus (PASS, 265/265 nextest, 0 rustqual added).
- [x] **T5: Remove cache permission enforcement (#3526)** — `completed`. Replaced ancestor/mode checks with `prepare_root` + `lock_root`; removed `owned_cache_base`; added `tests/it/permissive_paths.rs`; updated README, `docs/deployment/review.md`, `docs/development/web.md`, `review-web/AGENTS.md`. Verified by Argus (PASS, 260/260 nextest incl. `umask 0002`, 0 rustqual added).
- [x] **T2: Shared cache root, in-place warm fetches, cross-process locks, 14-day TTL** — `completed`. Removed `instances.rs` and `stage_managed`; added `cache/locks.rs`, `cache/layout.rs`, `cache/writer.rs`, `cache/commits.rs`, `git/supervise.rs`, `git/supervised.rs`; added binding seqlock, condemned marker, LRU marker (`harnx-review-used`), 14-day `CACHE_IDLE_SECONDS`, `tests/it/shared_cache.rs`, `tests/it/shared_cache_races.rs`. Verified by Argus (PASS, 289/289 nextest, 5/5 stress, 0 rustqual added).
- [x] **T3: Detached preparation, `503 preparing`, machine client** — `completed`. Added `cache/jobs.rs` (`WRITER_JOBS = 4`, `PREPARE_WAIT_MILLIS = 3000`, `PREPARE_FAILURE_BACKOFF_SECONDS = 180`), `Error::preparing()`, `.failures/<id>.json`, wired `kick_preparation` and HTTP routes, updated `harnx-review-client.py`, added `preparing` tests. Verified by Argus (PASS, 302/302 nextest, 34/34 Python client, 0 rustqual added).
- [x] **T4: UI waiting state for `preparing`** — `completed`. Implemented `retryWhenReady`, compare/reopen waiting state, `FileFetchScheduler` slot-free preparing wait, mutation error message, and Vitest specs (`preparingRetry.spec.tsx`). Verified via `tsc`, `vitest`, `oxlint`, `build`, `umask 0002 && pnpm test:e2e`.

## Decisions and learnings
- **Implementation & API details**:
  - `WriteLease` holds only the per-OFD write `flock` fd (`Entry.checkout` mutex serializes `Source::Local` only, so a detached managed clone never blocks `WORKTREE` comparisons).
  - `clone_repository` holds `.maintenance.lock` through `read_exclusive_within` (10s cap) and `publish_stage` so concurrent cold clones cannot exceed `max_repositories` or undercount live stage bytes; on staging failure or publish timeout, `maintenance` is dropped before `remove_tree`.
  - Transient `lock_busy` and `git_failed` outcomes are excluded from `.failures/<id>.json` and map to `503 preparing` (`contended`) rather than poisoning other workers; `branch_tip` retry exhaustion also returns `503 preparing`.
  - Binding seqlock `completed(binding)` computes `inventory_generation.saturating_sub(u64::from(publishing))`, allowing readers that observe a live publication to skip duplicate fetches once that publication finishes while still repairing `publishing: true` left by a killed writer.
  - Because `open_lock_file` opens a fresh descriptor per acquisition, cross-process supervisor/inheritance and multi-process race tests spawn separate worker processes (`shared_cache::worker_entry`).
  - `fixture_config` defaults `prepare_wait` to 120s and `failure_backoff` to 0 so pre-existing tests remain single-request synchronous; `preparing` tests shorten `prepare_wait` and assert barrier ordering rather than wall-clock ceilings.
- **Origin/main integration (#3527 plan review)**:
  - Reconciled `tools.rs` to keep both `link_deadline` and `plans` (`put_for(&linked.target)`), shared `git::supervise()` in `tests/support/fixture_cli.rs` across both smoke and plan fixtures, updated `tests/local_plan_fixture.rs` to `CacheLocation::Root`, and narrowed `preparingRetry.spec.tsx` to the `commit` target union.
- **Verification**:
  - Approved after cycle 2 review fixes and post-merge (`78d2b5b51`) verification: `cargo build --workspace --all-targets`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run -p harnx-review` (377/377), `cargo xtask quality` (0 added), `python3 scripts/check_changesets.py`, `review-web` `tsc`/`vitest` (151)/`oxlint`/`build`/`e2e` (2/2), and `harnx-review-client.py` tests (34/34).
- **Non-blocking follow-ups noted during review**: warm last-slot/tombstone test coverage, Windows 120s fetch deadline / read-only `remove_tree`, supervisor exit 143 classification as `git_failed`, unbounded reopen in handoff, UI 35m cap vs >60m server preparing, and `wait-review-channel.sh` `review_preparing` handling.
