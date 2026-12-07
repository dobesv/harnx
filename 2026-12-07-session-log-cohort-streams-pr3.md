# Session log cohort streams, pull request 3: a prefix per incarnation

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give every incarnation of a cohort session its own subject prefix, so a session deleted and created again never shares a prefix with its earlier self, and fold in three follow-ups from the reviews of pull request 2.

**Architecture:** Today a cohort session's prefix is `slog.<date>.<label>.<storage key>`, and a session created again on the same UTC day reuses it under a new incarnation token. Every hazard the reviews of pull request 2 deferred to deletion comes from that reuse. This pull request appends the incarnation to the prefix (`slog.<date>.<label>.<storage key>.<incarnation>`), which makes those states unrepresentable instead of defended against, while nothing outside tests creates cohort sessions and so nothing needs migrating. The creation claim then stops probing the prefix, because a new session's prefix is new by construction.

**Tech Stack:** Rust, Tokio, async-nats 0.53, JetStream on nats-server ≥ 2.15, cargo nextest.

**Spec:** `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md` (sections "Layout", "Appending", "Creating and deleting"). This plan amends the layout; Task 5 records the amendment in the spec. Background: `docs/development/sessions.md` and `docs/development/nats.md`.

## Decisions this plan rests on (approved by the developer on 2026-12-07)

### 1. The incarnation goes into the prefix

Deletion, which the next pull request adds, closes a session's location, purges its prefix and removes its record. With a reused prefix, a process that still holds the old incarnation's cursor, cached location or half-finished first append can then act on the new incarnation's log:

- A writer that read the record just before the deletion publishes entry 1, fenced only on "the prefix is empty", after the purge. Depending on timing the entry blocks the session's re-creation for the day (the claim finds entries with no record) or becomes the new log's first entry. Its stream check and publish both retry for up to 15 s, so the window is not small. Nothing detects it afterwards.
- A follower that reopens from an entry number resumes inside the new log once it is long enough.
- History pages, tail numbers and reads served through a stale cached location answer from the new log without noticing.

Alternatives considered:

- **Keep the layout and add defences** (verify the record after publishing entry 1 and delete a stray; teach the append path that a foreign tail under the recorded location is a stray; per-entry incarnation checks in windows, tails and reads; an identity carried with every cursor). Each closes one path, they interact, and two reviewers already found one such interaction (the follower's incarnation check turning a stray into a watcher that reopens forever).
- **A tombstone** the deleter publishes at `<prefix>.0` after the purge, so a stale first append is refused by the server. One publish per deletion, but every reader of a tail, every walk, the claim and the follower must learn that entry 0 means empty.
- **The incarnation in the prefix (chosen).** A stale first append, an open follower and a read through a cached location act on the dead incarnation's prefix and nowhere else. (Corrected after the whole-branch review: as first written this said a stale writer could "only ever touch the dead incarnation's prefix". A stale writer that expected entries and finds its purged prefix empty reads the record again and is re-pointed to the new location, as on a legacy session; only the lease keeps it out.) The cost is 33 bytes per subject (about 80 MB of subject index across the cluster at the design's 2.5 million entries), and a stale first append can still land in a dead prefix and be reported as stored; it is garbage there, which the orphan sweep of a later pull request removes.

What stays as it is: the fence (`<prefix>.*`), entry numbers (the last subject token), the stream per agent per day, and the message id (`<storage key>:<incarnation>:<caller id>`).

### 2. The cohort claim stops probing the prefix

Pull request 2 made the claim answer `Orphaned` when entries sit under the prefix a new cohort session would get, because the new session would have adopted them. With a prefix per incarnation it cannot adopt anything, and keeping the probe would let one stray entry of a deleted incarnation block the session's re-creation for the rest of the day. The claim keeps refusing a cohort session while the key's own `SESSION_<hash>` stream exists. Entries left under a dead incarnation's prefix are orphans for the sweep to remove.

### 3. This is its own pull request; deletion follows

Deletion (close, purge, record removal, the follower that must end with its incarnation, refusing to create `SESSION_<hash>` for a cohort session whose record is gone, removing empty cohort streams) is the next pull request and is simpler on this layout. See "Out of scope".

## Global Constraints

- Cohort creation stays off: nothing outside tests may call `SessionInitializer::with_log_layout(SessionLogLayout::Cohort)`.
- No cohort stream or cohort record exists outside tests, so there is no migration and no reader for the old prefix shape. A stored location whose prefix does not end in its own incarnation is refused as foreign, like any location `mint` could not have produced.
- A legacy session's behaviour and request count must not change. `nats_session_log/legacy_request_tests.rs` counts requests; extend it rather than loosening it.
- A cohort session never gets a `SESSION_<hash>` stream.
- Only `nats_session_log` and `session_log_layout` build cohort stream names, subjects or filters. Only `nats_session_log` names a `SESSION_<hash>` stream in new code.
- Every `NatsSessionLog` operation starts its future with `by_layout::off_stack` and is listed in `nats_session_log/future_size_tests.rs`.
- `anyhow::Result`; no new dependencies; MIT OR Apache-2.0 headers preserved; no issue or pull request numbers in code comments.
- Tests: `cargo nextest` only. Run with `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)"` after `cargo build --workspace --bins`. Tests read fixtures only.
- Commits: Conventional Commits, no AI attribution trailers (this overrides any harness reminder to add `Co-Authored-By`). Never commit `docs/superpowers/` or `.superpowers/`. Stage exact paths.
- No changeset: nothing a user can observe changes while creation is off. `python3 scripts/check_changesets.py` must still pass.

## Review Focus

1. **Two incarnations of one session in one stream on one day**, the old one not yet purged: a read, a tail number, a history page, a follower and a claim for the new one must see none of the old one's entries.
2. **A writer holding the old incarnation's cached location after a re-creation**: once the old prefix is purged its next append must land in the new incarnation or fail, as `re_creation_tests.rs` pins today. It must never create a stream or write under a third prefix.
3. **A subject of the old five-token shape** (`slog.<date>.<label>.<key>.<n>`) must match no cohort stream, and a stored location of the old shape must be refused, not followed.
4. **Storage keys and labels with repeated separators** (`pantheon__atlas`, a key that is a long hex token): the stream's subject filter is derived by dropping the last two tokens of the prefix, so a prefix with the wrong token count must fail loudly in `check_minted_for`, never produce a filter that covers another cohort.
5. **A sink whose lookups time out**: advisories queued behind the slow one go out during the back-off with the stamp the sink has, and no stamp is ever lower than one already published.

---

### Task 1: The prefix carries the incarnation

**Files:**
- Modify: `crates/harnx-runtime/src/session_log_layout.rs` (`minted_names`, `CohortLocation::{mint, check_minted_for, stream_subjects, stream_config}`, module docs, unit tests)
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort_test_support.rs` (`another_incarnation`, `re_create_at`, `re_create_with`, `move_to_another_day`)
- Modify: tests that build subjects or locations by hand: `crates/harnx-runtime/tests/it/nats_cohort_contract.rs`, and whichever of `re_creation_tests.rs`, `append_recovery_tests.rs`, `cohort_read_tests.rs`, `cohort_tests.rs`, `follow_tests.rs`, `layout_change_tests.rs`, `required_read_tests.rs`, `stale_window_tests.rs` fail
- Modify: doc comments that describe a re-created session as keeping its prefix (`grep -rn 'same stream and prefix\|keeps its stream and prefix\|prefix it had before' crates/harnx-runtime/src`)

**Interfaces:**
- Changes: `CohortLocation::mint(agent, storage_key, created_at)` returns `prefix = "slog.<yyyymmdd>.<label>.<storage key>.<incarnation>"` with the same 32-hex incarnation it stores in `incarnation`. `entry_subject`, `entries_filter`, `entry_number` and `message_id` keep their code.
- Changes: `check_minted_for` passes only when the stream is the minted one and the prefix is exactly the minted session prefix, a dot, and `self.incarnation`, with a non-empty incarnation of `[a-z0-9]` only. `closed` may still differ.
- Changes: `stream_subjects()` is `slog.<yyyymmdd>.<label>.*.*.*`; the cohort part is the prefix without its last two tokens. `stream_config` describes the same cohort part.
- Test helpers: `another_incarnation(old)` returns a location with a new incarnation and the prefix that goes with it. `re_create_at(js, metadata, new)` purges the prefix the record names now, then points the record at `new`.

- [ ] **Step 1: Write the failing unit tests** in `session_log_layout.rs`:
  - `mint_puts_the_incarnation_at_the_end_of_the_prefix`: the prefix is `slog.20261203.pantheon__atlas.<key>.<incarnation>` and two mints for one session differ in prefix.
  - `stream_subjects_cover_every_incarnation_of_every_session`: `slog.20261203.pantheon__atlas.*.*.*`.
  - `a_location_whose_prefix_names_another_incarnation_is_foreign`, `a_location_of_the_old_shape_is_foreign` (prefix without the incarnation token), `a_location_with_an_incarnation_that_is_not_one_token_is_foreign` (`a.b`, `*`, empty).
  - `entry_number_reads_only_this_incarnation_s_subjects`: a subject under another incarnation of the same session is `None`.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/session_log_layout/)'`. Expected: the new tests fail.
- [ ] **Step 3: Implement** the layout change and update the helpers.
- [ ] **Step 4: Add the broker tests** in `cohort_tests.rs` (or the file that holds the nearest neighbour):
  - `two_incarnations_of_a_session_do_not_see_each_other`: append 3 entries under one location, point the record at `another_incarnation` without purging, append 1 through a fresh handle after `location::forget`; the new log reads as that one entry numbered 1, `tail_number_async` is 1, and the old prefix still holds 3.
  - `a_subject_of_the_old_shape_matches_no_cohort_stream`: publishing to `slog.<date>.<label>.<key>.1` after the stream exists gets no stream (a JetStream publish error), and the stream's message count is unchanged.
- [ ] **Step 5: Repair the existing tests** by this rule: a test that failed only because a helper used to re-create a session under the same prefix is kept with its assertions and now runs against a new prefix; a test that stores another incarnation's entry directly under a location stays as it is; a test whose only subject was two incarnations sharing a prefix through a re-creation, and that cannot be expressed otherwise, is deleted with a line in the report saying which and why. Do not loosen an assertion to make a test pass.
- [ ] **Step 6: Run** `cargo nextest run -p harnx-runtime -E 'test(/session_log_layout|nats_session_log::|nats_cohort_contract|session_watcher|nats_event_sink|metadata_claim|cohort_open/)'`. Expected: all pass except `metadata_claim::cohort_entries_without_a_record_are_an_orphan`, which Task 2 replaces; say so in the report if it fails.
- [ ] **Step 7: Commit** `refactor(runtime): give each incarnation of a cohort log its own prefix`.

### Task 2: The claim stops probing the prefix, and asks the log layer about the session's own stream

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session/metadata.rs` (`create_or_read_metadata`, `prepare_and_create`, `transcript_exists`, `SessionMetadataClaim::Orphaned` docs)
- Modify: `crates/harnx-runtime/src/nats_session_log.rs` (remove `prefix_holds_entries`), `crates/harnx-runtime/src/nats_session_log/legacy_stream.rs`
- Test: `crates/harnx-runtime/tests/it/nats_session/metadata_claim.rs`, `crates/harnx-runtime/src/nats_session_log/legacy_request_tests.rs`

**Interfaces:**
- Produces: `impl NatsSessionLog { pub(crate) async fn own_stream_exists(&self) -> Result<bool> }` in `legacy_stream.rs`: one `get_stream` for `SESSION_<hash>`, `false` when it is missing, any other error returned. It never creates the stream, whatever the handle's replica count, and never reads the record.
- Changes: `transcript_exists` is removed; both of its callers (the legacy probe in `create_or_read_session_metadata` and the cohort arm of `create_or_read_metadata`) call `NatsSessionLog::new(jetstream, key).own_stream_exists()` and keep the context `failed to inspect session stream '<name>'`.
- Changes: `prepare_and_create` no longer probes. It prepares, checks the layout was kept, builds the record and creates it, returning the created record or `None` when another creator's record was there first. `Creation::OverEntries` and `prefix_holds_entries` go.

- [ ] **Step 1: Write the failing tests.**
  - In `metadata_claim.rs`, replace `cohort_entries_without_a_record_are_an_orphan` with `a_cohort_session_created_again_starts_empty`: create a cohort session, append one entry, remove its record from the bucket, claim the same id with a cohort initializer. Expect `Created`, a location whose prefix differs from the first, an empty transcript through a new handle, and the first entry still stored under the first prefix.
  - In `legacy_request_tests.rs`: `own_stream_exists` makes exactly one request for an existing stream and one for a missing one, and a missing stream is not created through a handle built with `new_with_replicas`.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/metadata_claim|legacy_request/)'`. Expected: the new claim test fails with `Orphaned`; the request test fails to compile.
- [ ] **Step 3: Implement.** Reword the docs on `SessionMetadataClaim::Orphaned` and `create_or_read_session_metadata`: a transcript without metadata means the session's own stream, for either layout.
- [ ] **Step 4: Run** the same filter plus `test(/nats_session::|cohort_open/)`. Expected: all pass, including `a_cohort_claim_over_an_empty_session_stream_is_refused` and `a_legacy_claim_ignores_orphaned_cohort_entries`.
- [ ] **Step 5: Commit** `refactor(runtime): stop probing a cohort prefix in the creation claim`.

### Task 3: The follower without the incarnation check, and a resume test that can fail

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/follow.rs` (`Numbering`, `Follower::next` docs), `crates/harnx-runtime/src/nats_session_log/cohort.rs` (`of_another_incarnation` if nothing else uses it)
- Test: `crates/harnx-runtime/src/nats_session_log/follow_tests.rs`

**Interfaces:**
- Changes: `Numbering::Subject` no longer compares a delivered message's id with the location's incarnation: every subject under the prefix belongs to it. The check that an entry's number is above the last one delivered stays, with its error text.
- A follower still reads the record fresh each time it opens and follows the location the record names. Carrying the incarnation across a reopen belongs to the deletion pull request; keep the doc comment that says so, reworded for the new layout.

- [ ] **Step 1: Write the failing tests** in `follow_tests.rs`:
  - Rewrite `a_cohort_follower_resumes_after_an_entry_number` on `two_sessions`: the second session appends `b1`, `b2`; the first `e1`, `e2`; the second `b3`; the first `e3`, `e4`. `follow_after(first, 2)` delivers `(3, e3)` then `(4, e4)`. Confirm it fails against a follower changed to treat `after` as a stream sequence, then restore the follower.
  - Replace `a_cohort_follower_ends_at_an_entry_of_another_incarnation` with `a_cohort_follower_does_not_see_a_session_created_again`: follow from 0 on an ensured empty log, re-create the session with one entry, then append one entry under the old location directly; the follower delivers that one and nothing from the new incarnation.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/follow/)'`. Expected: both pass. The first is a coverage fix, proven by the mutation in Step 1; the second pins what removing the check must keep. Store its old-location entry with the old incarnation's message id.
- [ ] **Step 3: Implement.** Remove the check and any helper only it used.
- [ ] **Step 4: Run** `cargo nextest run -p harnx-runtime -E 'test(/follow|session_watcher|future_size/)'`, then `--stress-count 20` on `test(/follow|session_watcher/)`. Expected: all pass.
- [ ] **Step 5: Commit** `refactor(runtime): drop the follower's incarnation check`.

### Task 4: The event sink backs off after a lookup that timed out

**Files:**
- Modify: `crates/harnx-runtime/src/nats_event_sink.rs` (`LiveSeq`, `refresh`, the constants' docs, the test module)

**Interfaces:**
- Changes: a tail lookup that gets no answer within `LIVE_SEQ_LOOKUP_TIMEOUT` sets `retry_not_before` to now plus `LIVE_SEQ_TIMEOUT_BACKOFF` (2 s), whether or not a lookup has succeeded before. A lookup that fails with an error keeps today's rule: back off only while none has succeeded. `LiveSeq` holds the back-off as a field so a test can shorten it.

- [ ] **Step 1: Write the failing test:** extend `a_slow_lookup_does_not_stall_the_publisher`, or add `a_lookup_that_timed_out_is_not_repeated_at_once`: after the unanswered lookup, a second publish inside the back-off makes no lookup and carries the stamp the sink has; a publish after the back-off looks up and carries the new tail.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/nats_event_sink/)'`. Expected: the new assertion fails (a lookup is made).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the same filter and `test(/nats_event_fanout/)`, then `--stress-count 20` on `test(/nats_event_sink/)`. Expected: all pass, including `a_failed_lookup_after_a_good_one_does_not_back_off`.
- [ ] **Step 5: Commit** `fix(runtime): back off after an advisory stamp lookup times out`.

### Task 5: Documentation, stack headroom, full verification

**Files:**
- Modify: `docs/development/sessions.md` (cohort log section), `docs/development/nats.md` (following a session's log), `docs/nats/storage.md` (cohort streams bullet)
- Modify (local, never committed): `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md`

- [ ] **Step 1: Document.** In `storage.md`: the subject shape and the stream's subject filter. In `sessions.md`: a session created again gets a new prefix, so entries of an earlier incarnation are never read as its own and are left for the orphan sweep; the claim refuses a cohort session only over the key's own stream. In `nats.md`: what a follower checks now. Remove sentences describing the reused prefix and the per-message incarnation check.
- [ ] **Step 2: Amend the design** with a dated section "Amendment: a prefix per incarnation" giving the new layout row, the reason, and the sentences of "Appending" and "Creating and deleting" it replaces.
- [ ] **Step 3: Run the stack tests:** `cargo nextest run -p harnx-a2a-server --features fault-injection --no-fail-fast -E 'test(/multi_replica::admission::crash_/)'`. Expected: 7 pass.
- [ ] **Step 4: Run the full pipeline** in `docs/development/verification.md` in its documented order. Expected: every step passes and the quality gate shows no new findings (removing `prefix_holds_entries` must not leave a stale suppression or an unused helper behind).
- [ ] **Step 5: Commit** `docs: describe the cohort prefix per incarnation`.

## Out of scope (the next pull request: deletion)

- The cascade for a cohort session: after the A2A fence, close the location with a compare-and-swap on the revision the cascade captured (editing the raw record, since the cascade does not decode it), carry the new revision to the final purge, purge `<prefix>.*` where a legacy session's stream is deleted, in both `delete_session_state` and the guarded deletion.
- A cohort session whose record is gone must not get a `SESSION_<hash>` stream: a read or append through a handle that may create streams, and `ensure_log_async`, create one today when the fresh read finds no record.
- The watcher's follower reopens at whatever the record names. It must remember the incarnation it follows and stop when the record names another or none; the turn then ends through lease loss, as it does for a deleted legacy session.
- Removing a cohort stream that is at least two days old, holds no messages and is named by no record.
- A worker that still believes it holds the lease can append into a session created again under its key until its next renewal fails (up to 10 s). Legacy sessions behave the same way today.
- Orphan prefixes, stats, the CLI and the permission sample; then the creation switch.

## Decisions and learnings

Written from the planning conversation, the execution ledger, the task and whole-branch reviews,
two independent model reviews and the branch's commits.

### Decisions

- **The incarnation goes into the prefix (decision 1 above).** Alternatives: keep the shared prefix and add a defence per stale path, or a tombstone at `<prefix>.0`. The developer decided, on the agent's recommendation, because the defences interact and the layout cannot change cheaply once cohort creation is on.
- **The claim stops probing the prefix (decision 2), and deletion is the next pull request (decision 3).** The developer approved both with the plan.
- **A stale writer that finds its purged prefix empty reads the record again and follows the session.** The plan did not list this change; the alternative was to answer a conflict. The agent decided during Task 1, and the whole-branch review agreed: the plan's Review Focus 2 and two existing tests require a stale append to land in the new incarnation or fail, and on this layout an empty prefix is the only signal left. A legacy session behaves the same way; only the lease keeps a dead incarnation's worker out.
- **Stored locations are checked more strictly than the plan asked.** The plan required a non-empty `[a-z0-9]` incarnation. An independent review pointed out that this accepts incarnations `mint` cannot produce, and that a storage key with a dot skews the stream's subject filter. The agent decided to require exactly 32 lowercase hex characters and a storage key of `[A-Za-z0-9_-]`, since the plan's own constraint is that any location `mint` could not have produced is refused.
- **The sink backs off 2 s after a timed-out lookup even before any lookup has succeeded**, where any failure used to back off 5 s in that state. The plan's text said so; the whole-branch review was asked and agreed: a timeout says the broker is slow, not that the log is missing, and a longer back-off holds a stale stamp longer.
- **`session_log_location` stays public with a `qual:api` marker** although only tests call it since the claim stopped probing. Alternatives: make it test-only (not possible, integration tests link the non-test library) or have tests decode the extension by hand (repeats the decode and drops the mint check). The agent decided on the whole-branch reviewer's recommendation; stats, the CLI and the orphan sweep will read through it.
- **The claim's re-creation test asserts at the stream, not through a log handle.** The plan asked for "an empty transcript through a new handle", which cannot hold in an integration test: the process-wide location cache still names the first incarnation, whose prefix is not purged. The agent decided before Task 2; the handle-level read is pinned by a unit test that can drop the cached location.
- **No changeset.** Nothing a user can observe changes while cohort creation is off, except that the sink's back-off also applies to legacy sessions; the 2 s lookup bound it tunes was itself unreleased. The agent decided; reason as stated.
- **Deferred to the deletion pull request, by name:** a fenced append with `n > 0` through a creating handle now reaches `ensure_stream` when the record is gone (unfenced and first appends already did); an open follower does not end when its session is created again, it idles on the dead prefix; a record replaced without a purge of its prefix splits processes by the age of their cached location, and the claim no longer stops the same-day case; the sink's stamp keeps the old incarnation's higher number after a re-creation; the foreign-incarnation check on a tail entry is now reachable only through a direct store and can go or stay deliberately.

### Learnings

- The amendment's first wording, "a stale writer, follower or cache can only ever touch the dead incarnation's prefix", was too strong, and the developer approved the plan with it. It holds for a stale first append, an open follower and a read through a cached location. It does not hold for a writer that expected entries: once its prefix is purged, a fresh read re-points it to the new incarnation, as on a legacy session.
- "A location may be replaced only after its old prefix is purged" survives the layout change as an invariant deletion must keep. The new layout keeps a stale process and a fresh one apart while the dead prefix holds entries; it does not make the stale process notice.
- A follower can still see an entry number that does not rise without any re-creation: a prefix emptied behind the record's back and written again restarts at 1 under the same prefix and incarnation. Comments that blamed "another incarnation" or "something other than an append through this location" were both wrong; the error text had it right.
- Removing a production caller can turn its helper into dead code for the quality gate even when integration tests still use it; `tests/it` links the non-test library, so `#[cfg(test)]` is not an option there.
- Task 2's new claim test passed before its implementation, because Task 1 had already made the probe find nothing. The plan's expected failure ("fails with `Orphaned`") was wrong; the only failing-first evidence for that task is the request-count test.
- The process-wide location cache makes "read through a new handle" in an integration test mean "read through whatever location this process cached", which is why re-creation tests either purge the old prefix or drop the cached location.
