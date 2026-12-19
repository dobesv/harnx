# Forward Log Reads (PR 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make attaching to a session cost a handful of JetStream requests plus one bulk read per pass, instead of about 11 sequential requests per log entry, without changing what any reader computes.

**Architecture:** A new `ForwardRead` streams one session's entries in order from an ephemeral ordered pull consumer filtered to that session, and supports both log layouts. `ObserverCut::read_window` pages through it, so `ReplayPlan::scan`/`advance` and the other paging callers get bulk reads unchanged. `SourceReader` keeps a `ForwardRead` as read-ahead and drops its per-record metadata checks. The session actor stops loading the same cut three times per attach. A harness fixed for cohort sessions measures before and after, at staging-like latency.

**Tech Stack:** Rust (tokio, anyhow), async-nats 0.53 (`jetstream::consumer::pull::OrderedConfig`), NATS 2.15.3, Python 3 stdlib (harness), cargo nextest.

**Spec:** `docs/superpowers/specs/2026-12-18-transcript-load-forward-reads-design.md` (PR 1 section). Read it first; this plan argues from it.

## Global Constraints

- **Toolchain:** NATS server 2.15.3 (`.tool-versions`) and async-nats 0.53 with the workspace features. No new dependencies.
- **Reads stay on the stream leader.** Use a consumer on the session's stream. Never `DIRECT.GET` or `allow_direct`.
- **Every plan still reads from entry 1.** PR 1 changes how entries are read, not which entries or what is derived from them.
- **No new `SessionLogEntry` variant and no wire change.** Snapshot bytes for a given cut must equal today's.
- **Memory stays bounded:** descriptors, plus one decoded record, plus up to 1.5 × `FORWARD_BATCH_MESSAGES` (96) undelivered messages in the consumer buffer. async-nats refills at half a batch and sends no per-pull byte cap, so the count is the only bound. Paging stays capped by `SCAN_RECORD_LIMIT` (1,000) and `SCAN_BYTE_LIMIT` (8 MiB).
- **Identity checks: keep the free ones, nothing more.** Deleting and recreating a session while someone is attached is rare. That attach may fail or show stale content until the user reloads. Effort goes only to what keeps it rare and harmless:
  - Cohort: each entry's message ID must carry the pinned incarnation (`check_incarnation`), and numbers must run without gaps. Both come with the message.
  - Legacy: the stream is opened once and checked against the pinned creation time.
  - Metadata-record checks: one when the cut is captured (unchanged), plus `read_window`'s existing check before and after each page of up to 1,000 entries. `SourceReader` makes none per record and adds no closing check.
  - **What must hold:**
    - No write lands in the wrong log. Appends stay fenced exactly as today.
    - A warm actor's cached observer is replaced, never reused, once its session's identity changes. A later attach must load the new session. The existing actor tests in `session_actor/history/incarnation_tests.rs` and `nats_session_claim_tests/guard_incarnation.rs` pin this.
- **Tests:** run with `cargo nextest run`, never `cargo test`. Build bins first (`cargo build --workspace --bins`). Tests run inside the Claude sandbox.
- **Commits:**
  - Conventional Commits, on branch `dobesv/web-ui-transcripts-seem-to-load-slowly`.
  - No AI attribution trailers.
  - Never stage `docs/superpowers/`.
- **Comments and identifiers:**
  - No issue numbers in code comments; explain the why.
  - Keep MIT OR Apache-2.0 headers where files have them.
- **Before the final commit:** run the full verification pipeline in `docs/development/verification.md` and don't worsen rustqual findings (`cargo xtask quality`).

## Review Focus

1. **A warm actor whose session was deleted and recreated, then attached again.** The new incremental refresh (Task 5) must notice the identity change and load the new session from scratch. It must not advance the old plan or serve the cached transcript. (A recreate *during* one attach may fail or show stale content; reloading fixes it.)
2. **A legacy stream with deleted early records, or holes before the cut's upper bound.** Paging must still advance `scanned_through` over the holes, as today. Without that, `ReplayPlan::scan` loops forever or reports `StreamChanged`.
3. **A cut whose upper bound is below the log's current tail**, because entries are appended during the read. The reader must stop at the upper bound and not yield later entries.
4. **Edited sessions:** `SourceReader` reads a replacement whose source is an `EditEntries` record later in the log than the entries around it. It must point-read the record and then keep reading forward correctly.
5. **A client that stops reading the HTTP body mid-snapshot.** The consumer must not keep fetching unbounded data. It is dropped with the producer, and the broker consumer expires on its inactive threshold.

Each item has a test in the task that owns it. Item 1 is in Task 5, items 2, 3 and 5 are in Task 2, and item 4 is in Task 4.

---

### Task 1: Measurement harness for cohort sessions, with latency and request counts

**Files:**
- Modify: `scripts/observer-memory/measure.py`
- Modify: `docs/development/observer-memory.md` (the "Reproduce" section)
- Create: `docs/development/attach-request-results.md`

**Interfaces:**
- Produces: the CLI flags `--one-way-delay-ms FLOAT` (default 0) and `--max-api-requests INT` (default 0 = off). It also produces per-phase `api_requests`, `by_type` and `ready_ms` in `summary.json`. Task 6 reruns these.

- [ ] **Step 1: Port the cohort seeding.** The working patch is `/tmp/claude-1000/s/045128115185/scratchpad/harness/measure.py`; diff it against the checked-in script. In `Seed.prepare`:
  - Read `$KV.harnx_sessions.sessions/<key>/meta` with `STREAM.MSG.GET.KV_harnx_sessions` and `last_by_subj`.
  - Take `extensions["dev.harnx.session_log"]` (`stream`, `prefix`, `incarnation`).
  - Create the cohort stream with `subjects: ["<first three prefix tokens>.*.*.*"]`, `deny_delete: true`, `duplicate_window` 120 s.

  `Seed.append` publishes to `<prefix>.<n>` with `Nats-Msg-Id: <key>:<incarnation>:seed-<n>`. Remove the debug prints the scratch copy added.
- [ ] **Step 2: Count requests.** Tap `$JS.API.>`, replacing the single-subject positive control. In each phase, classify each captured request as follows. Write the counts as `by_type` (a dict) and the total as `api_requests`.

  | Class | Request |
  |---|---|
  | `kv_meta_get` | `MSG.GET` on `KV_harnx_sessions` |
  | `log_walk` | `MSG.GET` with `next_by_subj` on the session stream |
  | `log_point` | `MSG.GET` with `last_by_subj` |
  | `consumer_create` | `CONSUMER.CREATE.*` |
  | `consumer_next` | `CONSUMER.MSG.NEXT.*` |
  | `other` | anything else |

  Keep the existing `raw_get_requests` key equal to `log_walk + log_point`, so `compare.py` keeps working.
- [ ] **Step 3: Add the latency proxy.** Port `latency_proxy` from `/tmp/claude-1000/s/045128115185/scratchpad/spike/read_bench.py`. When `--one-way-delay-ms > 0`, start it before `build_config`, and pass the proxy's port to `build_config` as the NATS URL port. The seeding/tap driver keeps the direct broker port. Record the measured `$JS.API.INFO` round trip as `summary["proxy_rtt_ms"]`.
- [ ] **Step 4: Add the request ceiling.** With `--max-api-requests N`, fail the run (`check`) when the `attach` phase's `api_requests` exceeds N.
- [ ] **Step 5: Record the baseline.** Run it and confirm the `attach` phase prints `api_requests` with a `kv_meta_get`/`log_walk`/`log_point` split. Run idle mode at 64 and 256 turns, width 512, and at `--one-way-delay-ms 0` and `1`:

  ```bash
  python3 scripts/observer-memory/measure.py --server ~/.cargo/bin/harnx-serve --worker ~/.cargo/bin/harnx-worker --nats "$(asdf where nats-server)/bin/nats-server" --heap "$TMPDIR/heap_sample.so" --out "$TMPDIR/before-idle-t64-d1" --mode idle --turns 64 --width 512 --one-way-delay-ms 1
  ```

  Expected: about 3,589 requests at t64, matching the issue comment. Write the four rows into `docs/development/attach-request-results.md` under "Before". Columns: turns, entries, delay, proxy RTT, `api_requests`, `by_type`, `ready_ms`.
- [ ] **Step 6: Document.** In `observer-memory.md`'s "Reproduce" section, say the harness seeds cohort sessions. Add the two new flags, and link `attach-request-results.md`.
- [ ] **Step 7: Commit.** `git add scripts/observer-memory/measure.py docs/development/observer-memory.md docs/development/attach-request-results.md`, with message `test(serve): measure attach requests on cohort sessions at simulated latency`.

### Task 2: `ForwardRead` — one session's entries from an ordered pull consumer

**Files:**
- Create: `crates/harnx-runtime/src/nats_session_log/observer/forward.rs`
- Modify: `crates/harnx-runtime/src/nats_session_log/observer.rs` (`mod forward; pub use forward::{ForwardEntry, ForwardRead};`)
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort_test_support.rs`. Move the `Observer` request tap out of `legacy_request_tests.rs` into it as `pub(crate) struct ApiTap`, and update `legacy_request_tests.rs` to use it.
- Test: `crates/harnx-runtime/src/nats_session_log/forward_read_tests.rs`, registered in `nats_session_log.rs` beside the other `#[cfg(test)] mod ..._tests;` lines.

**Interfaces:**
- Produces:

  ```rust
  pub const FORWARD_BATCH_MESSAGES: i64 = 64;
  pub struct ForwardEntry { pub number: u64, pub entry: SessionLogEntry, pub payload_bytes: usize }
  impl ObserverCut {
      /// Entries numbered after `after` through `upper_sequence()`, in order.
      pub async fn read_forward(&self, after: u64) -> Result<ForwardRead>;
  }
  impl ForwardRead {
      /// The next entry, or `None` once the cut's upper bound has been passed.
      pub async fn next(&mut self) -> Result<Option<ForwardEntry>>;
      /// Highest number examined: the last yielded entry, or the upper bound
      /// once the read has passed it (legacy holes included).
      pub fn scanned_through(&self) -> u64;
  }
  impl ApiTap {
      pub async fn start(url: &str, calls: async_nats::Client) -> Self;
      /// `$JS.API.` requests `call` made, prefix stripped, in order.
      pub async fn requests_of<T>(&mut self, call: impl Future<Output = Result<T>>) -> Vec<String>;
  }
  ```

- [ ] **Step 1: Write the failing tests** in `forward_read_tests.rs`. Use `broker()`, `cohort_log` and `location_of` from `cohort_test_support`, and the fenced append helpers `fenced_tests::user`. Each test returns early when `broker()` is `None`, as the neighbouring tests do.
  - `cohort_read_yields_every_entry_in_order_past_a_neighbour`: seed 300 entries in session A and 300 interleaved in session B of the same agent (same cohort stream). Collect `read_forward(0)` on A's cut. The result must equal `log.load_events_async()` for A, numbers 1..=300.
  - `cohort_read_stops_at_the_cut`: capture a cut at 10 entries, append 5 more, read from 0. Expect exactly numbers 1..=10 and `scanned_through() == 10`.
  - `cohort_read_starts_after_the_given_number`: `read_forward(7)` on a 10-entry cut yields 8, 9, 10.
  - `cohort_read_refuses_another_incarnations_entry`: publish a raw message to A's `<prefix>.<n+1>` with a message ID of another incarnation, then capture the cut. `next()` must fail on that entry with an error downcasting to `ObserverIdentityLost`.
  - `legacy_read_skips_deleted_early_records`: create a legacy log (`SessionLogLayout::Legacy`, as `legacy_request_tests.rs::legacy_log` does) with 20 entries, delete stream sequences 1–5 and 9. `read_forward(0)` yields the other 14 in order, and `scanned_through() == 20`. (Review Focus 2.)
  - `forward_read_of_500_entries_makes_a_bounded_number_of_requests`: with `ApiTap`, draining `read_forward(0)` on a 500-entry cohort cut makes at most 20 `$JS.API` requests, and none of them is `STREAM.MSG.GET.*` with `next_by_subj`.
  - `dropping_a_forward_read_releases_its_consumer`: read 3 of 300 entries, drop the `ForwardRead`, then wait up to `READ_TIMEOUT + 35 s`. The stream's consumer count returns to 0. (Review Focus 5.)
- [ ] **Step 2: Run them and confirm they fail to compile.** Command: `cargo nextest run -p harnx-runtime forward_read_tests`. Expected: FAIL (`read_forward` not found).
- [ ] **Step 3: Implement `forward.rs`.**
  - **Location.** Resolve it from the cut's pinned `ObservedLog`, not from a metadata read:
    - `Cohort { stream, prefix, incarnation }` becomes a `CohortLocation` with `closed: false`.
    - `Legacy` opens the session stream with `jetstream.get_stream(name)` and checks its `created` against the pinned `stream_created_at` with `check_stream`. A mismatch is `ObserverIdentityLost::StreamChanged`.
  - **Start sequence:**
    - Cohort: one `find_entry` (`last_by_subj` on `<prefix>.<after+1>`) for entry `after + 1`'s stream sequence. When that entry is missing and `after + 1 <= upper`, return `lost_entries()`.
    - Legacy: `after + 1`.
  - **Consumer.** Create it with `pull::OrderedConfig`:
    - `filter_subject` is `<prefix>.*` for cohort, or the stream's subject for legacy.
    - `deliver_policy: DeliverPolicy::ByStartSequence { start_sequence }`
    - `max_batch: FORWARD_BATCH_MESSAGES`
    - `name: Some(format!("harnx-read-{uuid}"))`
    - Then call `.messages()`.
  - **`next()`:**
    - Decode with the existing `cohort_entry`/`cohort::decode`, or the legacy decoder.
    - Cohort: check `check_incarnation` and that the number is exactly `scanned_through + 1`. A gap is `lost_entries()`.
    - Stop and return `Ok(None)` once `number == upper`.
    - Legacy: use the message's `info()?.pending`. When it reaches 0 with the last sequence below `upper`, set `scanned_through = upper` and return `Ok(None)`.
    - Each `.next()` on the message stream is wrapped in `READ_TIMEOUT`.
  - **Empty start:** an empty legacy stream, or `after >= upper`, returns `Ok(None)` without creating a consumer.
  - **Cleanup:** check that the ordered consumer's inactive threshold is at most 30 s. If async-nats' default is longer, set it.
- [ ] **Step 4: Run the tests.** Command: `cargo nextest run -p harnx-runtime forward_read_tests legacy_request_tests`. Expected: all PASS.
- [ ] **Step 5: Commit.** `git add` the four files, with message `feat(runtime): read a session's log forward from one ordered consumer`.

### Task 3: Page `read_window` through `ForwardRead`

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/observer.rs` (`ObserverCut::read_window`)
- Modify: `crates/harnx-runtime/src/nats_session_log/observer/cohort_log.rs` (delete `read_cohort_window` once it's unused)
- Test: `crates/harnx-runtime/src/observer_replay/tests.rs` (or the existing replay test module beside it)

**Interfaces:**
- Consumes: `ObserverCut::read_forward`, `ForwardEntry`, `ForwardRead::scanned_through` (Task 2).
- Produces: `read_window(after) -> Result<LogWindow>`, with the same signature and contract: at most `SCAN_RECORD_LIMIT` entries or `SCAN_BYTE_LIMIT` payload bytes, `capped` set when the range continues, and `scanned_through` covering legacy holes. Its existing callers are `ObserverCursor::read_next`, `ag_ui_remote_follow/poll.rs`, `nats_session/observed/interrupt.rs` and `nats_session/interrupt/observed/session.rs`. They need no changes.

- [ ] **Step 1: Write the failing test.** `discovering_a_500_entry_cohort_session_reads_it_in_bulk`: build a 500-entry cohort log (helpers as in Task 2). Wrap `ReplayPlan::discover(cut)` in `ApiTap::requests_of` and assert:
  - at most 30 requests
  - zero `STREAM.MSG.GET.*` requests carrying `next_by_subj`
  - at most 4 metadata-record reads (`KV_harnx_sessions` gets). Paging brackets each 1,000-entry page, so 500 entries is one page.
- [ ] **Step 2: Run it and confirm it fails.** Command: `cargo nextest run -p harnx-runtime discovering_a_500_entry_cohort_session_reads_it_in_bulk`. Expected: FAIL, with about 500 walk requests.
- [ ] **Step 3: Implement.** Keep `read_window`'s bracketing: `validated_log()` before the page and `validate()` after it. Fill the page from one `read_forward(after_sequence)`. Stop on either cap or `Ok(None)`. Set `scanned_through` from `ForwardRead::scanned_through()`, and set `capped` when a cap stopped it below the upper bound. Count `payload_bytes` for the byte cap exactly as `LogWindow` does today. Keep the `harnx_observer_resources` debug line.
- [ ] **Step 4: Run it, plus every existing observer and replay test.** Command: `cargo nextest run -p harnx-runtime observer window replay interrupt cohort legacy`. Expected: all PASS, including `stale_window_tests`, `window_tests` and the `observer_replay` tests, unchanged.
- [ ] **Step 5: Run the serve tests that page.** Command: `cargo nextest run -p harnx-serve remote_follow interrupt`. Expected: PASS.
- [ ] **Step 6: Commit.** Message: `perf(runtime): page observer windows through a forward consumer`.

### Task 4: `SourceReader` reads ahead without per-record checks

**Files:**
- Modify: `crates/harnx-runtime/src/observer_replay/reader.rs`
- Modify: `crates/harnx-runtime/src/nats_session_log/observer.rs`. Add `ObserverCut::read_pinned_entry`, and make `read_entry` call it between its existing two checks (`read_entry` stays for its other callers).
- Test: `crates/harnx-runtime/src/observer_replay/tests.rs`

**Interfaces:**
- Consumes: `ObserverCut::read_forward` (Task 2).
- Produces:

  ```rust
  impl ObserverCut {
      /// One entry by number from the pinned log, with no metadata-record read.
      pub async fn read_pinned_entry(&self, sequence: u64) -> Result<SessionLogEntry>;
  }
  impl SourceReader {
      pub async fn read(&mut self, source: EntrySource) -> Result<SessionLogEntry>; // unchanged signature
  }
  ```

- [ ] **Step 1: Write the failing tests.**
  - `projecting_a_500_entry_session_reads_it_in_bulk`: discover a 500-entry cohort log, then inside `ApiTap::requests_of` read every `effective()` descriptor through one `plan.reader()`. Assert:
    - at most 20 requests
    - zero `KV_harnx_sessions` gets
    - zero per-entry `STREAM.MSG.GET.*` requests
  - `reader_reads_a_later_edit_record_and_continues_forward`: 20 entries, then an `EditEntries { from: 5, to: 6, replacements: [two messages] }` at 21. Reading every effective descriptor in order yields the replacement payloads at positions 5–6 and the raw payloads elsewhere. The result must equal `apply_log_mutation` over `load_events_async()`. (Review Focus 4.)
- [ ] **Step 2: Run them and confirm they fail.** Command: `cargo nextest run -p harnx-runtime projecting_a_500_entry reader_reads_a_later_edit`. Expected: the first FAILs on request count. The second PASSes or fails only to compile; keep it as a regression pin.
- [ ] **Step 3: Implement `read_pinned_entry`.** Cohort: `cohort::entry` plus `check_incarnation` on the pinned location. Legacy: `get_stream_no_info` on the pinned stream name, a sequence get, then the creation-time check. A missing entry is `lost_entries()`.
- [ ] **Step 4: Implement `SourceReader`.**
  - Hold an `Option<ForwardRead>` and the one-record cache.
  - On a miss for sequence `s`:
    - If a read-ahead exists and `s > its scanned_through()`, pull from it, dropping entries below `s`, until it yields `s`.
    - If `s <= scanned_through()`, or the read-ahead ended, use `read_pinned_entry(s)`. That covers jumps back to an earlier record and edit records out of order.
    - Start the read-ahead with `read_forward(s - 1)` at the first miss.
  - Before awaiting, evict the cache so a cancelled read never holds two records.
  - Remove both per-read `validate()` calls. The cut was validated when it was captured.
- [ ] **Step 5: Run the tests.** Command: `cargo nextest run -p harnx-runtime observer_replay reader` and `cargo nextest run -p harnx-serve snapshot_source local_observer ag_ui_local`. Expected: all PASS.
- [ ] **Step 6: Commit.** Message: `perf(runtime): read snapshot sources ahead without per-record checks`.

### Task 5: One scan per attach

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session/observed/recovery.rs` (`republish_observed_activation`)
- Modify: `crates/harnx-serve/src/session_actor/cancellation.rs` (`publish_pending_activation`)
- Modify: `crates/harnx-serve/src/session_actor/history.rs` (`load_observed_history`)
- Modify: `crates/harnx-serve/src/local_observer.rs` (add `advance`)
- Modify: `crates/harnx-runtime/src/observer_replay.rs`. Add `#[doc(hidden)] pub fn replay_scan_count() -> usize`, backed by a private `static SCANS: AtomicUsize` that `scan_from` increments (`Ordering::Relaxed`) once per call. It's always compiled: `harnx-runtime` has no test-support feature, and one relaxed increment per scan costs nothing. nextest runs each test in its own process, so the counter is per test.
- Test: `crates/harnx-serve/src/session_actor/tests/session_actor_nats_tests.rs`

**Interfaces:**
- Produces:

  ```rust
  impl NatsSession {
      pub async fn republish_observed_activation(&self, plan: &ReplayPlan) -> Result<bool>; // was: expected: &ObserverCut
  }
  impl LocalObserver {
      /// The same incarnation read again through a newer cut, scanning only
      /// entries after `previous`'s cut.
      pub(crate) async fn advance(previous: &LocalObserver, config: &Config, key: &SessionKey, authorized: Option<DateTime<Utc>>) -> Result<Self>;
  }
  ```

- [ ] **Step 1: Write the failing test.** `idle_attach_scans_the_log_once`, in the NATS test file. Seed a 50-entry idle session with `NatsSessionLog` appends (as `seed_leased_pending_tool_call` does, without a lease). Spawn the registry's actor and send one guarded `Subscribe` with `ag_ui::actor_calls::subscribe_current`, the same call the AG-UI route makes. Then build the local output with `ag_ui_local::build`, and drain it to `RUN_FINISHED`. Assert that `harnx_runtime::observer_replay::replay_scan_count()` rose by at most 1 for a fresh actor. For a second attach to the same warm actor, it rises by 1 at most, through `advance`'s `scan_from` over the new entries only, which is zero entries for an idle session.

  Add `warm_attach_after_recreation_shows_the_new_session` (Review Focus 1): attach once to warm the actor, purge and recreate the session with three different entries (as `incarnation_tests.rs` recreates one), and attach again. The second snapshot must contain exactly the new session's messages. Any "retired actor" or session-unavailable answer the existing incarnation tests expect is also acceptable, as long as a third attach succeeds with the new messages.
- [ ] **Step 2: Run it and confirm it fails.** Command: `cargo build --workspace --bins && cargo nextest run -p harnx-serve idle_attach_scans_the_log_once`. Expected: FAIL with 3 scans. If it shows a different number, add a temporary `log::debug!` with `std::backtrace::Backtrace::force_capture()` in `scan` to name each caller, then remove it.
- [ ] **Step 3: Make republish reuse the plan.** `republish_observed_activation(plan: &ReplayPlan)` takes `plan.activation_state()` from the given plan instead of `observer_plan()`. It keeps `observer_admission` set from `plan.cut().durable_observer()` for its fenced append. `publish_pending_activation` passes `&observer.replay`.
- [ ] **Step 4: Refresh warm actors by advancing.** When `self.observer` is `Some` and `same_incarnation` admits the new cut, `load_observed_history` uses `LocalObserver::advance`:
  - capture a new cut with `load::LocalRead::capture`
  - clone the previous `ReplayPlan` and call `plan.advance(cut)`
  - `LocalObserver::from_replay`

  Fall back to `load_authorized` when there is no previous observer, the identity check fails, or `advance` fails. Never keep the old observer after a failed advance.
- [ ] **Step 5: Find and remove any remaining scan.** If the test still shows a scan after the first, it comes from the third call site the issue measured. Make that site use `subscription.observer` instead of loading again.
- [ ] **Step 6: Run the tests.** Command: `cargo nextest run -p harnx-serve session_actor ag_ui_local identity_lost local_reconnect incarnation guard_incarnation` and `cargo nextest run -p harnx-runtime observed recovery`. Expected: all PASS.
- [ ] **Step 7: Commit.** Message: `perf(serve): scan a session's log once per attach`.

### Task 6: Results, docs and changeset

**Files:**
- Modify: `docs/development/attach-request-results.md` (the "After" rows)
- Modify: `docs/development/observer-memory.md` ("Ownership and limits": metadata checks now bracket pages, not records, and memory adds the consumer buffer of up to 96 messages)
- Modify: `crates/harnx-runtime/src/nats_session_log/observer.rs` (the module doc's "Every bounded read is staged between..." sentence)
- Modify: `docs/development/nats.md` (it says a session log's consumers open only through `follow_after`; add the bounded `read_forward` consumer as the second sanctioned path)
- Create: `.changeset/forward-log-reads.md`

- [ ] **Step 1: Rerun the four harness cells from Task 1 with the new binaries.** Build with `cargo build --release -p harnx-serve -p harnx-worker` and point `--server`/`--worker` at `target/release`. Use `--max-api-requests 40` on the t256 cell. Expected:
  - t64/t256 `api_requests` in the tens
  - `kv_meta_get` ≤ 10
  - `log_walk` + `log_point` ≤ 5
  - `ready_ms` at 1 ms one-way delay under 300 ms for t256 (1,283 entries)

  Write the "After" rows.
- [ ] **Step 2: Update the docs.**
  - `observer-memory.md`: per-entry checks are now in-stream (cohort incarnation and numbering; legacy stream identity). Metadata checks run at cut capture and around each page of up to 1,000 entries, not around each record. A session deleted and recreated during one attach may fail that attach or show stale content until reload. Appends stay fenced, and warm actors reload on an identity change. The working set adds up to 96 undelivered consumer messages (no byte cap).
  - The module doc in `observer.rs`: say the same in one sentence.
- [ ] **Step 3: Write the changeset.**

  ```markdown
  ---
  harnx: patch
  ---
  Load session transcripts in the Web UI much faster on remote NATS clusters: harnx-serve now reads a session's log with one bulk read per pass instead of one request per entry, and no longer rechecks session metadata around every entry.
  ```

- [ ] **Step 4: Run the full verification pipeline.** Use `docs/development/verification.md`: build, `cargo fmt --check`, Clippy with `-D warnings`, `cargo xtask test`, a stress run of only the new NATS tests (`cargo nextest run --workspace -E 'test(/forward_read_tests::/) | test(/::idle_attach_scans_the_log_once$/) | test(/::warm_attach_after_recreation_shows_the_new_session$/) | test(/reads_in_bulk|reads_on_in_bulk|skips_a_deleted_range_in_bulk|makes_one_request/)' --stress-count=20`; confirm the selection is non-empty), `cargo xtask quality`, and the changeset check. Expected: all clean, with no new rustqual findings.
- [ ] **Step 5: Commit.** `git add` the four files, with message `docs(serve): record forward-read attach measurements`.

## Decisions and learnings

Written from the conversation (including its summary of earlier context), the
execution ledger, the task and review reports, the branch's commits, and the
issue.

### Decisions

- **Ship two PRs: forward reads everywhere first, the compaction index second.** Alternatives: one PR, or backward scanning from the tail. The developer decided; forward reads were the simpler, much faster change, and the index can then let the snapshot start at the last compaction.
- **Relax identity checks: a session deleted and recreated mid-attach may fail that attach or show stale data until a reload.** The developer decided. The reason given: it is a niche case. Two things must still hold: the session log is never corrupted (appends stay fenced), and no invalid state is cached that would stop a later load.
- **Accept about 0.5 s for a 1,283-entry session at about 2.3 ms RTT (33 s before) and about 0.64 s for 2,000 entries (52 s before), not the 300 ms in the spec.** The agent had added the target; the developer said it wasn't theirs and that shipping a good improvement mattered more, with another optimization round only if staging still feels slow.
- **Add Task 7, which removed the remaining per-entry reads, after Task 6's measurement showed about 0.4 point reads per entry.** The agent decided. Snapshot passes skip turn ends, and the read-ahead's gap rule turned each skipped entry into a point read. Remote-follow `prepare` also rescanned the whole log.
- **Replace async-nats' ordered pull consumer with a plain ephemeral pull consumer driven by the code itself: 64 messages and 1 MiB per pull, and the next pull sent only after the last batch is handed out.** Alternative: keep the ordered consumer with a count-only bound, which the agent had first accepted. It was reversed after the final review: async-nats sends ordered pulls with no byte cap, so one read could hold a whole 13.5 MiB session at 256 KiB entry widths.
- **A lost consumer fails the read instead of being recreated. The inactivity threshold is 5 minutes, so a pass held up by a slow client keeps its consumer.** The agent decided under the identity relaxation; an independent review moved the threshold up from 30 s.
- **Warm and remote attaches advance an existing plan and reseed its generated IDs, falling back to a full scan.** The agent first kept the old seed and then reversed that. The Web UI merges `MESSAGES_SNAPSHOT` by ID, so an advanced plan must name the same rows as a cold load.
- **Cuts carry `retained_entries`. An advance that would name a record deleted from a legacy stream fails with `RetainedEntriesChanged` and falls back to a scan.** The agent decided after an independent review. Otherwise a warm actor's cached plan failed on every reload, which breaks the "nothing invalid cached" rule.
- **Activation and cancellation recovery decide from a fresh cut captured under the pinned observer again, with appends fenced byte-for-byte as on `main`.** An independent review found that the branch had moved recovery onto the attach's cut. The agent restored the original freshness and fencing.
- **Cohort windows of 3 entries or fewer are read by number; larger windows and legacy windows use the forward reader.** The agent decided. Live-follow polls would otherwise create and delete a consumer for every one or two new entries.
- **Keep 64 messages per batch.** Alternative: 256, which cut 2,000 entries to 456 ms but slowed wide sessions, because the read-through gap threshold shares the constant. The agent decided. Separating the two settings is a follow-up.
- **Deferred:** PR 2 (compaction index, start-at-compaction), Web UI client fixes, forward reads for the worker and CLI, live edit detection, and further latency work. The developer chose not to file issues for the tests that flaked under heavy machine load.

### Learnings

- A byte-capped JetStream pull (NATS 2.15.3) never delivers a message larger than its `max_bytes`; it answers `409 Message Size Exceeds MaxBytes`. async-nats' pull stream builder swallows that status and re-pulls forever. A one-message pull with no byte cap delivers it through the same consumer.
- `409 Batch Completed` can arrive after a pull that got everything it asked for, so each pull needs its own reply subject to tell a late status from the current pull's.
- The broker can handle a consumer delete before the create it followed, so a delete for a create that was never answered needs retrying. Forget the delete handle only when the broker refused the create.
- The harness's 512-byte entries could never test the "no worse than #3251 at equal fixture sizes" memory criterion. The wide-entry cells (64 and 256 KiB) were needed, and they exposed the unbounded buffer.
- Turn ends carrying usage add a whole-log context-token pass, after the first snapshot is sent. A harness that seeds turn ends without usage never measures it.
- A per-task test that calls `ag_ui_local::build` directly never reaches the remote-follow route that every non-local cluster uses. The second scan there showed up only in the end-to-end harness.
- nextest's `test(=name)` needs the full module path, so a bare name matches nothing. Use anchored regexes such as `test(/::name$/)` for stress runs.
