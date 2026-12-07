# Session log cohort streams, pull request 2: direct stream users

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make every piece of code that names a session's own stream work for a cohort session too, and settle what it means for a cohort log to exist, with cohort creation still off.

**Architecture:** Pull request 1 (#3266) put both layouts behind `NatsSessionLog`. Four users still go around it: the event sink reads the stream's last sequence, the worker's session watcher opens a consumer on `SESSION_<hash>`, the metadata claim probes for that stream, and four bootstraps create it empty. This pull request gives the log layer three small operations (tail number, follow, ensure) and moves those users onto them. A cohort session's log exists when its metadata record names an open location; no separate "started" mark is added.

**Tech Stack:** Rust, Tokio, async-nats 0.53, JetStream on nats-server ≥ 2.15, cargo nextest.

**Spec:** `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md` (sections "Reading", "Creating and deleting", "Code that changes"). Background: `docs/development/sessions.md` and `docs/development/nats.md`, both updated by pull request 1.

## Decision this plan rests on (confirm before implementing)

**What marks a started cohort log?** Nothing new. The metadata record is the log's existence:

- A record with an open location and no entries is a valid, empty log (the spec's "Empty log").
- Deletion closes the record before it purges, so a deleted log is told apart from an empty one by the record, as it is today.
- A required read of a cohort log fails when the record is closed or gone, when the cohort stream is missing, or when the log keeps changing under the read. An open location whose stream exists and whose prefix is empty reads as an empty transcript.

What this gives up: a legacy required read also fails when its stream is empty but its sequence counter has advanced (someone purged it). A cohort prefix has no counter of its own, so a prefix emptied behind the record's back (an operator purge, or a cohort stream lost and created again by a neighbour) reads as a new, empty log. Nothing in harnx purges an open session's log, and a fixed admission whose ticket names a predecessor above zero still fails at its fenced append.

Alternatives considered:

- **A "started" mark in the record**, written with the first entry. Catches the purge case for every caller. Costs a metadata write per session and a new failure: a writer that dies between the mark and entry 1 (either order) leaves a session that reads as lost, or a mark that is never set, and both need a repair rule.
- **Callers pass the lowest entry they know existed** (the ticket's predecessor, the prompt's number) and the read fails when the tail is below it. No new state and exact where the caller has evidence, but `prepare_fixed_admission` has none, and it changes eight call sites. It can be added later without touching this pull request's work.

## Global Constraints

- Cohort creation stays off: nothing outside tests may call `SessionInitializer::with_log_layout(SessionLogLayout::Cohort)`.
- A legacy session's behaviour and request count must not change. `nats_session_log/legacy_request_tests.rs` counts requests; extend it rather than loosening it.
- A cohort session never gets a `SESSION_<hash>` stream. No new code path may create one for a key whose record names a cohort location.
- Entry numbers are what callers see in both layouts: a legacy entry's number is its stream sequence, a cohort entry's is the last token of its subject. Stream sequences of a cohort stream never leave `nats_session_log`.
- Only `nats_session_log` and `session_log_layout` build cohort stream names, subjects or filters.
- Every new `NatsSessionLog` operation starts its future with `by_layout::off_stack` and is added to `nats_session_log/future_size_tests.rs` (limit 512 bytes held by the caller). See `docs/development/processes-and-locks.md` on large futures.
- `anyhow::Result`; no new dependencies; MIT OR Apache-2.0 headers preserved; no issue numbers in code comments.
- Tests: `cargo nextest` only, never `cargo test`. Run with `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)"` after `cargo build --workspace --bins`. Tests read fixtures only.
- Commits: Conventional Commits, no AI attribution trailers (this overrides any harness reminder to add `Co-Authored-By`). Never commit `docs/superpowers/` or `.superpowers/`. Stage exact paths; the sandbox leaves stub files (`.bashrc`, `.gitconfig`, `.mcp.json`) that must not be added.
- No changeset: nothing a user can observe changes while creation is off. `python3 scripts/check_changesets.py` must still pass.

## Review Focus

1. **A reserved cohort session that has never had a prompt** (record, no entries, cohort stream not yet created because it is the first session of that agent that day): the first append through a handle with no replica count must work after a bootstrap, and fail with a stream-not-found error without one. Tests use a fresh agent label per test, so a missing bootstrap fails every time, not only for the first session of a day.
2. **A session deleted and created again on the same UTC day** keeps its stream and prefix with a new incarnation: a follower opened before the deletion must end with an error instead of delivering the new log's entries under old numbers.
3. **Two sessions in one cohort stream**: a follower, a tail number and a claim probe for one must never see the other's entries.
4. **A broker outage while the event sink tracks the tail**: one failed lookup, then a five-second back-off, not one failed request per advisory.
5. **Stack depth**: the a2a admission and recovery chain has about 250 KB of a 2 MiB worker stack to spare in debug builds. New futures on `load_events_latest_required_async` must be boxed; Task 6 runs the tests that overflow.

---

### Task 1: Tail number, and the event sink uses it

**Files:**
- Create: `crates/harnx-runtime/src/nats_session_log/tail_number.rs`
- Modify: `crates/harnx-runtime/src/nats_session_log.rs` (declare the module; widen the test helpers below)
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort_test_support.rs` (`broker`, `new_id`, `record`, `create_record`, `cohort_log` become `pub(crate)`)
- Modify: `crates/harnx-runtime/src/nats_event_sink.rs:160-200` (`create`), `:272-345` (`LiveSeq`)
- Modify: `crates/harnx-runtime/src/nats_session_log/future_size_tests.rs`, `legacy_request_tests.rs`
- Test: `crates/harnx-runtime/src/nats_session_log/tail_number_tests.rs`, the test module of `nats_event_sink.rs`

**Interfaces:**
- Produces: `impl NatsSessionLog { pub async fn tail_number_async(&self) -> Result<u64> }`. The number of the newest entry, 0 for a log that holds none. Legacy: the stream's `last_sequence`, taken from the one `get_stream` answer (no second request); a missing stream is an error and is never created, whatever the handle's replica count. Cohort: the newest entry under `<prefix>.*`; a closed or removed record is the `cohort::deleted` error.

- [ ] **Step 1: Write the failing tests** in `tail_number_tests.rs`:
  - `a_legacy_tail_number_is_the_stream_s_last_sequence`: append three entries, expect 3.
  - `a_missing_legacy_stream_is_an_error_and_is_not_created`: a handle built with `new_with_replicas`; expect `Err`, then `get_stream(stream_name_for_session(id))` still fails.
  - `a_cohort_tail_number_counts_only_its_own_session`: `two_sessions`, append 2 to the first and 5 to the second; expect 2 and 5.
  - `an_empty_cohort_log_has_tail_number_zero`.
  - In `legacy_request_tests.rs`: `tail_number_async` on an existing legacy stream makes exactly one request.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/tail_number/)'`. Expected: compile failure, `tail_number_async` not found.
- [ ] **Step 3: Implement `tail_number_async`** in `tail_number.rs`. Resolve the layout in the order `read_by_layout` does (cached answer, the session's own stream, a fresh record read only when that stream is missing), but open the legacy stream with `find_stream` so that no handle creates it here; answer from that stream's cached info. If `read_by_layout` can't be reused without creating the stream, write the small resolution here and keep it boxed.
- [ ] **Step 4: Move the sink onto it.** `LiveSeq` becomes `{ log: NatsSessionLog, after_seq: Arc<AtomicU64>, retry_not_before: Option<Instant> }`; `log` is `NatsSessionLog::new(jetstream, session_id)`. `restamp` calls `log.tail_number_async()`, `fetch_max`es the result, and on error logs at debug and sets `retry_not_before = now + LIVE_SEQ_REBIND_BACKOFF`. `create` seeds with `tail_number_async().await.unwrap_or(0)`. Reword the `AdvisoryEnvelope::after_seq` and module docs from "stream sequence" to "entry number".
- [ ] **Step 5: Sink tests.** Add `a_cohort_session_s_advisories_carry_its_entry_number` (two sessions in one cohort; the sink for the first stamps 2, not the stream's 7) and `a_failed_tail_lookup_backs_off` (a sink for a session with no log: two publishes inside the back-off make one lookup; assert through `retry_not_before` or a request count).
- [ ] **Step 6: Add `tail_number_async` to `future_size_tests.rs`**, run `cargo nextest run -p harnx-runtime -E 'test(/tail_number|nats_event_sink|future_size|legacy_request|nats_event_fanout/)'`. Expected: all pass.
- [ ] **Step 7: Commit** `refactor(runtime): stamp advisories with the session's entry number`.

### Task 2: Follow a log, and the session watcher uses it

**Files:**
- Create: `crates/harnx-runtime/src/nats_session_log/follow.rs`, `follow_tests.rs`
- Modify: `crates/harnx-runtime/src/nats_session_log.rs` (declare both)
- Modify: `crates/harnx-runtime/src/nats_worker/session_watcher.rs:117-166` (`watch_from`), module docs
- Test: `follow_tests.rs`, `crates/harnx-runtime/src/nats_worker/session_watcher_tests.rs`

**Interfaces:**
- Produces:
  ```rust
  pub(crate) struct Followed { pub number: u64, pub payload: bytes::Bytes }
  pub(crate) struct Follower { /* an ordered push consumer and how to number its messages */ }
  impl NatsSessionLog {
      /// The entries after entry `after`, in order, as they are appended.
      pub(crate) async fn follow_after(&self, client: &async_nats::Client, after: u64) -> Result<Follower>;
  }
  impl Follower { pub(crate) async fn next(&mut self) -> Option<Result<Followed>>; }
  ```
- Legacy: today's consumer exactly (`OrderedConfig` with `deliver_subject: client.new_inbox()`, `filter_subject: subject_for_session`, `ByStartSequence { after + 1 }`); `number` is the stream sequence.
- Cohort: filter `loc.entries_filter()`. `after == 0` starts with `DeliverPolicy::All`; otherwise look up entry `after` with `cohort::entry` and start at its stream sequence + 1, and fail when that entry is gone. `number` comes from `loc.entry_number(subject)`. A message whose number is not above the previous one ends the follower with an error (the log was started again).
- The location is resolved as a read resolves it: the cached answer, the session's own stream first, and a fresh read of the record only when that stream is missing. A missing legacy stream whose record still says legacy is the `get_stream` error, as today.

- [ ] **Step 1: Write the failing tests** in `follow_tests.rs`:
  - `a_legacy_follower_delivers_entries_after_the_cursor`: 3 entries, `follow_after(1)`, expect numbers 2, 3, then a later append as 4.
  - `a_cohort_follower_sees_only_its_own_session`: `two_sessions`, interleave appends, `follow_after(0)` on the first; expect its entries numbered 1.. and none of the second's.
  - `a_cohort_follower_resumes_after_an_entry_number`: 4 entries, `follow_after(2)`; expect 3, 4.
  - `a_cohort_follower_fails_when_its_cursor_entry_is_gone`: purge the prefix, `follow_after(2)`; expect `Err`.
  - `a_cohort_follower_ends_when_the_log_starts_again`: follow from 2, purge the prefix, append entry 1 under `another_incarnation`; expect `Some(Err(_))`.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/follow/)'`. Expected: compile failure.
- [ ] **Step 3: Implement `follow.rs`.** Start `follow_after` with `off_stack`.
- [ ] **Step 4: Move the watcher onto it.** `watch_from` builds `NatsSessionLog::new(ctx.jetstream.clone(), &ctx.session_id)`, calls `follow_after(&ctx.client, *cursor)`, and for each `Followed` sets `*cursor = number` before the `own_appends` check; the rest of the loop is unchanged. Remove the direct `stream_name_for_session` and `subject_for_session` uses. Update the module docs: the cursor is an entry number.
- [ ] **Step 5: Watcher test.** Add `a_cohort_session_s_cancel_interrupts_only_that_session` to `session_watcher_tests.rs`, modelled on the existing legacy cancel test: two cohort sessions in one stream, a watcher on the first, a `Cancel` appended to the second does nothing, a `Cancel` appended to the first sets `interrupted` with that entry's number.
- [ ] **Step 6: Add `follow_after` to `future_size_tests.rs`**, run `cargo nextest run -p harnx-runtime -E 'test(/follow|session_watcher|future_size/)'`, then stress the new timing-sensitive tests: `cargo nextest run -p harnx-runtime -E 'test(/follow|session_watcher/)' --stress-count 20`. Expected: all pass.
- [ ] **Step 7: Commit** `refactor(runtime): follow a session's log through the log layer`.

### Task 3: A log exists when its record does: first entry, ensure, bootstraps

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort/append.rs:283-330` (`prepare_first_entry`, `no_transcript`)
- Create: `crates/harnx-runtime/src/nats_session_log/ensure.rs`, `ensure_tests.rs`
- Modify: `crates/harnx-runtime/src/nats_session.rs:672-689` (`open_explicit_transcript`)
- Modify: `crates/harnx-runtime/src/tool_reservation_client.rs:232-241`
- Modify: `crates/harnx-runtime/src/operator_tools/cli.rs:110-117`
- Modify: `crates/harnx-a2a-server/src/runner/admission.rs:74-85`
- Modify: the existing cohort test that expects a handle without a replica count to be refused entry 1 (find it with `grep -rn 'no creation replica\|no_transcript\|has no log under' crates/harnx-runtime/src/nats_session_log`)

**Interfaces:**
- Produces: `impl NatsSessionLog { pub async fn ensure_log_async(&self) -> Result<()> }`. Makes the log appendable by a handle that only opens existing logs. Requires a replica count (`bail!` without one). Legacy: `ensure_stream`. Cohort: a fresh read of the record; closed is the `cohort::deleted` error; otherwise `get_or_create_stream(loc.stream_config(replicas))` with the retry `prepare_first_entry` already uses (move that block into one function both call). Resolution order as a read: an existing own stream is legacy with no record read.
- Changes: `prepare_first_entry` for a handle with no replica count no longer refuses. After the fresh record check it looks the cohort stream up; a missing stream is the `no_transcript` error (still satisfying `is_stream_not_found`), an existing one lets entry 1 through.

- [ ] **Step 1: Write the failing tests** in `ensure_tests.rs`:
  - `a_handle_that_only_opens_logs_writes_entry_one_after_ensure`: create a cohort record, `ensure_log_async` through `new_with_replicas`, append through `NatsSessionLog::new`; expect entry 1.
  - `without_ensure_the_first_entry_is_refused_as_stream_not_found`: same without the ensure; expect an error for which `is_stream_not_found` is true, returned promptly (under 2 s, not after the recovery window).
  - `ensure_refuses_a_closed_location`.
  - `ensure_creates_a_legacy_stream_and_no_cohort_stream`, and `ensure_on_a_cohort_session_creates_no_session_stream` (the `SESSION_<hash>` lookup still fails).
  - `ensure_without_a_replica_count_is_an_error`.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/ensure/)'`. Expected: compile failure.
- [ ] **Step 3: Implement `ensure.rs` and the `prepare_first_entry` change.** Rewrite the doc comment on `prepare_first_entry` and on `no_transcript` to say what is true now; update the old refusal test to the new rule.
- [ ] **Step 4: Replace the four bootstraps** with `ensure_log_async()` on the same handles, keeping each site's `.context(..)` text and comment. In `runner/admission.rs` this also drops a full read of the transcript whose result was discarded.
- [ ] **Step 5: Integration test** in `crates/harnx-runtime/tests/it/nats_session/` (declare it in that folder's module file): `an_explicit_cohort_session_opens_with_its_cohort_stream`: `NatsSession::new_with_resolved_options` with an explicit id and a cohort initializer; afterwards the cohort stream exists, no `SESSION_<hash>` stream does, and an append through `NatsSessionLog::new` stores entry 1.
- [ ] **Step 6: Add `ensure_log_async` to `future_size_tests.rs`**, run `cargo nextest run -p harnx-runtime -E 'test(/ensure|cohort|future_size|nats_session|tool_reservation/)'` and `cargo nextest run -p harnx-a2a-server -E 'test(/admission/)'`. Expected: all pass.
- [ ] **Step 7: Commit** `feat(runtime): open a session's log through one ensure operation`.

### Task 4: Required reads of a cohort log

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/by_layout.rs:183-252` (`load_events_latest_required_async` docs, `required_cohort_read`)
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort/read.rs` (a read that tells an empty prefix from one that changed)
- Test: `crates/harnx-runtime/src/nats_session_log/required_read_tests.rs` (new; declare it)

**Interfaces:**
- Produces in `cohort/read.rs`:
  ```rust
  pub(in crate::nats_session_log) enum Latest {
      Entries(Vec<(u64, SessionLogEntry)>),
      /// The prefix holds no entries.
      Empty,
      /// It held some when its tail was read and not all of them by the end.
      Changed,
  }
  pub(in crate::nats_session_log) async fn latest(js: &Context, loc: &CohortLocation) -> Result<Latest>;
  ```
  `entries_after` keeps its signature and may be written on top of `latest`.
- `required_cohort_read` rules, in order: closed → `cohort::deleted`. `Entries` → return them. `Empty` → the cohort stream must exist (`get_stream`; missing is that error, context "session log stream missing"), then an empty transcript. `Changed` → read the record fresh and start again at what it names (a legacy answer reads the session's own stream as today); after three `Changed` answers, an error "session log '<prefix>' kept changing during a required read".

- [ ] **Step 1: Write the failing tests** in `required_read_tests.rs`:
  - `a_required_read_of_an_unstarted_cohort_log_is_empty`: record plus `ensure_log_async`; expect `Ok(vec![])`.
  - `a_required_read_fails_when_the_cohort_stream_is_missing`: record only; expect `Err`.
  - `a_required_read_returns_a_cohort_log_s_entries`.
  - `latest_reports_a_log_that_changed_under_the_read`: as `stale_window_tests.rs::entries_short_of_a_stale_tail_are_no_answer` does it, at the `cohort::read` level; expect `Latest::Changed`.
  - `a_required_read_follows_a_session_created_again`: append under one incarnation, then `re_create_at` a new one with one entry while the handle's cached location is the old one; expect the new log's single entry.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/required_read|latest_reports/)'`. Expected: failures (compile, then the missing-stream case returns `Ok`).
- [ ] **Step 3: Implement.** Keep the retry loop inside the boxed `required_cohort_read`. Replace the doc comments that say the question of what marks a started cohort log is unsettled with the rules above.
- [ ] **Step 4: Run** the same filter plus `test(/by_layout|cohort_read|stale_window|future_size/)`. Expected: all pass.
- [ ] **Step 5: Commit** `fix(runtime): fail a required read of a missing or changing cohort log`.

### Task 5: The creation claim probes the cohort prefix

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session/metadata.rs:97-128` (`create_or_read_metadata`)
- Modify: `crates/harnx-runtime/src/nats_session_log.rs` (one `pub(crate)` probe)
- Test: `crates/harnx-runtime/tests/it/nats_session/metadata_claim.rs`

**Interfaces:**
- Produces: `pub(crate) async fn prefix_holds_entries(jetstream: &jetstream::Context, location: &CohortLocation) -> Result<bool>` in `nats_session_log` (the cohort tail read; a missing stream is `false`).
- Changes: in the branch of `create_or_read_metadata` that creates a record, build the `SessionMetadata` first; when `session_log_location(&metadata)?` names a location and `prefix_holds_entries` is true, reread the record from the leader and return `SessionMetadataClaim::Orphaned` when there is still none (otherwise validate and return `Existing`, as the legacy probe does). Both `create_or_read_session_metadata` and `ensure_session_metadata_claim` go through it. The legacy probes are unchanged and still run first.

- [ ] **Step 1: Write the failing tests** in `metadata_claim.rs`:
  - `cohort_entries_without_a_record_are_an_orphan`: create a cohort session, append one entry, remove its record from the bucket, claim the same id with a cohort initializer; expect `Orphaned` and no new record.
  - `a_legacy_claim_ignores_orphaned_cohort_entries`: same setup, legacy initializer; expect `Created`.
  - `a_cohort_claim_with_an_empty_prefix_is_created`: expect `Created` and a record whose `session_log_location` is `Some`.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/metadata_claim/)'`. Expected: the orphan test fails with `Created`.
- [ ] **Step 3: Implement.** Update the doc comments on `SessionMetadataClaim::Orphaned` and `create_or_read_session_metadata` ("a transcript stream exists" becomes "a transcript exists": the session's own stream, or entries under the prefix the new session would get).
- [ ] **Step 4: Run** `cargo nextest run -p harnx-runtime -E 'test(/metadata_claim|nats_session_metadata/)'`. Expected: all pass.
- [ ] **Step 5: Commit** `feat(runtime): refuse a cohort claim over orphaned entries`.

### Task 6: Stack headroom, documentation, full verification

**Files:**
- Modify: `docs/development/sessions.md` (the cohort section pull request 1 added), `docs/development/nats.md` (consumers on session streams)
- No code unless a check below fails

- [ ] **Step 1: Run the tests that overflow a worker stack** when session-log futures grow: `cargo nextest run -p harnx-a2a-server --features fault-injection --no-fail-fast -E 'test(/multi_replica::admission::crash_/)'`. Expected: all three pass. Four other tests in that suite fail on main and are not this task's concern: `supervision::steering::owner_loss_during_steered_drain_settles_with_the_steered_answer`, `supervision::steering::recovery_hold_expires_and_settles_when_the_drain_never_completes`, `supervision::recovery::hitl::regressions::recovery_hitl_foreground_get_repairs_ownerless_working_following`, and (intermittent) `supervision::recovery::hitl::recovery_hitl_committed_decision_without_activation_resumes_original_ticket`. If a `crash_` test overflows, box the future this pull request added on that path and add it to `future_size_tests.rs`.
- [ ] **Step 2: Document** in `sessions.md`: a cohort log exists when its record names an open location; `ensure_log_async` is how a creator makes it appendable by handles with no replica count; `tail_number_async` and `follow_after` are the only ways to read a tail or follow a log; what a required read of a cohort log fails on, and that a prefix emptied behind the record's back reads as empty. In `nats.md`: the watcher's consumer is on the cohort stream with the session's `<prefix>.*` filter. Remove or correct any sentence pull request 1 left saying these users are legacy-only.
- [ ] **Step 3: Run the full pipeline** in `docs/development/verification.md` in its documented order (build, format, Clippy, affected tests from `cargo xtask affected`, stress of changed timing-sensitive tests, `cargo xtask quality`, `python3 scripts/check_changesets.py`). Expected: every step passes and the quality gate shows no new findings.
- [ ] **Step 4: Commit** `docs: describe how cohort logs are opened, followed and required`.

## Out of scope (later pull requests of release 1)

- Deletion: marking a location closed, purging `<prefix>.*`, removing empty cohort streams (`nats_admin.rs::delete_session_stream`, `session_stream_gc.rs`, `remote_session_cleanup.rs`, `manual_session_cleanup`).
- Orphans, stats and the CLI (`session_stream_orphans.rs`, `session_stats/detail.rs`, `harnx/src/orphan_streams_cmd.rs`), the `slog.>` permission sample.
- The creation switch, including: refusing a cohort creation while a `SESSION_<hash>` stream exists for the key (an empty one is adopted by a legacy creation today), the nats-server ≥ 2.15 check, the location cache being keyed by storage key and not by cluster, and the first append through another server right after a cohort stream is created on a three-replica cluster.

## Decisions and learnings

Written from the conversation that planned and ran this work, the branch's checkpoint commits and diff, the task reviews, the whole-branch review, and two independent reviews (an OpenAI model and a Gemini model through Open Code Review).

### Decisions

- **A cohort log exists when its metadata record names an open location; no separate "started" mark is stored.** Alternatives considered: a started mark in the record, written with the first entry; a floor supplied by the caller (the entry number it already knows about). The developer approved the agent's recommendation. Reason: a mark is a second write that can disagree with the log, and every caller that needs a floor already fails on the cases that matter (closed or removed record, missing cohort stream). The accepted cost is that a prefix emptied behind the record's back reads as a new, empty log.
- **`.tool-versions` pins nats-server 2.15.3 instead of 2.11.6.** Decided by the agent and reported to the developer. Reason: CI and the testing docs already use 2.15.3, the per-subject expected-sequence fence needs it, and the documented test command starts whatever asdf resolves. Another pull request made the same change on the main branch first, so it is not in this one's diff; only the testing doc's sentence about keeping the two pins in step is.
- **The operations that must never create a stream share one resolution, in `nats_session_log/existing.rs`, instead of reusing the read path's `read_by_layout`.** Decided by the agent. Reason: the read path creates a legacy stream on demand; a tail lookup, a follower and the claim probe must not.
- **A missing legacy stream costs one extra record read on error paths.** The event sink's lookup goes from one request to three behind its back-off, and the watcher's retry from one to three per 250 ms. Decided by the agent. Reason: the record read is how a session that has a cohort log is found, and no healthy legacy session takes that path.
- **The four bootstraps call `ensure_log_async` and no longer read the tail entry first.** A reviewer asked for the read back, because an explicit-ID open of a session whose last entry can't be decoded now succeeds at open and fails at load. Rejected by the agent. Reason: the read's result was discarded, its purpose was the stream it created as a side effect, and the same error still surfaces at the first real read.
- **`tail_number_async` answers 0 for an open location whose cohort stream doesn't exist.** A reviewer asked for an error. Rejected by the agent. Reason: 0 is the right answer for a log with no entries, the tail number is not a required read, and an error would put the sink of every unstarted session into back-off.
- **A required read of a cohort log checks its answer against the record and the tail before returning.** A walk is accepted only when its last entry has the tail's stream sequence, not just its number; an empty prefix is empty only when a second fresh read of the record still names the same location; a changed log is read again at most three times; the missing-stream check makes one attempt and keeps the broker's own not-found error. Decided by the agent after both independent reviews found that a log deleted or re-created during the read could be returned as empty or as the old log's length of new entries.
- **A cohort follower reads the record fresh each time it opens and checks each delivered message's incarnation.** A legacy follower makes no record read. Decided by the agent after an independent review found a follower trusting a stale cached location.
- **A follower reopened from an entry number alone can resume inside a re-created log; that is documented, not fixed.** Alternatives considered: comparing the cursor entry's incarnation with the resolved location, and re-resolving on reconnect; both are unsound because appends refresh the process-wide location cache to the new incarnation. The correct fix carries the incarnation with the cursor and decides how the turn ends. Deferred by the agent to the deletion pull request. Reason: nothing deletes a cohort log yet.
- **A cohort claim is refused when the key's own `SESSION_<hash>` stream exists, even empty.** The plan left this to the creation switch. Moved into this pull request by the agent after two independent reviewers flagged it. Reason: the design says a cohort session never has its own stream, and the fix is a few lines in the function this pull request already changes. With creation on, an explicit-ID open over a stray empty stream is refused where a legacy open adopts it; the switch pull request can soften that to "create as legacy".
- **The event sink backs off only until its first successful tail lookup, bounds each lookup at 2 s, and never lowers a stamp.** Decided by the agent after review. Reason: the first version's 5 s back-off also applied to a sink that had been working, leaving stale stamps, and an unbounded lookup could stall the publisher. Accepted cost, raised by the last reviewer: while a session's stream has no leader, a sink that has succeeded once publishes at most one advisory per 2 s, because each waits out its own lookup. The main branch had no bound on that lookup. A back-off after a timeout only would remove the cap.
- **The creation claim picks its probe by the initializer's layout before the caller's `prepare` step, and probes a cohort prefix after it.** The main branch added `prepare` to the same function while this work was in review, and the two were merged by hand during the rebase. Decided by the agent. Reason: a legacy claim must make the main branch's requests in its order, and the cohort prefix belongs to the record built after `prepare`, whose creation date names it. The cost is that `prepare`, which reads the parent's record and writes nothing, runs before a cohort claim is answered as orphaned. Because the probe is chosen before `prepare`, the claim fails if `prepare` returns an initializer with the other layout; a reviewer of the merge asked for that check, and no caller changes the layout today.
- **Deferred to the deletion pull request:** `ensure_log_async` creating a `SESSION_<hash>` stream after a cached cohort record is removed; entry 1 being written under a stale incarnation when the record changes during the stream check, which the follower's incarnation check would then turn into a watcher that reopens every 250 ms and never passes entry 1; the window-page read (`cohort_window_through`) comparing only the tail's entry number, where a page below the tail needs a check of each walked entry's incarnation. Decided by the agent. Reason: each needs a deletion or re-creation to happen, and each fix belongs with the close-and-purge coordination that pull request adds.
- **Deferred to the creation switch:** the race between a legacy creator and a cohort creator of the same new key. Decided by the agent. Reason: unreachable while only tests create cohort sessions.

### Learnings

- async-nats 0.53 recreates an ordered push consumer from the last stream sequence it delivered. A consumer that has delivered nothing restarts from the beginning of its filter, ignoring the start sequence it was configured with. An entry numbered no higher than the last one delivered therefore means either a re-created log or a replay, and a follower can't tell which.
- `Client::flush` is not a server round trip, so it can't be used to wait for a consumer to be in place.
- The repository's `.tool-versions` pinned an older nats-server than CI installs until the main branch fixed it during this work. Four cohort tests fail on 2.11.6 (two concurrent-writer tests, the replicated-race test, the re-creation test), and they look like flaky concurrency failures until the server version is checked.
- A change to a file in the repository root makes `cargo xtask affected` select the whole workspace.
- A `// qual:api` marker becomes a stale suppression, and fails the quality gate, once the function it marks gets a production caller.
- A handle that skips `ensure_log_async` fails only for the first session a cohort stream sees, the first session of an agent's day. Tests use a fresh agent per test so that failure is deterministic.
- The process-wide location cache is refreshed by appends, so a reader that resolves a location after the session's worker has appended always sees the current incarnation. Detecting a re-creation takes an incarnation remembered from before, not a comparison at reconnect time.
- Squashing the checkpoint commits onto the old base before rebasing turned a conflict that would have recurred in three commits into one.
- The filter for the a2a stack-headroom tests, `multi_replica::admission::crash_`, matches seven tests, not the three the plan names.
