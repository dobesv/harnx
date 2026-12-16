# Review waiter and service: honor 429 retry hints and cut redundant fetches

> Waiter honors `github_rate_limited` retry hints without consuming the 3-failure budget; review service/UI drop per-request duplicate authorization, per-file git recomputation and eager diff loading, with a fixture-based before/after measurement.

## Summary

Agents waiting on PR reviews (`wait-for-pr-stable.sh` -> `wait-review-channel.sh`) fail during short GitHub throttling windows because a 429 from the review service is treated as an ordinary failure and its retry hint is discarded. Separately, the review service and web UI repeat GitHub authorization and whole-PR git work for every file and load every file eagerly, which makes large PRs slow and burns GitHub rate limit. Phase 1 fixes the waiter; Phase 2 removes the redundant work and measures it on a large fixture PR.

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

Non-goals:
- No cross-request cache of GitHub authorization or commit verification (D1). Machine `read` polls keep their per-poll GitHub calls.
- No retry/sleep/queue logic in the service.
- No changes for #3458 (duplicate writes on 429), #3459, #3460 or #3462 items, including the `web-e2e.yml` path filter and queued `putViewed` during cooldown.
- No removal of NATS fence reads in `reviews/viewed.rs`, `reviews/api/browser.rs::create` or `reviews/store.rs::open_review`.
- No new configuration knobs.

### Decisions and Design

Flow diagram: [Waiter poll outcome flow, rev 3](visual-7f678cce1ad1bab626c1b8c81b304b70202cdef2e00fdb8e4a081b12f84b760b.html).

Phase 1:
- D1: Keep zero positive grant TTL. "Cache or deduplicate" is satisfied by in-request dedupe plus SHA-keyed git caching.
- D2: Hint source is the JSON body `retry_after_seconds`; no curl header capture.
- D3: Validation in Python: accept a non-negative integer <= 2^64-1; anything else on a 429 is an ordinary counted failure. Computing `max(poll_seconds, hint)` and waiting happen in Python.
- D4: `_deadline`/`run_deadline` stays the only deadline owner and result formatter.
- D5 / D5a: Throttled poll sets `review_healthy=0` without touching `review_errors`. Main-shell `sleep_until_next_poll` consumes the pending hint via a chunked monotonic wait helper (`_sleep_at_least`); `review_github_target` inside `$(...)` keeps plain `sleep`.
- D6: Distinct status line `Review channel throttled, retrying in Ns`.

Phase 2:
- D7: Request-scoped authorization proof (`AuthorizedRepository { repository, reference }`, constructible only in `auth`). Browser and machine gates attach the proof; `Service::compare_with`, `Service::file_with`, and `Service::verified_snapshot_with` reuse it when repository id, ref, and canonical name match, falling back to name-based re-authorization on locator name mismatch and rejecting mismatched id/ref with `403 repository_access_denied`.
- D8: Bounded in-memory LRU memo (`CommittedMemo`, 64 comparisons / 16,000 file entries) of verified merge-base checks and `committed_files` results for **managed** committed comparisons, keyed by `(repo_id, base_sha, head_sha, merge_base_sha)` and consulted only after authorization and `ensure_commits` succeed. Configured-local checkouts and worktrees always recompute.
- D9: Comparison-scoped `FileFetchScheduler` in `review-web/src/lib/fileScheduler.ts` driving `IntersectionObserver` (`400px` root margin), expand, `FileTree` jump, and Retry with max 4 in flight, 60s per-file timeout, priority queue, epoch cancellation, and cooldown/429 handling.
- D10: Gate-level measurement harness (`crates/harnx-review/tests/it/request_budget.rs`) on a 206-file fixture PR using `ReviewFixture` (`Auth::protect`), recording GitHub requests by route/side and git `GitMetrics.commands` deltas.
- D11: Two-PR delivery (PR A for Phase 1, PR B for Phase 2 closing #3461).
- D12: `GET /api/reviews/{repo_id}/{head}/viewed` returns the fenced `ReviewVersion` as an additive `review` field; `refetchReviewAndViewed` uses one `getViewed` call when `review` is present, falling back only when `review` is absent or on `410 review_expired` (or transient non-429/401/403/404-ref_unavailable errors).

## Tasks

- [x] **T1** (`completed`): Client and waiter handle `github_rate_limited` with retry hint.
  - Client keeps `github_rate_limited` + validated `retry_after_seconds`; internal `_throttle_hint` and `_sleep_at_least` helpers; waiter consumes hint in main-shell `sleep_until_next_poll`.
- [x] **T3** (`completed`): Measurement harness and baseline.
  - Added `crates/harnx-review/tests/it/request_budget.rs` and `tests/it/nats_auth/fixture/recording.rs` and recorded unmodified baseline counts on a 206-file fixture PR.
- [x] **T4** (`closed`): Service removes duplicate authorization and per-file whole-PR git work.
  - Implemented `AuthorizedRepository` / `RepoAccess` (`Proven`/`Checked`), `CommittedMemo`, additive `review` field on `GET .../viewed`, `request_budget` exact assertions, and `review_proof` boundary tests; updated `crates/harnx-review/README.md` and `docs/state-api.md`.
- [x] **T5** (`completed`): UI loads file contents lazily through one scheduler.
  - Added `FileFetchScheduler`, `IntersectionObserver` card visibility tracking, priority queue for expand/`FileTree`/Retry, single-GET reconcile in `App.tsx`, and Vitest scheduler/reconcile/cooldown specs.

## Decisions and learnings

- **Before -> after request budgets (206-file fixture PR via real Auth gate)**:
  - Cold compare: GH 3+8 (11) -> 3+5 (8); git 12 -> 12
  - Cold first file (`added.txt`): GH 3+6 (9) -> 3+3 (6); git 13 -> 8
  - Warm file, added/deleted (x201): GH 3+6 (9) -> 3+3 (6); git 13 -> 8
  - Warm file, edit/rename (x2): GH 3+6 (9) -> 3+3 (6); git 15 -> 10
  - Warm file, binary/large placeholder (x2): GH 3+6 (9) -> 3+3 (6); git 11 -> 6
  - Warm total (205 files): GH 615+1230 (1845) -> 615+615 (1230); git 2665 -> 1640
  - `api/snapshot`: GH 3+6 (9) -> 3+3 (6); git 11 -> 6
  - `api/reviews/open`: GH 4+7 (11) -> 4+4 (8); git 11 -> 6
  - Machine `url` (cold): GH 0+8 (8) -> 0+5 (5); git 12 -> 12
  - Machine `url` (warm): GH 0+7 (7) -> 0+4 (4); git 8 -> 8
  - Comment create: GH 4+7 (11) -> 4+4 (8); git 13 -> 8
- **UI counts (`review-web/`)**:
  - `api/file` requests on load (200-file comparison, fixed viewport): 199 -> 5
  - Reconcile GETs: 2 -> 1
- **Rustqual `iosp` bare-name matching**: Defining methods named `get`/`insert`/`len` on `CommittedMemo` or calling `Arc::new`/`Arc::clone` triggered workspace bare-name matches; renamed memo methods to `lookup`/`record`/`stored` and used `.into()` / `.clone()`, documented in `docs/development/quality.md`.
- **Windows 2 MiB test stack overflow**: Wrapper methods (`compare`, `file`, `verified_snapshot` -> `*_with`) stacked an extra ~38 KB debug future, pushing two `harnx-review` tests over 2 MiB on Windows; fixed by `Box::pin`-ing the inner future at the wrapper.
- **Local mode `BrowserGrant`**: `LocalAccess` constructs `BrowserGrant` without backend auth (`authorized: None`), so `BrowserGrant::repo_access()` returns `RepoAccess::Checked(repository.id)` in local mode and `RepoAccess::Proven` when `Auth` populated `authorized`.
- **UI scheduler and reconcile nuances**:
  - `FileFetchScheduler.detachSnapshot()` clears snapshot state synchronously inside `bumpReadEpoch()` so observer callbacks before passive effects flush cannot dispatch stale reads.
  - File 429 calls `abortForCooldown()` rather than clearing queued priority retries so Retry requests queued behind busy slots run after cooldown ends.
  - Per-file 60s timeouts use `globalThis.setTimeout` + `AbortController` (not `AbortSignal.timeout()`) for deterministic Vitest fake timers.
  - Reconcile stops without a fallback `getReview` on `429`, `401`, `403`, and `404 ref_unavailable`, while transient `getViewed` errors fall through to `getReview` to allow generation discovery.
