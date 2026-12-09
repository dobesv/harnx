# Session log cohort streams, pull request 4: deleting a cohort session

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the session deletion cascade delete a cohort session's log (close its location, purge its prefix, remove its record), and make the processes that were using the session stop cleanly: no `SESSION_<hash>` stream for it afterwards, and a watcher that ends instead of following whatever the record names next.

**Architecture:** A legacy session's log is deleted by deleting its stream, which also stops writers. A cohort stream is shared, so the cascade instead marks the record's location closed with a compare-and-swap, purges `<prefix>.*`, and conditions the final record purge on the close's revision. The log layer already refuses reads and appends on a closed location; nothing sets it yet. Once the record is gone a fresh read answers "legacy", so a process that knew the session as cohort remembers that in its location cache and refuses to create the session's own stream. A follower reports which log it is on, and the watcher reopens only on that same log.

**Tech Stack:** Rust, Tokio, async-nats 0.53, JetStream on nats-server ≥ 2.15, cargo nextest.

**Spec:** `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md` ("Creating and deleting", and the 2026-12-07 amendment). Task 5 records this plan's decisions there. Background: `docs/development/sessions.md`, `docs/development/nats.md`, `docs/development/identity-and-storage.md`, `docs/nats/retention.md`.

## Decisions this plan rests on (for the developer to approve)

### 1. The close is retried only while the record still names the same location

The cascade reads the record, takes the A2A fence, then closes. The close is a compare-and-swap on the revision it read. If the record changed in between:

- it still names the same location (a metadata patch): read again and retry, up to 3 times, then fail the deletion, which can be run again;
- it names another location or is gone (the session was deleted or created again meanwhile): stop trying. The old prefix is still purged, since it belongs to a dead incarnation. The final purge then reports `RevisionChanged` or `Absent`, as it does for a legacy session today, and the new record is never touched.

After a successful close the cascade carries the close's revision to the final purge. A record changed after the close survives, closed, and the deletion reports `RevisionChanged`; running it again finishes it. Alternative considered: never retry and let a changed record survive open, as a legacy record does. Rejected: an open record over a purged prefix reads as an empty live session, so fixed admission would admit a first message into a session whose other state was just deleted. A legacy session in that state fails closed because its stream is missing.

The close runs after the A2A fence, never before: the fence can refuse, and a refused deletion must leave the session usable.

### 2. A location that cannot be read does not block deletion

The cascade does not decode the record today, so an operator can delete malformed metadata. Reading the location decodes three fields. When that fails (not a JSON object, a malformed location, a location minted for another session) the cascade logs a warning, skips the close and the prefix purge, and deletes the rest, including the record. Entries under a prefix it could not trust stay for the orphan sweep.

### 3. "This session was cohort" is remembered per process

After the record is purged, nothing in the broker says the session was cohort, and a fresh read answers "legacy". The location cache keeps one bit: the record is absent and the last location this process saw for the key was a cohort one. While it is set, a handle that may create streams opens the session's own stream instead of creating it, and a missing stream is a deleted transcript. A later record of any kind clears it.

A process that never saw the record (a restart, an eviction from the 4096-entry cache) still takes the key for a legacy session and can create an empty `SESSION_<hash>` stream, which the existing orphan-stream sweep removes. Alternative considered: a tombstone in the broker. Rejected for this pull request: it needs its own retention, and the creation-switch pull request can instead refuse to create a log for a key with no record.

### 4. The watcher ends when its log does

A follower reports the log it is on. The watcher passes that back when it reopens, and a session that was deleted or created again ends the watcher instead of failing every 250 ms or resuming inside a new incarnation's log. The turn still ends through lease loss, as it does for a deleted legacy session. A legacy session's watcher is unchanged.

### 5. Removing empty cohort streams moves to the next pull request

The design puts "delete a `SESSIONS_` stream that is two days old, empty and named by no record" with deletion. It shares its enumeration of cohort streams and records with the orphan-prefix sweep, and without that sweep one stray entry keeps a stream forever. Both go in the next pull request, with stats and the CLI.

### 6. Small ones

- `SessionDeleteResult::stream_deleted` keeps its name and is also true when the cascade purged at least one entry from a cohort prefix. The CLI's `stream_deleted=` line is unchanged; renaming it belongs with the CLI pull request.
- The cascade always tries to delete the session's own `SESSION_<hash>` stream, cohort or not: one request, and it removes a stream a process without the record may have created.
- The check for a tail entry written under another incarnation (`cohort::of_another_incarnation` in the append path) stays, as the observer's does: a cheap guard reachable only by a direct store.
- The event sink's stamp keeps a deleted incarnation's higher number when the parent session is created again. Unchanged here; the only tracking sink outside tests is a sub-agent's parent sink, which ends with the parent's turn.

## Global Constraints

- Cohort creation stays off: nothing outside tests may call `SessionInitializer::with_log_layout(SessionLogLayout::Cohort)`.
- A legacy session's deletion, request count and results must not change. `nats_session_log/legacy_request_tests.rs` counts requests; extend it rather than loosening it. The new cache bit is read without a request.
- A cohort session never gets a `SESSION_<hash>` stream from a process that knew it as cohort.
- A filtered purge never carries a sequence: `docs/a2a-operations.md` records NATS 2.11.6 treating a filtered purge at `seq=1` as a full purge.
- Only `nats_session_log` and `session_log_layout` build cohort stream names, subjects or filters. `nats_admin` asks the log layer to purge.
- The cascade never decodes `SessionMetadata` (it denies unknown fields). It reads the location with `recorded_session_log_location` and edits the record as JSON.
- Every step of the cascade stays safe to repeat, and a failure at any step leaves the canonical record in place so the session stays listed.
- Every `NatsSessionLog` operation starts its future with `by_layout::off_stack` and is listed in `nats_session_log/future_size_tests.rs`.
- `anyhow::Result`; no new dependencies; MIT OR Apache-2.0 headers preserved; no issue or pull request numbers in code comments.
- Tests: `cargo nextest` only. Run with `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)"` after `cargo build --workspace --bins`. Tests read fixtures only. Size waits against a degraded broker, not an idle one.
- Commits: Conventional Commits, no AI attribution trailers (this overrides any harness reminder to add `Co-Authored-By`). Never commit `docs/superpowers/` or `.superpowers/`. Stage exact paths.
- No changeset: nothing a user can observe changes while creation is off. `python3 scripts/check_changesets.py` must still pass.

## Review Focus

1. **A session created again while its deletion runs** (new record, new incarnation, same stream): the new record is never closed or purged and the new prefix keeps every entry, whichever step the re-creation lands between.
2. **Neighbours in the stream**: another session's entries, and another incarnation's entries of the same session, survive the purge; the cohort stream itself survives.
3. **A deletion that fails part way and is run again**: after a failure at each step the record is still there (closed, if the close happened); the second run finishes and reports `Purged`. A second run on a closed record does not write the record again.
4. **The A2A fence refuses**: the record is not closed and the session works afterwards.
5. **Every path that can create the session's own stream** (a read through a creating handle, a first, unfenced and fenced append, `ensure_log_async`) after a cohort session's record is gone: each answers "deleted" and no `SESSION_<hash>` stream exists afterwards, while the same calls on a legacy session whose record is gone behave and cost as they do today.

---

### Task 1: Closing a recorded location, and purging a prefix

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_metadata/session_log.rs`, `crates/harnx-runtime/src/nats_session_metadata.rs` (re-export)
- Create: `crates/harnx-runtime/src/nats_session_log/cohort/purge.rs`
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort.rs` (module), `crates/harnx-runtime/src/nats_session_log.rs` (re-export), `crates/harnx-runtime/src/nats_session_log/cohort_test_support.rs` (`purge` calls the new function)
- Test: `session_log.rs` unit tests; `crates/harnx-runtime/src/nats_session_log/cohort_tests.rs`

**Interfaces:**
- Produces, in `nats_session_metadata`:
  ```rust
  /// The location a stored record names, and the record with that location
  /// closed, to write in its place.
  pub(crate) struct RecordedLog {
      pub location: CohortLocation,          // as stored; `closed` as stored
      pub closed_record: Option<bytes::Bytes>, // `None` when already closed
  }
  /// `Ok(None)` for a legacy record. Errors as `recorded_session_log_location` does.
  pub(crate) fn recorded_log_to_close(record: &[u8], storage_key: &str) -> Result<Option<RecordedLog>>;
  ```
  The closed record is the stored JSON with `extensions["dev.harnx.session_log"]["closed"] = true` and nothing else changed: fields this release does not know, and key order, are kept.
- Produces, in `nats_session_log`: `pub(crate) async fn purge_cohort_log(js: &Context, location: &CohortLocation) -> Result<u64>`: the number of entries removed from `<prefix>.*`; `Ok(0)` when the stream is missing. No sequence is passed with the filter.

- [ ] **Step 1: Write the failing tests** in `session_log.rs`:
  - `a_recorded_location_is_closed_and_nothing_else_changes`: a cohort record with an unknown top-level field `"future": {"a": 1}` and an unknown field inside the location. Assert `location.closed == false`, and that the closed record parsed as `serde_json::Value` equals the original with only `/extensions/dev.harnx.session_log/closed` set to `true`; `recorded_session_log_location(&closed, key)` returns the same location with `closed == true`.
  - `a_closed_record_is_not_written_again`: `closed_record` is `None`, `location.closed == true`.
  - `a_legacy_record_has_no_log_to_close`: `Ok(None)` for a record without the namespace and for `{}`.
  - `a_location_that_cannot_be_read_is_an_error`: `[]`, a location that is a string, and a location minted for another storage key each return `Err`.
- [ ] **Step 2: Run them:** `cargo nextest run -p harnx-runtime -E 'test(/session_log::tests/)'`. Expected: compile failure, `recorded_log_to_close` not found.
- [ ] **Step 3: Implement `recorded_log_to_close`** on top of `recorded_session_log_location` (one decode of the location, one `serde_json::Value` edit).
- [ ] **Step 4: Write the failing tests** in `cohort_tests.rs`, using `two_sessions`, `log_with_entries` and `another_incarnation` from `cohort_test_support`:
  - `purging_a_log_removes_only_its_prefix`: two sessions and a second incarnation of the first, three entries each, in one stream. `purge_cohort_log` on the first returns 3; its tail is `None`; the other two still read three entries; the stream exists.
  - `purging_a_log_twice_or_in_a_missing_stream_removes_nothing`: second call returns 0; a location in a stream that was never created returns `Ok(0)` and creates no stream.
- [ ] **Step 5: Implement `purge_cohort_log`** in `cohort/purge.rs` (`get_stream`, missing is 0, `purge().filter(location.entries_filter())`, return the response's purged count), behind `off_stack`. Make `cohort_test_support::purge` call it.
- [ ] **Step 6: Run** `cargo nextest run -p harnx-runtime -E 'test(/session_log::tests|cohort_tests|re_creation_tests|nats_cohort_contract/)'`. Expected: pass.
- [ ] **Step 7: Commit** `feat(runtime): close a recorded log location and purge a cohort prefix`.

### Task 2: The cascade deletes a cohort session's log

**Files:**
- Modify: `crates/harnx-runtime/src/nats_admin.rs`
- Create: `crates/harnx-runtime/src/nats_admin/transcript.rs` (the close and the transcript step), `crates/harnx-runtime/src/nats_admin/cohort_deletion_tests.rs`
- Test: `cohort_deletion_tests.rs`; `crates/harnx-runtime/tests/it/nats_session_delete.rs`; `crates/harnx-runtime/tests/it/nats_manual_session_cleanup.rs`

**Interfaces:**
- Consumes: `recorded_log_to_close`, `purge_cohort_log` (Task 1); `harnx_nats_common::cas::update(&kv::Store, String, Bytes, u64) -> Result<u64, kv::UpdateError>`; `SessionMetadataStore::leader_entry`.
- Produces: `SessionMetadataDeletion` gains the cohort location it closed or found closed (`Option<CohortLocation>`), set in both `begin` and `begin_guarded` after `a2a::fence` returns `Ok`. Both `delete_session_state` and `GuardedSessionDeletion::finish` call one function where they call `delete_session_stream` today:
  ```rust
  /// The session's own stream deleted, or entries purged from its cohort prefix.
  async fn delete_transcript(&self, jetstream: &Context, session_id: &str) -> Result<bool>
  ```
  `StreamDeletion::{First, Last}` keep their meaning for both layouts.

**Rules (decisions 1, 2 and 6):**
- Close: from the entry `begin` already read. Legacy record or no record: nothing. Unreadable location: `log::warn!`, nothing. Already closed: remember the location, keep the revision. Open: `cas::update` at the read revision; on success `canonical_revision = Some(new)`.
- On `WrongLastRevision`: read the leader entry again. Same `stream`, `prefix` and `incarnation`: retry from that entry, at most 3 conflicts, then `bail!` naming the key. Another location, a legacy record, a marker or nothing: keep the location first read for the purge, leave `canonical_revision` as it was, and go on.
- `delete_transcript`: `delete_session_stream` always; then `purge_cohort_log` for the remembered location; `true` when either removed something.

- [ ] **Step 1: Write the failing in-crate tests** in `cohort_deletion_tests.rs`. Build sessions with `cohort_test_support` (`broker`, `create_record`, `location_in`, `store_entries`, `put_record`, `with_location`). For the paused cases reuse the approach of `canonical_deletion_tests.rs::DeletionFixture`: a `mappings` rule that routes `$JS.API.STREAM.PURGE.<cohort stream>` to a test subject, which the test answers through the domain's own API after it has looked.
  - `deleting_a_cohort_session_closes_purges_and_removes_its_record`: three entries, a neighbour session with three. After `delete_session_state(.., StreamDeletion::First)`: `canonical_metadata == Purged`, `stream_deleted`, the record key reads as a marker, the prefix is empty, the neighbour reads three, the cohort stream exists, no `SESSION_<hash>` stream exists. A second run returns `Absent` and `!stream_deleted`.
  - `the_record_is_closed_while_the_prefix_is_purged`: paused at the purge, the stored record's location is closed with a higher revision than before, `append_fenced` through a new handle fails with "deleted", and so does `load_events_latest_required_async`.
  - `a_record_changed_before_the_close_is_still_closed`: change an unrelated extension between `begin`'s read and the close (a `mappings` rule on the bucket's update subject, or a hook the test module adds; say which in the test's doc comment). The deletion ends `Purged` and the record is gone.
  - `a_record_changed_after_the_close_survives_closed`: paused at the purge, put the closed record again (new revision). Result `RevisionChanged`; the record is there and closed; the prefix is empty. A second run returns `Purged` and does not rewrite the record before purging it (assert the revision purged is the one the test wrote).
  - `a_session_created_again_mid_deletion_keeps_its_new_log` (Review Focus 1): after `begin`'s read and before the close, replace the record with `another_incarnation` and store two entries there. Result `RevisionChanged`; the new record is open at the revision the test wrote; its two entries remain; the old prefix is empty.
  - `a_refused_a2a_fence_closes_nothing` (Review Focus 4): seed an unresolved A2A task as `nats_manual_session_cleanup.rs::unresolved_context_hook` does; the deletion errs with `FenceRefused`; the record's location is open at its old revision; an append succeeds.
  - `an_unreadable_location_does_not_block_deletion`: a record whose location names another session's prefix. Result `Purged`; that other prefix keeps its entries.
  - `a_failure_after_the_close_leaves_a_closed_record_to_retry` (Review Focus 3): make the lease purge fail as `nats_session_delete.rs::session_delete_keeps_owner_on_plan_cleanup_failure_and_can_retry` makes a step fail; the record is closed and present; the retry returns `Purged`.
  - `the_guarded_deletion_deletes_a_cohort_log_the_same_way`: `GuardedSessionDeletion::begin` with the listed revision then `finish`: same end state as the first test. With a stale revision: `RevisionChanged { missing: false }` and the record open.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/cohort_deletion_tests/)'`. Expected: fail (record purged but prefix still holds entries; record never closed).
- [ ] **Step 3: Implement** `nats_admin/transcript.rs` and wire both cascades. Update the doc comments on `StreamDeletion`, `GuardedSessionDeletion::finish` and `delete_session_stream`, which describe deleting the stream as what stops appends.
- [ ] **Step 4: Add integration tests** through the public entry points:
  - `tests/it/nats_session_delete.rs`: `cohort_session_delete_removes_log_lease_and_record_and_is_idempotent`, a real cohort session made as `tests/it/nats_session/cohort_open.rs` makes one, deleted with `delete_remote_session`; assertions as `assert_deleted` plus "no `SESSION_<hash>` stream" and "the cohort stream remains".
  - `tests/it/nats_manual_session_cleanup.rs`: one stale cohort session through `run_manual_expired_session_cleanup`; it is deleted and counted like a legacy one.
- [ ] **Step 5: Run** `cargo nextest run -p harnx-runtime -E 'test(/nats_admin|nats_session_delete|nats_manual_session_cleanup|session_stream_gc|remote_session_cleanup/)'`. Expected: pass, with the legacy tests untouched.
- [ ] **Step 6: Commit** `feat(runtime): delete a cohort session's log in the deletion cascade`.

### Task 3: No stream of its own for a deleted cohort session

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/location.rs`, `legacy_stream.rs`, `cohort.rs`
- Create: `crates/harnx-runtime/src/nats_session_log/ended.rs`
- Test: `location.rs` unit tests; create `crates/harnx-runtime/src/nats_session_log/deleted_session_tests.rs`; `legacy_request_tests.rs`

**Interfaces:**
- Produces, in `nats_session_log`:
  ```rust
  /// Why a session's log can no longer be read, appended to or followed.
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub(crate) enum LogEnded { Deleted, CreatedAgain }
  /// An `anyhow` error that downcasts to this.
  #[derive(Debug)]
  pub(crate) struct LogEndedError { pub storage_key: String, pub ended: LogEnded }
  ```
  `Display` for `Deleted` is today's text, `The transcript of session '<key>' was deleted`. `cohort::deleted` builds it, so every existing "deleted" answer becomes typed with no caller changed.
- Produces, in `location.rs`: `pub(super) fn deleted_cohort_session(storage_key: &str) -> bool`: the cache holds an absent answer for the key that followed a cohort one. No request.
- `Observation` gains `after_cohort: bool`. `LocationCache::remember` sets it on an absent observation when the answer it replaces was a cohort location or was itself absent with the bit set. An observation of any record clears it by replacing the entry. It is lost with eviction.
- `NatsSessionLog::ensure_stream`, for a handle with a replica count: when `deleted_cohort_session`, open the stream without creating it; a missing stream is `cohort::deleted`.

- [ ] **Step 1: Write the failing cache tests** in `location.rs`: `an_absent_answer_after_a_cohort_one_remembers_the_session_was_cohort`, `it_stays_remembered_across_later_absent_reads`, `a_later_record_forgets_it` (legacy record and cohort record), `an_absent_answer_for_a_session_never_seen_as_cohort_is_just_legacy`, `an_evicted_session_is_forgotten`.
- [ ] **Step 2: Write the failing behaviour tests** in `deleted_session_tests.rs` (Review Focus 5). Each: a cohort session with two entries, read once through the handle so the process caches it, then `purge_cohort_log` and a purge of the record key. Through a handle from `new_with_replicas`:
  - `load_events_async`, `append_fenced(2, ..)`, `append_fenced(0, ..)`, the unfenced append and `ensure_log_async` each fail with an error that downcasts to `LogEndedError { ended: Deleted, .. }`;
  - afterwards `own_stream_exists()` is `false`.
  - `a_session_created_again_as_legacy_is_followed`: after the same deletion, put a legacy record for the key; `ensure_log_async` creates the stream and an append lands at 1.
  - `a_process_that_never_saw_the_record_takes_the_session_for_legacy`: same deletion, then `location::forget`; `ensure_log_async` creates `SESSION_<hash>`. The doc comment says this is the known residue and names the orphan-stream sweep.
- [ ] **Step 3: Extend `legacy_request_tests.rs`**: a legacy session whose record was purged, through a creating handle: `ensure_log_async` and a first append make the same requests as before this change (take the expected lists from the current test output before touching the code).
- [ ] **Step 4: Run** `cargo nextest run -p harnx-runtime -E 'test(/location::tests|deleted_session_tests|legacy_request_tests/)'`. Expected: the new tests fail (streams are created; errors are untyped).
- [ ] **Step 5: Implement** `ended.rs`, the cache bit and the `ensure_stream` gate. Add the new test module to `nats_session_log.rs`.
- [ ] **Step 6: Run** `cargo nextest run -p harnx-runtime -E 'test(/nats_session_log|nats_fixed_admission|cohort/)'`. Expected: pass.
- [ ] **Step 7: Commit** `fix(runtime): never create a stream for a deleted cohort session`.

### Task 4: A follower knows its log, and the watcher ends with it

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/follow.rs`, `existing.rs`, `crates/harnx-runtime/src/nats_worker/session_watcher.rs`
- Test: `crates/harnx-runtime/src/nats_session_log/follow_tests.rs`; the watcher's tests in `session_watcher.rs`

**Interfaces:**
- Consumes: `LogEnded`, `LogEndedError` (Task 3).
- Produces:
  ```rust
  /// The log a follower is on.
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub(crate) enum FollowedLog { Legacy, Cohort { incarnation: String } }
  impl Follower { pub(crate) fn log(&self) -> FollowedLog }
  // `same_as` is the log an earlier follower of this cursor was on.
  pub(crate) async fn follow_after(&self, client: &async_nats::Client, after: u64, same_as: Option<&FollowedLog>) -> Result<Follower>
  ```
  With `same_as`: a cohort follower whose record now names another incarnation, or a legacy record whose stream exists, fails with `LogEndedError { ended: CreatedAgain }`; a closed location, or no record and no stream, with `Deleted`; a legacy follower whose record now names a cohort location with `CreatedAgain`. `Legacy` to `Legacy` is unchanged, including the stream-not-found error for a missing stream. With `None`, behaviour is today's.
- The watcher keeps `Option<FollowedLog>` beside its cursor, sets it from the first follower it opens, passes it on every reopen, and returns from its loop when the error downcasts to `LogEndedError`, logging once at `info`.

- [ ] **Step 1: Write the failing tests** in `follow_tests.rs`: `a_follower_reports_the_log_it_is_on` (legacy and cohort); `reopening_after_the_session_was_created_again_ends` (old prefix purged, new incarnation with more entries than the cursor: `CreatedAgain`, where today the follower resumes inside the new log); `reopening_after_the_session_was_deleted_ends` (closed record, then record gone: `Deleted` both times); `reopening_on_the_same_log_resumes` (cohort and legacy).
- [ ] **Step 2: Write the failing watcher test**: `the_watcher_ends_when_its_session_is_deleted_or_created_again`: spawn the watcher on a cohort session, break its consumer (delete the consumer through the stream handle, as the existing reconnect test does), delete or re-create the session, and assert the task finishes within `WAIT`; and `a_broker_hiccup_still_reconnects` stays green.
- [ ] **Step 3: Run** `cargo nextest run -p harnx-runtime -E 'test(/follow_tests|session_watcher/)'`. Expected: the new tests fail.
- [ ] **Step 4: Implement.** Remove the paragraph in `follow_after`'s doc comment that says a reopened follower resumes inside a new log, and the sentence in `watch_from`'s that a re-creation does not end it.
- [ ] **Step 5: Run** the same filter with `--stress-count 20`. Expected: 20 of 20.
- [ ] **Step 6: Commit** `fix(runtime): end the session watcher when its log is deleted or created again`.

### Task 5: The observer, documentation, full verification

**Files:**
- Test: `crates/harnx-runtime/tests/it/nats_observer/cohort.rs`
- Modify: `docs/nats/retention.md` (Cleanup; Automatic Session Garbage Collection), `docs/development/identity-and-storage.md` (the cascade), `docs/development/sessions.md` (cohort log section), `docs/development/nats.md` (Following a session's log), `docs/nats/storage.md` (cohort streams bullet), `docs/a2a-operations.md` (the GC paragraph), `crates/harnx/src/cli/delete_args.rs` (help text names a stream)
- Modify (local, never committed): `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md`

- [ ] **Step 1: Observer test.** `nats_observer_cohort_loses_identity_when_the_session_is_deleted`: a captured cut, then `delete_session_state`. `capture_cut`, `read_window(0)`, `read_entry(1)`, `validate` and `refresh_identity` each fail as `identity_lost`, once with the record closed (paused at the purge is not needed: close the record by hand, as the neighbouring test does) and once after the whole cascade. If one does not, fix the observer in `nats_session_log/observer/` so a missing record under a pinned cohort location is identity lost.
- [ ] **Step 2: Document.** What deleting a cohort session does and in which order (fence, close, own stream, prefix purge, leftovers, record); what a failure at each point leaves; that the stream stays; what the process-local memory covers and what it does not; what ends a watcher. Remove "nothing deletes a cohort log yet" and its relatives.
- [ ] **Step 3: Amend the design** with a dated section recording decisions 1 to 6.
- [ ] **Step 4: Stack tests:** `cargo nextest run -p harnx-a2a-server --features fault-injection --no-fail-fast -E 'test(/multi_replica::admission::crash_/)'`. Expected: 7 pass.
- [ ] **Step 5: Full pipeline** from `docs/development/verification.md`, in its order. Expected: every step passes and the quality gate shows no new findings.
- [ ] **Step 6: Commit** `docs: describe deleting a cohort session`.

## Out of scope (next pull requests)

- Removing a cohort stream that is at least two days old, holds no messages and is named by no record; sweeping orphan prefixes (entries whose storage key has no record, or whose record names another prefix); stats, `harnx list orphan-streams`, the manual cleanup's byte estimate, the permission sample.
- The creation switch, and with it: refusing to create a log for a key with no record, which closes decision 3's residue.
- A worker that still believes it holds the lease can append into a session created again under its key until its next renewal fails. Legacy sessions behave the same way.

## Decisions and learnings

Written from the planning conversation, the execution ledger, the task and whole-branch reviews,
two independent model reviews and the branch's commits.

### Decisions

- **Decisions 1 to 6 above.** The developer approved them with the plan. Two were refined during the final review, as the next two entries say.
- **The manual expired-session cleanup does not retry its close (refines decision 1).** The plan retried a conflict "in both" cascades while the record still named the same location. Two independent reviews pointed out that the guarded cascade starts only for the revision its caller listed, and a retry closes and then deletes a record patched after that check, such as a session that became active again. The agent decided that the guarded cascade fails on the first conflict, before anything but the A2A fence has run, and the candidate is picked up on a later pass. `harnx delete session` keeps the retry.
- **A deletion that finds the session created again purges only the prefix it first read (refines decision 1).** The plan said to keep the first location for the purge and "go on" with the rest of the cascade, as a legacy session's deletion does today. The whole-branch review and both independent reviews noted that the rest of the cascade deletes by session id: the new session's lease, journal, plans, media, A2A rows, and its `SESSION_<hash>` stream if it was created again as legacy. Nothing of the old incarnation is left there, because the deletion that let the session be created again already ran the whole cascade. The agent decided to skip those steps, release the A2A fence and report `RevisionChanged`. A key that is absent on the re-read is not treated this way, and a legacy session keeps today's behaviour.
- **A reopen whose previous log was cohort reads the record fresh rather than trusting the location cache.** The plan did not settle it. Without the read, a cache that lost the session answers legacy and a deletion becomes an endless stream-not-found retry. The agent decided during Task 4; the whole-branch review judged it sound and nearly free, since a cached cohort location already costs one record read per open.
- **The cache answers two things, not one.** The plan specified one bit, "an absent answer that followed a cohort one". Task 3's review found that a stale legacy answer racing a re-creation as cohort could still create `SESSION_<hash>`, so the gate also refuses while the cache holds a cohort location (a plain retryable error), and a cohort read that loses to a newer absent answer still sets the bit. The agent decided on the reviewers' findings.
- **A deleted cohort session answers "deleted" wherever this process knows it was cohort.** Tail reads and a follower opened without `same_as` used to fall back to stream-not-found once the cache held the absent answer, which left a watcher whose first open came after the deletion retrying for ever. An independent review found it; the agent decided to answer the typed error there too.
- **A location stored as a JSON array is unreadable everywhere.** The derived deserializer accepted an array by position, so readers used such a location while the deletion could not close it. `mint` never writes one. An independent review found it; the agent decided to refuse a non-object in the shared decoder.
- **Every handle answers "deleted", not only creating ones.** The plan specified the gate in `ensure_stream` for handles with a replica count, and the first push documented that an open-only handle reported a `SESSION_<hash>` stream it could not open. A reviewer on the pull request asked for the classification on every handle; the agent agreed and extended it to the required read after the record purge as well. Entry-loading reads through an open-only handle still answer an empty log. The developer approved making the review fixes.
- **The manual cleanup also checks a record that is already closed.** With no close to write, no compare-and-swap would notice a record written while the A2A fence was taken, so the guarded entry reads the record again after the fence and fails if it changed. A failure after the fence purged the session's A2A context is reported with `partial_possible` set. Both came from a reviewer on the pull request; the agent decided, following the earlier refinement that the cleanup never goes on with a record it did not list.
- **`harnx delete session` reads an already-closed record again too, and a failed close releases the A2A fence before it returns.** A second review round on the pull request pointed out that the unguarded cascade had the gap the manual cleanup's recheck closed: a record found closed has no compare-and-swap, so a session created again while the fence was taken would lose its stream and leftovers. It now reads the record once more and treats it as a changed record. The same round found that a fence dropped on a failed close releases its lease from a spawned task, so an immediate retry could be refused. The developer asked for both fixes.
- **Declined on the pull request, with reasons in the threads:** fencing the cascade against a re-creation that lands after the close (the window a legacy session's deletion has today, listed as a limitation in `identity-and-storage.md`; raised again in the second round for a record found gone, and declined again); binding the close to a bucket generation; refusing an existing stray `SESSION_<hash>` on the cached answer alone (the same state is a session created again as legacy elsewhere); a changeset.
- **No pause hook in production code.** The race tests pause the cascade at a broker request it already makes (the A2A fence's registry read, the stream purge) through a NATS subject mapping. The agent decided before Task 2; reason: a hook is production code that exists for a test.
- **No changeset.** Nothing a user can observe changes while cohort creation is off. The agent decided; reason as stated.
- **Left for later, by name.** A first append that read the record before the close can land under the purged prefix (the orphan-prefix sweep removes it); a process that never saw the record can create a stray `SESSION_<hash>`, which is not always empty and blocks creating the ID again as cohort until the orphan sweep or another `harnx delete session` removes it (the creation switch must close this at the source); the watcher's log identity is taken at its first successful open, not with the cursor at activation; the gate in `ensure_stream` is not checked again after the stream lookup; a legacy stream deleted and created again under one key looks like the same log to a follower; the location cache is keyed by storage key only and evicts first-in-first-out; the orphan sweep can adopt a record created between its own check and the cascade; a filtered purge on a production-sized cohort stream has not been measured against the request timeout. The agent listed these from the reviews; the developer has not ruled on them.

### Learnings

- "Closing the location stops writers" is only half true. The close stops every append that reads the record. A writer on a cached open location keeps appending until the prefix purge, then finds the prefix empty where it expected entries, reads the record again and fails. The first documentation pass and two code comments said the close alone was the barrier.
- Which reads of a closed location fail took three attempts to state correctly. Entry-loading reads through an open-only handle answer an empty log, as for a missing legacy stream; tail reads, `follow_after`, required reads, `ensure_log_async` and every read through a creating handle fail as deleted.
- Purging a cohort prefix leaves the shared stream and every consumer on it alive, so a deleted cohort session's watcher does not end at the deletion. It sees nothing more and ends at its next reopen; the turn ends through lease loss. Deleting a push consumer sends the client nothing either: async-nats notices after two missed 5 s heartbeats, so a test that waits for it takes about 10 s.
- A failed close does not leave the A2A fence lease held until it expires, as the first report said: dropping the fence spawns a release. A command-line process that exits at once may never run that spawned task, which is why the superseded cascade awaits an explicit release.
- The quality gate reports `// qual:api` on a `pub(crate)` item as an orphan marker, and flags `downcast_ref` in some places; `error.chain().any(|cause| cause.is::<LogEndedError>())` recognises the typed error without it.
- Two of Task 4's new tests passed before the implementation, because the existing code already answered "deleted" for a closed location and for a gone record under a cached cohort location. The plan's expected failures for them were wrong.
- The independent reviews cover only non-test Rust sources: they skipped every test file and all the Markdown, so the documentation errors above were found by the task and whole-branch reviews only.
