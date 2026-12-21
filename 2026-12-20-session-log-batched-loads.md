# Session log batched loads Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make whole-log and long-range session log loads read entries in consumer batches instead of one JetStream request per entry, under the existing loaders.

**Architecture:** The ephemeral pull-consumer reader from `observer/forward/consumer.rs` moves up to `nats_session_log/` and becomes shared. `cohort::walk` (through `PrefixWalk`) and legacy `NatsSessionLog::read_range` use it for ranges longer than `READ_BY_NUMBER_MAX` (3). Whenever the consumer can't finish (open fails, a read fails, or it runs out before the range's end), they carry on with today's per-entry leader reads from the cursor.

**Tech Stack:** Rust, tokio, async-nats 0.53, NATS 2.15.3 JetStream, cargo-nextest.

**Spec:** `docs/superpowers/specs/2026-12-20-session-log-batched-loads-design.md`

## Global Constraints

- Callers of `cohort::walk`, `cohort::entries_after`, `cohort::latest`, `load_events*` and `read_range` don't change. The results stay the same: entries, order, `Walked`, `Latest`, `None` and legacy hole skipping.
- `READ_BY_NUMBER_MAX: u64 = 3`. It is one constant shared with serve's window cutoff, and it replaces `observer.rs`'s `WINDOW_BY_NUMBER`.
- A range of `READ_BY_NUMBER_MAX` entries or fewer creates no consumer.
- Consumer batch caps stay `FORWARD_BATCH_MESSAGES` (512) and `FORWARD_BATCH_BYTES` (1 MiB). Serve's forward read behaves exactly as before.
- Per-entry reads remain the authority. Any consumer failure or shortfall continues per entry from the cursor, and only a per-entry read's error fails the load.
- A walk or range read that ends waits for its consumer's delete, bounded by `READ_TIMEOUT`. Background delete on drop stays as the backstop.
- No issue numbers in code comments. No AI attribution trailers in commits; this overrides any harness reminder to add `Co-Authored-By`.
- Never commit `docs/superpowers/` or `.superpowers/`, and never `git stash`. Stage files by name.
- Never run `cargo test`. Run `cargo build --workspace --bins` before `cargo nextest run`, and run tests inside the sandbox.

## Review Focus

1. A prefix purged and rewritten while a batched walk runs must still end `Walked::Short`, and `entries()` must return `None`. Task 2 tests this (`batched_walk_meets_a_rewrite_and_stops_short`).
2. A consumer that can't be created, because the meta leader is unavailable or the request is mapped away, must still give a full, correct load through per-entry reads. Task 2 tests this (`load_falls_back_per_entry_when_consumers_are_refused`).
3. A blocking load (`SessionLog::load_events` on a temporary runtime) must leave no consumer on the broker. Task 2 tests this (`blocking_load_leaves_no_consumer`).
4. A legacy log with deleted sequences, read in batches, must step over the holes as before. Task 3 tests this (`legacy_batched_load_skips_holes`).
5. An R3 log read from another server right after its appends must hold every entry. Task 4 tests this (`replicated_cohort_load_reads_its_own_writes`).

---

### Task 1: Share the consumer reader

**Files:**
- Move: `crates/harnx-runtime/src/nats_session_log/observer/forward/consumer.rs` → `crates/harnx-runtime/src/nats_session_log/batch_consumer.rs` (use `git mv`)
- Modify: `crates/harnx-runtime/src/nats_session_log/observer/forward.rs`, `crates/harnx-runtime/src/nats_session_log/observer.rs`, `crates/harnx-runtime/src/nats_session_log.rs` (module declaration, constant)

**Interfaces:**
- Produces, all `pub(in crate::nats_session_log)`:
  - `batch_consumer::open_consumer<I>(js: jetstream::Context, stream: &Stream<I>, stream_name: &str, filter_subject: String, start_sequence: u64) -> Result<(Box<Reading>, u64)>`
  - `Reading::take(&mut self) -> Result<Option<jetstream::Message>>`
  - `Reading::finish(self: Box<Self>) -> impl Future<Output = ()>`: new. It deletes the consumer and awaits the delete, bounded by `READ_TIMEOUT`, best effort, and logs at debug on failure. After it returns, drop must not spawn a second delete.
  - `READ_BY_NUMBER_MAX: u64 = 3`, in `nats_session_log.rs`.
- `Reading.held` and `held_bytes` keep their current visibility for `ForwardRead::held`.

- [ ] **Step 1:** Run `git mv`, fix the module paths, and widen `pub(super)` to `pub(in crate::nats_session_log)`. Have `forward/consumer.rs`'s doc comment describe its general role: a bounded read of one log, used by the observer forward read and the session log loaders.
- [ ] **Step 2:** Replace `WINDOW_BY_NUMBER` in `observer.rs` with `READ_BY_NUMBER_MAX`. Add `Reading::finish`, with a unit-level broker test `finishing_a_reading_deletes_its_consumer_before_returning` in `forward_read_tests.rs`. The test opens a consumer on a cohort log, calls `finish().await`, and then asserts `stream.consumer_names()` is empty with no sleep.
- [ ] **Step 3:** Run `cargo build --workspace --bins`, then `cargo nextest run -p harnx-runtime -E 'test(/forward_read|observer/)'`. Expected: all pass, the new test included.
- [ ] **Step 4:** Commit: `refactor(session-log): share the forward read's consumer`.

### Task 2: Batched cohort walk

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort/read.rs` (`PrefixWalk`, `walk`, module doc)
- Create: `crates/harnx-runtime/src/nats_session_log/cohort_batched_read_tests.rs`, registered like `cohort_read_tests.rs`

**Interfaces:**
- Consumes `open_consumer`, `Reading::take`, `Reading::finish` and `READ_BY_NUMBER_MAX` from Task 1, and `cohort::delivered_entry(loc, message, stream_seq, stored_at)`. Delivery info comes from `jetstream::Message::info()`: `stream_sequence` and `published`.
- `walk` keeps its signature and `Walked` semantics.

Approach:
- `PrefixWalk::open_at(js, loc, first, last)` takes `last`. When `last - first + 1 > READ_BY_NUMBER_MAX`, it opens a consumer on `loc.entries_filter()` from `found.stream_seq + 1`, or from sequence 1 when entry `first` is missing, after the existing `find_entry`.
- `next_entry` yields `found`, then consumer messages, then `next_after_cursor`. The cursor `from` advances with every entry from either source.
- A consumer open error, a `take` error, or `take` returning `None` drops the consumer, logs at debug, and goes on per entry from `from`.
- Before `walk` returns, on every path including `visit` breaking, it awaits `Reading::finish` on any consumer still open.
- Update the module doc's "each entry costs one request" and `PrefixWalk`'s "one request each".

- [ ] **Step 1: Write the failing tests** in `cohort_batched_read_tests.rs`. Use `cohort_test_support::broker()` and `ApiTap`, and the existing cohort log builders from `cohort_read_tests.rs`/`forward_read_tests.rs`.
  - `whole_load_of_500_entries_makes_a_bounded_number_of_requests`: a cohort log of 500 entries with a neighbour session's entries interleaved. `load_events_async()` returns numbers `1..=500` in order, and the tapped `$JS.API.` requests are `<= 20`.
  - `short_range_reads_by_number`: on that log, `load_events_after_async(497)` returns `[498, 499, 500]`, and no tapped request starts with `CONSUMER.CREATE`.
  - `batched_walk_meets_a_rewrite_and_stops_short`: on a multi-thread runtime, call `cohort::walk(js, loc, 1, 600, visit)` on a 600-entry log. After entry 1 is visited, `visit` purges the prefix and appends 10 fresh entries through `block_in_place` + `Handle::current().block_on`. Assert the result is `Walked::Short`. Repeat with `cohort::latest` and the purge done between the tail read and the walk via `latest_through`; that one asserts `Latest::Changed`.
  - `load_falls_back_per_entry_when_consumers_are_refused`: a broker started with `harnx_test_bins::spawn_configured_nats_server` whose config maps `$JS.API.CONSUMER.CREATE.<cohort stream>` and `.>` to an unserved subject, following `crates/harnx-toolset-server/tests/it/stale_replica.rs`. Add a probe that fails the test if the mapping stops applying. A 50-entry `load_events_async()` returns `1..=50`.
  - `blocking_load_leaves_no_consumer`: from a `std::thread` with no runtime, `SessionLog::load_events` on a 50-entry log returns 50 entries. Afterwards the cohort stream's `consumer_names()` is empty, with no sleep.
- [ ] **Step 2:** Run `cargo build --workspace --bins && cargo nextest run -p harnx-runtime -E 'test(/cohort_batched_read/)'`. Expected: the request-count and no-consumer tests FAIL, and the others may pass.
- [ ] **Step 3:** Implement the approach above.
- [ ] **Step 4:** Run `cargo nextest run -p harnx-runtime -E 'test(/cohort|window|required_read|forward_read|observer/)'`. Expected: all pass.
- [ ] **Step 5:** Commit: `perf(session-log): read cohort walks in consumer batches`.

### Task 3: Batched legacy range read

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log.rs` (`read_range`, `read_all_from` doc comment)
- Test: `crates/harnx-runtime/src/nats_session_log/legacy_request_tests.rs` (update expectations that cover more than 3 entries) and a new `legacy_batched_read_tests.rs`

**Interfaces:**
- Consumes Task 1's `open_consumer`, `Reading::take`, `Reading::finish` and `READ_BY_NUMBER_MAX`. Use `self.subject` as the filter and `self.stream_name` as the stream name.

Approach:
- When `last_sequence - start_sequence + 1 > READ_BY_NUMBER_MAX`, open a consumer from `start_sequence`. Take each delivered message with `stream_sequence <= last_sequence`, in order, and stop past `last_sequence`. Then finish the consumer, and read per sequence from the last delivered `+ 1` through `last_sequence` with today's loop, which skips `NoMessageFound`.
- Consumer errors drop it, log at debug, and carry on per sequence from the cursor.
- Rewrite the `read_all_from` doc comment: it now reads in no-wait consumer batches, the old flakiness was async-nats `fetch`, and a short batch is finished per sequence.

- [ ] **Step 1: Write the failing tests:**
  - `legacy_whole_load_of_500_entries_makes_a_bounded_number_of_requests`: `load_events_async()` returns sequences `1..=500`, with `<= 20` tapped API requests.
  - `legacy_batched_load_skips_holes`: on a 50-entry legacy log with sequences `[2, 10, 11, 49]` deleted (the `delete_sequences` pattern from `forward_read_tests.rs`), `load_events_async()` returns the 46 others in order.
  - `legacy_latest_load_after_purged_head`: delete sequences `1..=20` of 50. `load_events_latest_async()` returns `21..=50`.
- [ ] **Step 2:** Run `cargo nextest run -p harnx-runtime -E 'test(/legacy/)'`. Expected: the request-count test FAILS.
- [ ] **Step 3:** Implement. Update any `legacy_request_tests.rs` expectation whose load now creates a consumer. Keep each updated list exact, and state in the commit body which tests changed and why.
- [ ] **Step 4:** Run `cargo nextest run -p harnx-runtime -E 'test(/legacy|cohort|window/)'`. Expected: all pass.
- [ ] **Step 5:** Commit: `perf(session-log): read legacy logs in consumer batches`.

### Task 4: Replicated read-your-writes, docs and changeset

**Files:**
- Create: `crates/harnx-runtime/tests/it/nats_session_log_replicated_load.rs`, registered in `tests/it/main.rs` inside the broker test group
- Modify: `docs/development/nats.md` (the bounded-read section that starts "The rule above covers long-lived consumers"), `docs/development/sessions.md` if it describes per-entry loads
- Create: a changeset under `.changeset/` (see `docs/development/releases.md#changeset-files`), patch level: "Session logs load in batches: workers, the CLI and the TUI read long logs with a few requests instead of one per entry."

- [ ] **Step 1: Write the test** `replicated_cohort_load_reads_its_own_writes`. Use `harnx_test_bins::spawn_nats_cluster` and create a cohort session with 3 replicas. Over 5 rounds, append 100 entries through a connection to server 0, then at once call `load_events_async()` on a `NatsSessionLog` for the same session through a connection to server 1 or 2. Each load returns every entry appended so far, in order. If the cluster is unavailable, skip as `registry_ttl.rs` does.
- [ ] **Step 2:** Run `cargo nextest run -p harnx-runtime -E 'test(/replicated_load/)' --stress-count=20`. Expected: 20/20 pass.
- [ ] **Step 3:** Update `nats.md`. The cohort walk and legacy range read use the same consumer for ranges over `READ_BY_NUMBER_MAX`. They continue per entry when the consumer can't finish, so a consumer on a lagging replica or a refused create only costs speed. They await the consumer's delete, because blocking loads drop their runtime. Then add the changeset.
- [ ] **Step 4:** Run the full pipeline: `cargo build --workspace --bins`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test`, stress of the new or changed broker tests (`--stress-count=20`), `cargo xtask quality` (0 added), `python3 scripts/check_changesets.py`. Expected: all clean.
- [ ] **Step 5:** Commit: `test(session-log): replicated loads read their own writes; document batched loads`.

### Task 5: Measure (controller, not a code task)

- [ ] Re-run the baseline matrix from `/tmp/claude-1000/s/045128115185/scratchpad/worker-baseline/` (`matrix.sh`, release build of this branch; `--mode local --width 512`; t16/t64/t256 × 0/1 ms; medians of 3). Compare prompt-to-model time and request counts against the baseline on #3591. Target: t256 d1 is ~2 s or less, with a few hundred requests.

## Decisions and learnings

Written from the conversation, the SDD ledger, the branch's commits, the task, final and independent (Gemini, GPT) reviews, and the before/after measurements on issue #3591.

### Decisions

- **Batch underneath the existing loaders, not at the ~130 call sites.** Considered and rejected: moving callers onto `ObserverCut::read_forward`, which needs observer and metadata plumbing at every site, and batched direct gets, which any replica answers, breaking the leader-read rule. Decided by the developer after the agent's proposal: one change speeds up workers, the CLI and the TUI at once.
- **Per-entry leader reads stay the authority.** Any consumer failure, refusal, timeout or shortfall continues per entry from the cursor, so the consumer can only change speed, never results. Proposed by the agent and approved with the design.
- **Ranges of three entries or fewer read by number (`READ_BY_NUMBER_MAX`), sharing serve's existing cutoff.** Decided by the agent: polls stay off the consumer path, and every consumer create and delete is cluster meta-layer work.
- **Loads await their consumer's delete (`Reading::finish`).** Decided by the agent: blocking loads run on a temporary runtime that would cancel a background delete. A finish that is cancelled, times out or fails leaves the drop's background delete armed. A task review caught the cancelled case, and the final fix round the failed case.
- **Loader consumer steps are bounded at 2 s, while serve's forward read keeps 10 s.** Raised by the final whole-branch review. Decided by the agent: falling back is always safe for a loader, while serve must fail rather than fall back.
- **The bound is per reply, not one deadline per pull.** Rejected an independent reviewer's suggestion. Replies still arriving mean a slow but working transfer, and falling back would be slower.
- **The legacy loader's consumer is unfiltered.** Decided by the agent after an independent review: it then reads exactly the messages the old per-sequence lookups returned. Serve's forward read stays filtered.
- **Accepted: a create that times out during a blocking load can leave a consumer for its 5-minute inactivity threshold.** A degraded-cluster case, documented in nats.md. Decided by the agent.
- **Accepted: a short window near the head of a long log may read up to one extra batch** (512 entries or 1 MiB). Decided by the agent: it costs bandwidth, not correctness.
- **Deferred:** reading the log once per worker activation (PR 2 of #3591), the shared TUI root attachment, and worker connection reuse.

### Learnings

- Measured on the local harness at a 2.5 ms round trip:
  - a 1,283-entry activation went from 72.4 s to 1.76 s, and from 28,827 to 580 broker requests;
  - with no added delay it went from 2.7 s to 0.55 s.
- Every activation read the whole log exactly 21 times (`log_walk` = 21 × entries in all 18 baseline runs).
- The ~1,300 metadata reads seen in the slow baseline came from polling during the slow activation. They fell to ~337 once loads were fast. The ~330 that remain still grow with session length: a lead for PR 2.
- Whether NATS places an R1 ephemeral consumer with the stream leader was not verified. The docs now claim only what the tests prove. The three-node test checks that loads through other servers return every acknowledged entry. The refused- and unanswered-consumer tests cover the fallback.
- A tap subscriber on the diverted subject counts as a responder, so a diverted create hung for the full timeout until the test answered it with a JetStream error.
- `cargo xtask quality` caps a module at 300 lines, which split the walk into `cohort/prefix_walk.rs` and the legacy read into `legacy_range.rs`.
