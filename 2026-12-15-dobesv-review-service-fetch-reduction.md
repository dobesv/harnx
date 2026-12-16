# Review waiter and service: honor 429 retry hints and cut redundant fetches

> Waiter honors `github_rate_limited` retry hints without consuming the 3-failure budget; review service/UI drop per-request duplicate authorization, per-file git recomputation and eager diff loading, with a fixture-based before/after measurement.

## Summary
Agents waiting on PR reviews (`wait-for-pr-stable.sh` → `wait-review-channel.sh`) fail during short GitHub throttling windows because a 429 from the review service is treated as an ordinary failure and its retry hint is discarded. Separately, the review service and web UI repeat GitHub authorization and whole-PR git work for every file and load every file eagerly, which makes large PRs slow and burns GitHub rate limit. Phase 1 fixes the waiter; Phase 2 removes the redundant work and measures it on a large fixture PR.

## Issue
https://github.com/dobesv/harnx/issues/3461 (follow-up to #3304 spec and #3449, merged as `e1bb69432`).

## Context

### Goals and Non-Goals
Goals:
- R1: A 429 `github_rate_limited` response keeps its error code and its `retry_after_seconds` hint through `harnx-review-client.py` to the waiter.
- R2: Throttled polls do not change the waiter's three-failure counter. Ordinary failures still count and still exit `REVIEW_CHANNEL_UNAVAILABLE` after three without an intervening successful `comments` call.
- R3: After a throttled poll, the next review poll happens no earlier than the hint (never shortened, per the service README), and the overall waiter deadline still ends the wait with the existing outcome. No review poll happens after the deadline.
- R4: Each browser/machine request authorizes against GitHub once per side (user or machine scope, plus backend), not again inside the service.
- R5: Per-file requests no longer recompute the whole-PR git listing or merge-base check for a SHA tuple that was already verified.
- R6: The web UI fetches file contents only for cards that are visible or near the viewport, plus explicit expand and Retry, all through one bounded scheduler.
- R7: GitHub request counts and git subprocess counts are measured on a ~200-file fixture PR before and after, and the after numbers become regression budgets.
- R8: Repeated NATS reads for the same review are deduplicated where safe: reconcile refetches use one fenced viewed+review read instead of two requests (D12), and lazy loading avoids per-file session reads for unseen files. Generation fences stay.

Examples:
- Four consecutive 429s with `retry_after_seconds: 2`, then success: each throttled poll prints a distinct throttled status, the gap between review requests is ≥ max(poll_seconds, 2)s, no `retry N/3` line, waiter continues.
- Three consecutive 500s: `REVIEW_CHANNEL_UNAVAILABLE`, exit 1, as today.
- Mix throttle, 500, throttle, 500, 500 (no `comments` success between): exits unavailable on the third 500.
- 429 with hint 3600 and 30s before deadline: waiter is sleeping when `_deadline` fires; output is the existing `PR_PENDING` / `reason=max_wait_exceeded` / `state=pending`, exit 2, on the existing stream (stderr under `HARNX_TOOL_PROTOCOL=jsonl`, stdout otherwise); no review request after the throttled one.
- Throttled review while `gh` reports the PR MERGED: the waiter does not report `pr_merged` while the review channel is unhealthy (existing "A configured channel outage cannot become a healthy GitHub terminal result" gate); it reports it once a review poll succeeds, or the deadline fires.
- 429 with missing, non-numeric, negative or greater-than-u64 hint: ordinary counted failure (the service always sends a valid u64, so this is defensive).

Non-goals:
- No cross-request cache of GitHub authorization or commit verification (D1). Machine `read` polls keep their per-poll GitHub calls.
- No retry/sleep/queue logic in the service.
- No changes for #3458 (duplicate writes on 429), #3459, #3460 or #3462 items, including the `web-e2e.yml` path filter and queued `putViewed` during cooldown.
- No removal of NATS fence reads in `reviews/viewed.rs`, `reviews/api/browser.rs::create` or `reviews/store.rs::open_review`.
- No new configuration knobs.

### Repository Knowledge
Waiter and client:
- `wait-review-channel.sh` `review_failure()` special-cases only `review_output_too_large`; all other failures `review_errors++` against hardcoded 3 and set `review_healthy=0`. `url` and `comments` failures both use it. `review_errors=0` only after `comments` succeeds.
- `wait-for-pr-stable.sh`: `poll_review_channel` at loop top, then `gh pr view`/`gh pr checks`, then the gate `if ((review_configured && !review_healthy)); then sleep_until_next_poll; continue; fi` before the CLOSED/MERGED `case`. `sleep_until_next_poll` runs `sleep "$poll_seconds"`. `wait-review-channel.sh` `review_github_target` also sleeps.
- Hint was lost in `harnx-review-client.py` `request()`: curl `--write-out "\n%{http_code}"`, no headers; non-200s with an `error` outside `(review_output_too_large, review_conflict, review_expired, review_unavailable, comment_not_submitted)` became `review_http_error`. `ClientError.result` has `{error, message, url}`.
- Service 429 (`crates/harnx-review/src/error.rs`): status 429, `Retry-After: <u64>`, body `{"error":"github_rate_limited","message":...,"retry_after_seconds":<u64>}`.
- `run_deadline` (`harnx-review-client.py`): child in new session, SIGKILL process group on timeout, prints `PR_PENDING\nreason=max_wait_exceeded\nstate=pending` (stderr if jsonl, else stdout), exit 2.

Service:
- Security contract: README authorization section and `src/auth/authorization.rs` ("No positive repo-grant cache: canonical identity and both Contents probes run on every read").
- `Auth::browser_for_session` (`auth/authorization.rs`) authorizes user side (`selector.authorize(.., Some(user_token))`) and service side (`selector.authorize(.., None)`), checks `verify_repository_ids`, and returns `BrowserGrant`.
- `Service::verified_snapshot` (`service/snapshot.rs`) previously called `github.authorize(&snapshot.repo.name, Some(&snapshot.head_sha))` and `Service::compare` (`service/comparison.rs`) previously called `github.authorize(&request.repo, Some(&request.head))` despite the gate already probing the backend side.
- Per file request git work: `ensure_commits`, `merge_bases` (`git merge-base --all`), `pinned_files` -> `diff::committed_files` (`ls-tree` x2, `diff --raw -M`, `diff --numstat -M`), and `cat-file`.

NATS:
- Fence reads (keep): `read_viewed_with_review` second `require`, `put_viewed` `require`s, `browser::create` pre-file `require` + CAS, `open_review` post-write reread.
- Each request reads `sessions` KV once for auth (per-request auth; not cacheable under D1).
- UI skips redundant `getReview`+`getViewed` pairs when the `events` `initial`/`reconcile` tuple matches applied state.

UI (`review-web/`):
- Previously `App.tsx` had an eager `useEffect` queueing every non-collapsed file without content.

Measurement:
- `Service.git.metrics.commands` (`GitMetrics`, `src/git.rs`) counts git subprocesses. `OAuthState` middleware records GitHub requests by route template and side.

### Decisions and Design
Flow diagram: [Waiter poll outcome flow, rev 3](visual-7f678cce1ad1bab626c1b8c81b304b70202cdef2e00fdb8e4a081b12f84b760b.html).

Phase 1:
- D1 — Keep zero positive grant TTL. "Cache or deduplicate" is satisfied by in-request dedupe plus SHA-keyed git caching.
- D2 — Hint source is the JSON body `retry_after_seconds`; no curl header capture.
- D3 — Validation in Python: accept a non-negative integer <= 2^64-1; anything else on a 429 is an ordinary counted failure. Computing max(poll_seconds, hint) and waiting happen in the Python helper from D5a.
- D4 — `_deadline`/`run_deadline` stays the only deadline owner and result formatter.
- D5 — Throttled poll sets `review_healthy=0` (keeps the terminal-state gate) without touching `review_errors`. Main loop `sleep_until_next_poll` is the only place that consumes the pending hint. `review_github_target` runs inside `$(...)`, so its PR-discovery retry keeps plain `sleep "$poll_seconds"`.
- D5a — Portable, range-safe backoff via `harnx-review-client.py` helper subcommands (`_throttle_hint` and `_sleep_at_least`) using `Fraction` on a monotonic clock in bounded chunks.
- D6 — Distinct status line: `Review channel throttled, retrying in Ns`.

Phase 2:
- D7 — Request-scoped authorization proof (`AuthorizedRepository { repository, reference }` and `RepoAccess<'a> { Proven(&AuthorizedRepository), Checked(u64) }`). Browser and machine gates pass the proof down (`BrowserGrant.authorized: Option<AuthorizedRepository>`, `Some` from `Auth`, `None` in `LocalAccess` falling back to `RepoAccess::Checked`); `Service::compare_with`, `Service::file_with`, and `Service::verified_snapshot_with` reuse it when repo id, ref, and canonical locator name match (and re-authorize by locator name on name mismatch while requiring matching repo id).
- D8 — Bounded in-memory memo `CommittedMemo` (64 comparisons / 16,000 file entries LRU) on `Service` holding positive `merge_bases` verification and `Arc<Vec<FileEntry>>` from `committed_files` for managed committed comparisons (`!handle.local`, non-worktree), consulted only after authorization and `ensure_commits` succeed.
- D9 — Single comparison-scoped `FileFetchScheduler` in `review-web/src/lib/fileScheduler.ts` (`FILE_FETCH_CONCURRENCY = 4`, `FILE_PREFETCH_ROOT_MARGIN = '400px 0px'`, `FILE_FETCH_TIMEOUT_MS = 60_000`) driven by `IntersectionObserver`, expand, `FileTree` selection, and Retry.
- D10 — Gate-level measurement (`crates/harnx-review/tests/it/request_budget.rs`) on a 206-file fixture PR through `ReviewFixture` (`Auth::protect`), with exact assertions on GitHub route counts and `GitMetrics` deltas.
- D11 — Two PRs: PR A (Phase 1) "Part of #3461"; PR B (Phase 2) "Closes #3461".
- D12 — `GET /api/reviews/{repo_id}/{head}/viewed` returns additive `review` field from `read_viewed_with_review` (`ViewedWithReview`); `refetchReviewAndViewed` uses one `getViewed` call when `review` is present, falling back to `getReview` when absent and running generation discovery only on `410 review_expired`.

## Tasks

### Phase 1 — Waiter honors 429 hints (PR A)
- [x] T1 (`completed`): Client and waiter handle `github_rate_limited` with retry hint. Implemented `_throttle_hint` and `_sleep_at_least` in `harnx-review-client.py`, throttled branch in `wait-review-channel.sh`, hint consumption in `wait-for-pr-stable.sh`, docs, changeset, and unit/contract tests.

### Phase 2 — Cut redundant work (PR B)
- [x] T3 (`completed`): Measurement harness and baseline (`crates/harnx-review/tests/it/request_budget.rs` and `tests/it/nats_auth/fixture/recording.rs`), capturing unmodified baseline counts across cold/warm browser workload and focused routes.
- [x] T4 (`closed`): Service removes duplicate authorization and per-file whole-PR git work (`AuthorizedRepository`, `RepoAccess`, `CommittedMemo`, `ViewedWithReview` additive `review` field, HTTP proof/memo tests in `review_proof.rs`, exact budgets in `request_budget.rs`, docs, changeset).
- [x] T5 (`completed`): UI loads file contents lazily through one scheduler (`FileFetchScheduler`, `IntersectionObserver` in `DiffWorkspace.tsx`, `ViewedVersion.review` single-GET reconcile in `App.tsx`, Vitest specs in `fileScheduler.spec.tsx` and `reviewApp.spec.tsx`, packaged e2e, docs, changeset).

## Decisions and learnings

### T1 (Phase 1)
- `retry_hint()` accepts only `type(v) is int` (bool excluded) in `0..2^64-1`. `_throttle_hint` / `_sleep_at_least` dispatch before argparse and use `Fraction` arithmetic on a monotonic clock in <=60s chunks.
- `review_github_target` runs inside `$(...)`, so it never touches main-shell `review_retry_hint` and keeps plain `sleep "$poll_seconds"`.

### T3 Baseline & T4 Service Optimizations
Before → after counts on the 206-file fixture PR (`crates/harnx-review/tests/it/request_budget.rs`):
- Cold compare: GitHub `3 user + 8 backend (11)` → `3 user + 5 backend (8)`, git `12` → `12`
- Cold first file (`added.txt`): GitHub `3+6 (9)` → `3+3 (6)`, git `13` → `8`
- Warm file added/deleted (x201): GitHub `3+6 (9)` → `3+3 (6)`, git `13` → `8`
- Warm file edit/rename (x2): GitHub `3+6 (9)` → `3+3 (6)`, git `15` → `10`
- Warm file binary/large (x2): GitHub `3+6 (9)` → `3+3 (6)`, git `11` → `6`
- Warm total (205 files): GitHub `615+1230 (1845)` → `615+615 (1230)`, git `2665` → `1640`
- `api/snapshot`: GitHub `3+6 (9)` → `3+3 (6)`, git `11` → `6`
- `api/reviews/open`: GitHub `4+7 (11)` → `4+4 (8)`, git `11` → `6`
- Machine `url` cold: GitHub `0+8 (8)` → `0+5 (5)`, git `12` → `12`
- Machine `url` warm: GitHub `0+7 (7)` → `0+4 (4)`, git `8` → `8`
- Comment create: GitHub `4+7 (11)` → `4+4 (8)`, git `13` → `8`

Key implementation learnings:
- `compare_with` rejects `request.repo_id != access.repo_id()` before calling `backend_repository`, avoiding an unnecessary GitHub probe on mismatched repo ids.
- `CommittedMemo` stores `Arc<Vec<FileEntry>>` and uses method names `lookup`/`record`/`stored` (instead of `get`/`insert`/`len`), and `snapshot.rs`/`memo.rs` use `.into()`/`.clone()` instead of `Arc::new`/`Arc::clone` to avoid `rustqual` `iosp` bare-name collisions.
- `WrongRefGate` test wrapper verifies that a mismatched proof ref is rejected with `403 repository_access_denied` at the HTTP boundary with 0 git commands and 0 service probes.
- Added `(package(harnx-review) & binary(it) & test(/^(request_budget|review_proof)::/))` to `broker-e2e` filters in `.config/nextest.toml`.
- Rebase onto `origin/main` (`970f75f68`, including `#3502`/`#3503`/`#3505`/`#3508`) kept `.config/nextest.toml`'s `local_mode::` group alongside `request_budget|review_proof` and made `BrowserGrant.authorized` an `Option<AuthorizedRepository>` (`BrowserGrant::repo_access()` returns `Proven` when `Some` and `Checked(repository.id)` when `None`, so `LocalAccess` falls back to checked service authorization); all `request_budget` and `review_proof` counts remain unchanged.

### T5 UI Scheduler & Reconcile
- 200-file comparison, fixed initial viewport (6 visible/near cards, 1 collapsed as viewed): `199` → `5` `POST /api/file` requests on load (max 4 in flight).
- Reconcile SSE invalidation: `2` GETs (`getReview` + `getViewed`) → `1` GET (`getViewed` with embedded `review`), falling back only when `review` is absent or on `410 review_expired`.
- `FileFetchScheduler.detachSnapshot()` clears snapshot/file map/order synchronously inside `bumpReadEpoch()` so observer callbacks before React passive effects flush cannot dispatch stale reads under the new epoch.
- `fetchSingleFile` uses `globalThis.setTimeout` + `AbortController` (`FILE_FETCH_TIMEOUT_MS = 60_000`) rather than `AbortSignal.timeout()` so per-request timeouts are deterministic under Vitest fake timers and distinguishable via `timedOut`.
- `DiffWorkspace` emits initial no-`IntersectionObserver` visibility inside `useEffect` (not during `registerCardNode` ref attachment) because child ref callbacks run before `App`'s `useLayoutEffect` initializes `fileSchedulerRef`.
- `viewedSettledRef` gates visibility prefetch until initial `getViewed` settles so collapsed viewed cards are not prefetched before viewed state arrives.
