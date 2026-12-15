# Review waiter and service: honor 429 retry hints and cut redundant fetches

**Summary:** Waiter honors `github_rate_limited` retry hints without consuming the 3-failure budget; review service/UI drop per-request duplicate authorization, per-file git recomputation and eager diff loading, with a fixture-based before/after measurement.

## Overview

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

Examples:
- Four consecutive 429s with `retry_after_seconds: 2`, then success: each throttled poll prints a distinct throttled status, the gap between review requests is >= max(poll_seconds, 2)s, no `retry N/3` line, waiter continues.
- Three consecutive 500s: `REVIEW_CHANNEL_UNAVAILABLE`, exit 1, as today.
- Mix throttle, 500, throttle, 500, 500 (no `comments` success between): exits unavailable on the third 500.
- 429 with hint 3600 and 30s before deadline: waiter is sleeping when `_deadline` fires; output is the existing `PR_PENDING` / `reason=max_wait_exceeded` / `state=pending`, exit 2, on the existing stream (stderr under `HARNX_TOOL_PROTOCOL=jsonl`, stdout otherwise); no review request after the throttled one.
- Throttled review while `gh` reports the PR MERGED: the waiter does not report `pr_merged` while the review channel is unhealthy (existing channel-outage gate); it reports it once a review poll succeeds, or the deadline fires.
- 429 with missing, non-numeric, negative or greater-than-u64 hint: ordinary counted failure (the service always sends a valid u64, so this is defensive).

Non-goals:
- No cross-request cache of GitHub authorization or commit verification (D1). Machine `read` polls keep their per-poll GitHub calls.
- No retry/sleep/queue logic in the service.
- No changes for #3458 (duplicate writes on 429), #3459, #3460 or #3462 items, including the `web-e2e.yml` path filter and queued `putViewed` during cooldown.
- No removal of NATS fence reads in `reviews/viewed.rs`, `reviews/api/browser.rs::create` or `reviews/store.rs::open_review`.
- No new configuration knobs.

### Flow Diagram

[Waiter poll outcome flow, rev 3](visual-7f678cce1ad1bab626c1b8c81b304b70202cdef2e00fdb8e4a081b12f84b760b.html)

## Design

Phase 1:
- D1: Keep zero positive grant TTL. "Cache or deduplicate" is satisfied by in-request dedupe plus SHA-keyed git caching. A <=60s machine-poll grant cache was considered (saves ~4 GitHub calls per waiter poll) and rejected because it delays revocation and changes a documented security contract.
- D2: Hint source is the JSON body `retry_after_seconds`; no curl header capture.
- D3: Validation in Python: accept a non-negative integer <= 2^64-1; anything else on a 429 is an ordinary counted failure. The client exposes the hint as a decimal integer in its result; Bash does no arithmetic on it. Computing `max(poll_seconds, hint)` and waiting happen in Python.
- D4: `_deadline`/`run_deadline` stays the only deadline owner and result formatter. The waiter doesn't learn the deadline and never exits early on its own; a long hint just means a long sleep, which the supervisor interrupts.
- D5: Throttled poll sets `review_healthy=0` (keeps the terminal-state gate) without touching `review_errors`. The main loop's `sleep_until_next_poll` (called in the main shell, never in a command substitution) is the only place that consumes the pending hint: it waits `max(poll_seconds, hint)` once and clears the hint. `review_github_target` runs inside `$(...)`, so it never reads or clears the hint; its PR-discovery retry keeps plain `sleep "$poll_seconds"`.
- D5a: Portable, range-safe backoff: the throttle wait runs in `harnx-review-client.py` (`_sleep_at_least`), sleeping in bounded chunks on a monotonic clock until at least `max(poll_seconds, hint)` has elapsed. Normal (non-throttled) polls keep `sleep "$poll_seconds"`.
- D6: Distinct status line `Review channel throttled, retrying in Ns`, emitted on the same stream and format as `Review channel failed, retry N/3`.

Phase 2:
- D7: Request-scoped authorization proof (`AuthorizedRepository { repository, reference }`) built only in the auth module and passed to `Service::compare` / `Service::verified_snapshot` instead of re-authorizing, falling back to `github.authorize` only when the locator name differs (verifying matching repo id) and rejecting mismatches.
- D8: Bounded in-memory memo on `Service` (`CommittedMemo`) holding verified `merge_bases` + `committed_files` for managed committed comparisons (`!handle.local`, committed snapshot), consulted only after authorization and `ensure_commits` succeed.
- D9: Comparison-scoped file-fetch scheduler in `review-web` (`FileFetchScheduler`) admitting visibility (`IntersectionObserver`), expand, and Retry with <=4 in flight and <=1 queued/in-flight per file key.
- D10: Gate-level measurement harness (`request_budget.rs`) recording GitHub routes and `GitMetrics.commands` deltas across cold and warm phases of a ~200-file fixture PR.
- D11: Two-PR delivery: PR A (Phase 1) as `Part of #3461`, PR B (Phase 2) closing #3461.
- D12: `GET .../viewed` returns the fenced `ReviewVersion` as an additive `review` field; `refetchReviewAndViewed` uses one `getViewed` call when present and runs generation discovery only on `410 review_expired`.

## Tasks

- [x] **T1: Client and waiter handle `github_rate_limited` with retry hint** (completed, Phase 1 / PR A)
  - Files: `packages/pantheon/scripts/harnx-review-client.py`, `packages/pantheon/scripts/wait-review-channel.sh`, `packages/pantheon/scripts/wait-for-pr-stable.sh`, `packages/pantheon/scripts/test_harnx_review_client.py`, `packages/pantheon/REVIEW-CLIENT.md`, `docs/deployment/review.md`, `.changeset/review-waiter-retry-hints.md`.
  - Outcome: Client preserves `github_rate_limited` and validated `retry_after_seconds`; `_throttle_hint` and `_sleep_at_least` subcommands handle `max(poll, hint)` and chunked monotonic wait; waiter consumes the hint only in main-shell `sleep_until_next_poll` and sets `review_healthy=0` without incrementing `review_errors`. Reviewed and approved (`21baca45e`).

- [x] **T3: Measurement harness and baseline** (completed, Phase 2 / PR B)
  - Files: `crates/harnx-review/tests/it/request_budget.rs`, `tests/it/nats_auth/fixture/recording.rs`, fixture/module wiring.
  - Outcome: Deterministic baseline captured on unmodified service code across a 206-file fixture PR through the real `Auth::protect` gate.

- [x] **T4: Service removes duplicate authorization and per-file whole-PR git work** (completed, Phase 2 / PR B)
  - Outcome: Request-scoped `AuthorizedRepository` proof, `CommittedMemo` for managed committed comparisons, and additive `review` field on `ViewedWithReview`.

- [x] **T5: UI loads file contents lazily through one scheduler** (completed, Phase 2 / PR B)
  - Outcome: `FileFetchScheduler` + `IntersectionObserver` reduces initial `POST /api/file` burst on a 200-file comparison from 199 to 5 requests; `refetchReviewAndViewed` drops from 2 GETs to 1.

## Decisions and learnings

- **Hint validation and Bash safety (T1):** `retry_hint()` in `harnx-review-client.py` accepts only `type(v) is int` (excluding `bool`) in `0..2^64-1`. Any other 429 or invalid hint falls through to `review_http_error` and counts against the 3-failure budget. Internal subcommands `_throttle_hint` and `_sleep_at_least` are dispatched before `argparse` so they do not appear in `--help`. `_sleep_at_least` sleeps in <=60s monotonic chunks using `fractions.Fraction` so float rounding never shortens the wait, and Bash performs no arithmetic on `review_retry_hint`.
- **Subshell boundary in `wait-review-channel.sh` (T1):** `review_github_target` runs inside `$(...)`, so it cannot clear main-shell state; keeping its PR-discovery retry on plain `sleep "$poll_seconds"` avoids double-sleeping or losing the hint.
- **Unbounded hint warning in docs (T1):** `docs/deployment/review.md` and `packages/pantheon/REVIEW-CLIENT.md` note that hints are not capped, so callers must pass `max_wait_seconds` / `--max-wait-seconds` when a review channel is configured.
- **Test coverage and environment gotchas (T1):** `ThrottleContracts` (7 tests covering both `url` and `comments` paths, single-use hint clearing, and poll > hint) and `RetryHintHelper` (6 tests with fake clock/sleep) were added to `test_harnx_review_client.py`. Running `review_client_actual_cli_template_and_cloud_routes` requires `harnx-sandbox-exec` to be built (`cargo build -p harnx-sandbox-common --bin harnx-sandbox-exec`).
- **T3/T4/T5 Phase 2 budgets and learnings:**
  - Warm per-file GitHub requests dropped from 9 (3 user + 6 backend) to 6 (3 user + 3 backend) by eliminating the duplicate backend authorization; warm per-file git commands dropped from 13 to 8 (added/deleted), 15 to 10 (edit/rename), and 11 to 6 (binary/large) via `CommittedMemo`.
  - In `CommittedMemo`, method names like `get`/`insert`/`len` tripped `rustqual` bare-name resolution in unrelated crates, so methods were named `lookup`/`record`/`stored`.
  - `review-web` lazy loading reduced initial `POST /api/file` requests on a 200-file comparison from 199 to 5 and reconcile GETs from 2 to 1.
