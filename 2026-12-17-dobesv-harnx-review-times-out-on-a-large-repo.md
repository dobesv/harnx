# harnx-review: avoid reviews_link timeouts on large repos

> API-only reviews_link; one shared cache at ~/.cache/harnx-review with in-place warm fetches and cross-process locks; detached background clone; 503 preparing + UI waiting state. Also fixes #3526 (no cache permission checks) and raises idle TTL to 14 days.

# harnx-review: stop reviews_link timing out on large repositories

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

Examples:
- An agent calls `reviews_link` for SmartestEdu/app with a cold cache. It gets the URL in a few seconds, and a background clone starts. The user opens the URL and sees "Cloning repository…", then the diff appears when the clone is published.
- A second worker process calls `reviews_link` for the same repo while the first clone is running. It gets a URL immediately and doesn't start a second clone. Its browser requests get `503 preparing` until the clone is published.
- A worker restarts after the clone finished. The next review of that repo uses the existing clone in `~/.cache/harnx-review/<repo_id>`, plus at most an in-place fetch.
- A new branch head was pushed. One worker fetches it in place while another worker is serving files from the same clone; the reads keep working.
- A warm fetch is cancelled or fails halfway. The clone keeps serving the commits it already had.
- `reviews_link` with `head` = a branch that doesn't exist → `ref_unavailable` error, not a link to the default branch.
- Repo over 2 GiB: the background job fails `check_size`. The routes return the real error (not `preparing` forever), and repeated requests within a backoff window return the recorded failure instead of re-cloning.

### Repository Knowledge
Full provenance-bearing research is in the plan note `repository-knowledge`. Key points (checkout `0106ed278`; crate `crates/harnx-review`):
- **Conventions:** Tokio, `anyhow`, changesets required, `cargo nextest run` (never `cargo test`), integration tests in `crates/harnx-review/tests/it/`.
- **Why the link blocks:** `TOOL_TIMEOUT_SECS = 60` (`src/tools/specs.rs`). `ReviewTools::link` calls `github.authorize` then `service.compare` (`cache.acquire` → `publish_clone` → `pin_comparison` → `comparison_files` → `branch_context` → `pr_links`). Git children use `kill_on_drop(true)`. `GIT_TIMEOUT_SECONDS = 120`, `HTTP_DEADLINE_SECONDS = 180`.
- **What the URL needs:** `snapshot_url` builds `/<owner>/<name>/compare/<base_sha>...<head_sha>?repo_id&merge_base_sha[&base_label][&head_label]`. `open_review` needs `ReviewTarget::Commit{repo_id, head_sha}`, `Repository` and URL. All come from GitHub API (`authorize`, `verified_commit`, `comparison_merge_base`).
- **Cache before change:** `cache/privacy.rs` enforced `0o700` root, no symlinks, trusted ancestors, `.owner.lock`. Local mode used per-process `instances/i-<16hex>`. Warm updates used `StagedClone::stage_managed` rename-away. Idle TTL was 7 days.

### Decisions and Design
Visual: [Clone preparation flow and compare waiting-state mockup](visual-6f0b1643288fc11f88fd3d44ae6a9700733f4bf5659f9ecdfe562b497c144622.html).
- Section 1 shows the three compare-view states in `.rv-loading-panel`.
- Section 2 shows the request flow (text in D4/D7 wins where diagram differs).

User decisions:
- **U1** Share clones across processes and restarts on a host.
- **U2** SmartestEdu/app (~few hundred MB) triggered this; size caps stay (2 GiB repo, 10 GiB cache, 128 repos).
- **U3** No legacy migration or cleanup code; old `instances/` deleted manually. Default shared root `dirs::cache_dir()/harnx-review` (`~/.cache/harnx-review`).
- **U4** Warm updates fetch in place rather than renaming `<repo_id>` away.
- **U5** Fold #3526: remove cache-directory permission checks from code; move multi-user guidance to docs.
- **U6** Raise idle cleanup TTL default from 7 days to 14 days.

Agent decisions:
- **D1 API-only link.** Validate → `authorize` → resolve head & base via `refs/heads/<name>` or OID → `comparison_merge_base` → `BranchContext` → `snapshot_url` → `open_review` → registration `put` → fire-and-forget preparation kick. GitHub phase bounded by aggregate deadline (40s) inside 60s tool timeout.
- **D2 Shared root and layout.** Local mode uses `<base>/harnx-review` (or explicit `--cache-root` with shared semantics); remove `CacheLocation::Instances` and `src/cache/instances.rs`. `.owner.lock` is shared in local mode, exclusive in hosted mode. Layout: `<repo_id>/`, `.owner.lock`, `.maintenance.lock`, `.locks/<repo_id>.{read,write}.lock`, `.failures/<repo_id>.{json,condemned}`, `.clone-<repo_id>-<nonce>`, `.evict-<repo_id>-<nonce>`.
- **D4 Locking and in-place warm fetches.** Lock order: `write` → `maintenance` → `read` exclusive. Readers hold `.locks/<repo_id>.read.lock` shared; writers hold `.locks/<repo_id>.write.lock` exclusive; growing fetches and sweep/eviction hold `.maintenance.lock` exclusive. Handoff rule drops read lease before electing/waiting on a writer. Write order: recover → `maintenance` + quota admission → fetch objects only → `check_size` (condemn before ref publication if over cap) → publish tracking/proof refs (`inventory_generation` + `publishing` seqlock) → write `last_fetch`. Named-branch reads require published-root reachability. Condemned oversize deletion waits for exclusive read, deletes in place, then clears marker.
- **D5 Binding sidecar.** Only writers rewrite `harnx-review-binding.json` via unique temp + rename. LRU tracking via `<repo>/harnx-review-used` mtime without rewriting JSON. Binding carries `inventory_generation` and `publishing` for the missing-branch seqlock.
- **D6 Sweep and quota.** Admission counts published/condemned repos, `.evict-*` tombstones, and `.clone-*` stages under `maintenance`. Every warm-fetch exit runs `check_size`. `policy::CACHE_IDLE_SECONDS = 14 * 86_400`, referenced by Clap `--cache-idle-seconds`. Reclaim checks LRU marker under victim locks.
- **D7 Preparation and `preparing`.** Read first under shared read lease; on missing repo/SHA or due refresh, join or spawn detached `tokio::spawn` writer job owning `WriteLease` (short `prepare_wait`, then `503 preparing`; freshness-only refreshes serve current data immediately). Writer-lifetime invariant: git writer children inherit lock FDs and run under a surviving supervisor with process-group deadline (`1800s` fetch timeout + `2s` grace on Linux; best-effort on non-Linux) plus low-speed limits. Bounded in-process writer jobs (`WRITER_JOBS = 4`). Repo-wide cold/oversize failures record `.failures/<repo_id>.json` backoff (`180s`); transient contention (`lock_busy`) and `git_failed` are not persisted; per-pin failures stay in memory. Machine client `harnx-review-client.py` `url` retries `preparing` under a 240s monotonic deadline.
- **D8 `preparing` wire contract.** HTTP 503 with `Retry-After` and `{"error":"preparing","message":"cloning repository; retry shortly","retry_after_seconds":2}`.
- **D9 UI.** `review-web` retries `503 preparing` on compare, reopen + `reviews/open` (showing cloning state in `.rv-loading-panel`, 35m cap) and in `FileFetchScheduler` (releasing in-flight slot before backoff sleep, keeping 60s per-attempt timeout, cancelling offscreen/cooldown retries cleanly). Comment mutations show a retryable error without auto-replay.
- **D10 Hosted mode** shares D1/D4/D7/D8/D9 while keeping exclusive `.owner.lock`.
- **D11 No cache permission enforcement (#3526).** Remove mode/ownership/ancestor/NSS checks (`prepare_root` creates missing dirs with `0700`, canonicalizes, requires dir, opens `.owner.lock`). Keep path-safety guards (`O_NOFOLLOW` on lock files, symlink checks on `.locks`/`.failures` and inside cache, worktree/asset confinement, credential isolation). Docs document operator responsibility and multi-user isolation.

## Tasks
- [x] T1: API-only `reviews_link` (`completed`, verified PASS) — `Service::pin_from_github` (`src/service/link.rs`), `policy::LINK_GITHUB_SECONDS = 40`, `kick_preparation` hook.
- [x] T5: Remove cache permission enforcement (#3526) (`completed`, verified PASS) — simplified `cache/privacy.rs`, `tests/it/permissive_paths.rs`, doc and changeset updates.
- [x] T2: Shared cache root, in-place warm fetches, cross-process locks, 14-day TTL (`completed`, verified PASS) — shared local root, `.locks/` flock leases, in-place warm fetch, seqlock, `harnx-review` git supervisor, condemned deletion, 14-day TTL, `tests/it/shared_cache.rs` & `shared_cache_races.rs`.
- [x] T3: Detached preparation and `503 preparing` (`completed`, verified PASS) — `cache/jobs.rs` detached job registry, `Error::preparing()`, `.failures/` backoff, `harnx-review-client.py` retry loop, `tests/it/preparing.rs`.
- [x] T4: UI waiting state for `preparing` (`completed`, verified PASS) — `review-web` `retryWhenReady`, `.rv-loading-panel` cloning state, `FileFetchScheduler` backoff/eligibility, `preparingRetry.spec.tsx`.

## Decisions and learnings
- **Plan revisions & alignment:** Initial Oracle/Momus discussions considered rename-away warm updates and omitting `0700` creation defaults; final decisions adopted in-place warm fetches (U4/D4), `DirBuilder::mode(0o700)` for newly created directories with zero existing-path checks (D11), and manual `rm -rf ~/.cache/harnx-review/instances` cleanup (U3).
- **T1 (`reviews_link`):** `ReviewTools::link` validates `CompareRequest`, bounds `pin_from_github` with `link_deadline` (40s → `504 github_timeout`) before `open_review`/`registrations.put`, and triggers `kick_preparation` after registration. Branch-only lookups (`refs/heads/<name>`) map tag-only names to `ref_unavailable`; compare 404 `"No common ancestor between …"` maps to `Error::invalid`.
- **T5 (#3526):** `prepare_root` creates missing directories with `0o700`, canonicalizes (allowing symlinked roots/ancestors), and opens `.owner.lock`. `tests/it/permissive_paths.rs` verifies child-process startup under `umask 0002` and `0775` ancestors outside `0700` tempdirs (using `sh -c 'umask 0002 && exec "$@"'` to avoid unsafe `pre_exec`).
- **T2 (Shared cache & supervisor):** `WriteLease` holds per-OFD write flock only (`Entry::checkout` mutex reserved for `Source::Local`). `clone_repository` holds `.maintenance.lock` through `read_exclusive_within` (10s) and `publish_stage`. `branch_tip` uses `completed(binding) = inventory_generation - publishing` so readers join live publications without duplicate fetches. Write-capable git runs via re-exec'd `harnx-review` supervisor inheriting lock FDs (`FD_CLOEXEC` cleared) in its own process group (`PR_SET_CHILD_SUBREAPER` on Linux, `1800s` + `2s` grace).
- **T3 (Detached jobs & machine client):** `PREPARE_WAIT_MILLIS=3000`, `PREPARING_RETRY_SECONDS=2`, `WRITER_JOBS=4`, `PREPARE_FAILURE_BACKOFF_SECONDS=180`. `lock_busy` and `git_failed` never persist to `.failures/` and map contended outcomes to `preparing`; `branch_tip` retry exhaustion also returns `503 preparing`. `probe()` checks dir presence only; `try_elect()` detects running writers. `harnx-review-client.py` `url` retries `preparing` up to 240s; reply/resolve stay single-attempt.
- **T4 (`review-web`):** `retryWhenReady` enforces a 35m `PREPARING_MAX_WAIT_MS` across compare and reopen+open, honours `retryAfterSeconds`, aborts on epoch change or deadline expiry, and surfaces timeout errors cleanly. `FileFetchScheduler` releases `inFlight` before `preparingWait`, cancels offscreen visibility retries (`ineligible`) and cooldown-aborted queued retries while preserving `priority` retries across cooldown, and clears `preparingHistory` via shared `cancelPreparingRetry`.
- **Integration with `origin/main` (#3527, #3532) & PR #3531 review fixes:**
  - Merged/rebased cleanly onto `origin/main` (`e0564f3b`, #3532). `ReviewTools` preserves both `link_deadline` and `#3527` plan links; `tests/support/fixture_cli.rs` initializes `git::supervise()`.
  - Fixed `Source::Local` blocking on managed `WriteLease`, cold-clone `maintenance` release gap before `publish_stage`, spurious `.failures` persistence on `lock_busy`/`git_failed`, and load-dependent test timing assertions.
  - Addressed PR #3531 review/CI feedback: moved `advance_feature` to portable `fixtures`, derived git operation deadlines from `Supervision` across platforms, scoped `#[cfg(target_os = "linux")]` / `#[cfg(unix)]` platform code, retained lock guards in async callers through `clear_condemned` (passing clones to blocking `remove_tree`/cleanup closures so locks survive waiter cancellation and normal completion), re-scanned the full `ensure_commits` pin set after every handoff and under the final read lease, pruned all expired in-memory failure entries on lookup/insert, prefixed NATS-using `permissive_paths` tests with `nats_`, stabilized shared-cache tests, and updated `docs/development/{testing,web}.md`, `crates/harnx-review/README.md`, and `docs/deployment/review.md` (documenting root-wide `.maintenance.lock` scope, Unix-qualified supervisor vs Windows Job Object behavior, safe rollback via draining writers and a fresh private cache root, and operator permissions for default/temp-fallback roots).

## Verification Summary
- Workspace `cargo fmt --all --check`, `cargo build --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask quality --base origin/main` (0 added, 1 resolved), `python3 scripts/check_changesets.py`, `git diff --check`, and Windows GNU `cargo check -p harnx-review --all-targets --target x86_64-pc-windows-gnu` passed.
- `cargo xtask test` (5027 passed, 2 skipped), `cargo nextest run -p harnx-review` (382/382 passed), 20x stress runs on condemned cleanup and shared-cache/preparing tests, `review-web` (`tsc -b`, `vitest` 158 tests, `oxlint`, `build`, 2 E2E specs), and `test_harnx_review_client.py` (34 passed) all passed.
