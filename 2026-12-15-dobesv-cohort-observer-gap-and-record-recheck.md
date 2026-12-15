# Cohort observer: missing discriminating tests and small cleanups (#3361)

## Goal

Resolve [#3361](https://github.com/dobesv/harnx/issues/3361): add tests that fail when cohort observer protections are removed and fix observer behavior and test fixtures where needed.

## Issue checklist

### Tests

1. In `nats_session/observed/tests/cohort_admission.rs`, inject competing session and neighbor appends on the fenced append's own tail read so the test exercises the CAS retry loop rather than consuming injections during attach or planning.
2. Exercise `SessionObserver::next()` when the incarnation changes or the cohort location closes.
3. Cover `Walked::Short` and missing-entry handling in `nats_session_log/observer/cohort_log.rs`.
4. Cover cohort replay pagination and `ReplayPlan::advance` with interleaved neighbor-session appends.
5. Cover observed cohort open, the legacy orphan probe, and reconnect with a cut from a different incarnation.

### Cleanups

6. Remove the redundant third leader KV read from `capture_cut` for cohort logs; keep legacy stream validation.
7. After checking identity, report a missing cohort entry as `StreamChanged`.
8. Evaluate an exact-subject fast path for cohort wildcard page walks in `nats_session_log/cohort/read.rs`. Keep the wildcard walk (see benchmark and correctness notes below).
9. Make `Fixture::with_layout(true, Cohort)` intercept the actual shared cohort stream rather than the legacy stream.
10. Use distinct session IDs per `cohort_cancel.rs` iteration to avoid location-cache reuse.
11. Fix the sequence probe in `cohort_submit_tests.rs` from 9 to 7. Cover `refresh_identity` in the absent-stream adoption comments and narrow visibility of `check_incarnation`, `cohort_layout_support`, `surface_payload`, and `tool_results`.

## Steps

- Part A: observer fix, fixture cleanups, and admission retry, short page, and missing-entry tests.
- Part B: observer identity, replay, and observed open/reconnect tests; evaluate the cohort walk fast path.
- Pre-submit verification, review, and PR #3486 delivery.
- Follow-up: recheck the session record on short cohort observer pages and refuse entry-number gaps within an observer page (checking gaps before entry incarnation).

## Tasks

No separate task records.

## Decisions and learnings

### Repository baseline

This work follows cohort observer changes in #3295, #3296 (incarnation-specific prefixes), #3369 (pinned append), #3387 (open and identity refresh), and #3441 (cohort defaults). Related compaction work in #3392 did not overlap these files. Keep writer append recovery (#3359), event ticker reads (#3360), and unrelated test hygiene (#3364) separate.

### Admission and identity tests

- `TailGate::watching` with `Watch::AppendTail` picks a `last_by_subj` probe on the watched cohort stream after the planning walk. Admission plans once before the append loop. `misfired()` detects an injection followed by a walk read. The old test passed with either CAS retries short-circuited or the expected-sequence fence removed. Splitting read tracking from `TailGate` also keeps the test helper within the complexity limit.
- To check revalidation on an entry miss, hold the cohort `MSG.GET` request, remove the session record, then forward the request. `read_entry` and `read_window` validate before reading, so removing the record before the request would test the initial validation instead. Tests also cover short windows under an unchanged record without advancing the cursor.
- A same-incarnation purge followed by a rewrite can replace a row in place without `read_entry` detecting it. This fix handles missing entries, not all same-incarnation rewrites.

### PR #3486 review follow-up

- `read_cohort_window` (`nats_session_log/observer/cohort_log.rs`) now reports `StreamChanged` through `lost_entries()`, running `validate()` first like `read_cohort_entry`, and refuses an entry-number gap (either a skipped number seen by the admit closure, or a non-capped page whose last entry stops short of the cut bound).
- Gap detection runs before `check_incarnation` so an entry after a gap belonging to a foreign incarnation still triggers `lost_entries()` and rechecks the session record first.
- Kept `cohort/read.rs` `WantedRange` returning lost entries on gaps because `stale_window_tests::a_lost_entry_at_the_range_s_end_is_a_gap_in_the_page` requires `cohort_window_through` to surface a missing number as a lost entry.
- The macOS CI job on PR #3486 was cancelled before running any steps because no hosted runner was acquired.

### Replay and reconnect

- The replay fixture resolves the cohort log stream from its location, can open a neighbor session in the same cohort, and exposes the location. `ReadLog` identifies cohort row reads by entry number in the reply subject and ignores neighbor rows and tail probes. Byte-capped pages end with a row still to read so they exercise continuation.
- Test the observed open through `from_global_config_observed`. Explicitly select legacy layout for the legacy fixture arm because the initializer defaults to cohort. The orphan probe should refuse a nonempty own stream without decoding entries.
- `observe_existing_prompt_pinned` has layered guards: validate, attach and validate again, then check `old.admits(new)`. Each can refuse a recreated session; `admits` can't be isolated by removing it alone outside a race.

### Keep wildcard cohort walks

On NATS 2.15.3, with 200,000 neighbor messages between entries and 200 requests per method, wildcard `next_by_subj` took 52–70 μs versus 49–61 μs for exact `last_by_subj`, 45–55 μs for exact `next_by_subj`, and 46–52 μs for direct sequence reads. No measurable difference with about 50,000 neighbor messages in the same block. The broker's per-block subject index already skips neighbors. An exact lookup could miss a same-incarnation purge and rewrite before the cursor and mix old and rewritten rows within a capped window. Keep restart detection over a small potential gain.

### Verification and documentation

- Part A verification: all six targeted tests passed; formatting, quality and changeset checks passed. Parts A and B were implemented, reviewed, and merged in PR #3486, followed by this gap-refusal and record-recheck follow-up.
- Follow the pipeline in `docs/development/verification.md`. Use nextest for targeted and stress tests, not `cargo test`; point `NATS_SERVER_BIN` at the NATS 2.15.3 binary so integration tests don't depend on an asdf shim inside the sandbox.
- `docs/development/testing.md` records append-tail injection targeting, location-cache isolation by server ID and storage key, the shared-stream replay fixture, and `next_by_subj` for prefix walks. `docs/development/sessions.md` documents short pages, entry-number gaps, missing referenced entries, revalidation precedence, and the same-incarnation rewrite limitation. The documentation changes were checked against the implementation and passed `git diff --check`.
