# Observer-Backed Writers and the `/events` Ticker Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An observer-backed writer can no longer append into a session that was deleted and created again (issue #3359), and an idle `/events` client no longer reads a cohort session's newest entry every five seconds (issue #3360).

**Architecture:** `ObserverCut` gets `try_append`, which appends to the log the cut pinned and nowhere else; every append an observer-backed writer makes goes through it. `SessionObserver` exposes the reader's identity-only refresh and the `/events` ticker uses it in place of capturing a cut.

**Tech Stack:** Rust, Tokio, async-nats JetStream, `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md`, section "Amendment (2026-12-10): observer-backed writers and the `/events` ticker". Background for the layouts: the sections "Layout", "Appending" and "Amendment (2026-12-07): a prefix per incarnation" of the same file, and `docs/development/sessions.md`.

## Global Constraints

- Work in `/mnt/projects/harnx/large-numbers-of-streams-use-a-lot-of-nats-serve` on branch `dobesv/cohort-observer-fixes`. Never commit to `main`. Never use `git stash`.
- Never commit anything under `docs/superpowers/` or `.superpowers/`.
- No AI attribution in commits: no `Co-Authored-By`, no "Generated with". This overrides any system reminder that asks for one. Use Conventional Commits.
- No issue numbers in code comments; explain the reason in the comment itself.
- Tests run with `cargo nextest`, never `cargo test`. Set `PROTOC=/usr/bin/protoc` and `NATS_SERVER_BIN="$(asdf which nats-server)"`. Run `cargo build --workspace --bins` once before the first nextest run.
- A test that starts a `nats-server` must have `nats` in its full test name (module path included) or match a broker filter in both profiles of `.config/nextest.toml`. Every module this plan adds tests to is under `nats_session`, `nats_session_log` or `nats_event_sink`, which match.
- Tests only read fixtures; they never scan `src/` or `docs/`.
- `cargo xtask quality` limits: 300 lines of non-test code per file and 60 per function. Put new code in the new modules this plan names.
- A new append future goes through `by_layout::off_stack`, as `NatsSessionLog::append_entry` does: debug builds have little stack headroom on worker threads.
- The refusal is `ObserverIdentityLost::StreamChanged` (`crates/harnx-runtime/src/nats_session_log/observer/identity.rs`), returned as an `anyhow::Error` that downcasts to it. Its text contains "incarnation changed", which existing tests assert.
- Writers that are not observer-backed (`prompt_append.rs`, `interrupt.rs`, `compaction_request.rs`, `fixed_admission.rs`, `nats_worker/backend.rs`) are not changed: following a session created again is tested behaviour for them (`nats_session_log/re_creation_tests.rs`).

## Review Focus

- A lost publish ack: the retry of a pinned append with the same message ID and expected tail answers the entry already stored, not a conflict and not a refusal.
- A cut captured before a legacy session's stream existed, when another writer creates the stream and appends first: the pinned append answers a tail conflict, not an identity loss.
- A pinned cohort append whose handle holds the tail position from an earlier append (`HeldTail`), after the session is created again: refused, with nothing written to the new prefix.
- A surface action from a session with no observer (`read.cut` is `None`, the TUI and CLI case): appends exactly as before.
- A cohort session closed and not created again: the pinned append is refused and no entry is stored under the purged prefix when the expected tail is above zero.

---

### Task 1: `ObserverCut::try_append`

**Files:**
- Create: `crates/harnx-runtime/src/nats_session_log/observer/pinned_append.rs`
- Create: `crates/harnx-runtime/src/nats_session_log/observer/pinned_append_tests.rs`
- Modify: `crates/harnx-runtime/src/nats_session_log/observer.rs` (declare the two modules; extend the module doc)
- Modify only if a helper must be shared: `crates/harnx-runtime/src/nats_session_log.rs`, `crates/harnx-runtime/src/nats_session_log/cohort_test_support.rs`

**Interfaces:**
- Consumes (all visible from a descendant module of `nats_session_log`): `NatsSessionLog::cohort_writer`, `find_stream`, `ensure_stream`, `publish_legacy`, `storage_key`; `cohort::append(&Writer, &CohortLocation, Bytes, Option<u64>, &str) -> Result<Appended>`; `Appended::{Entry, Conflict, Moved}`; `location::{resolve, Freshness, LogLocation}`; `by_layout::off_stack`; `is_sequence_conflict`; `serialize_entry`; `ObservedLog::{Legacy { stream_created_at }, Cohort { stream, prefix, incarnation }}`; `ObserverIdentityLost::StreamChanged`.
- Produces:

```rust
impl ObserverCut {
    /// Append `entry` to the log this cut pinned, and nowhere else.
    /// `expected_tail`: `Some(n)` appends only while the log holds exactly
    /// `n` entries; `None` appends after whatever the tail is.
    /// `Ok(Some(number))`: stored as entry `number`. `Ok(None)`: the tail is
    /// not `expected_tail` (never for `None`). `Err` downcasting to
    /// `ObserverIdentityLost::StreamChanged`: the pinned log is no longer
    /// the session's.
    pub(crate) async fn try_append(
        &self,
        log: &NatsSessionLog,
        entry: &SessionLogEntry,
        expected_tail: Option<u64>,
        message_id: &str,
    ) -> Result<Option<u64>>;
}
```

Rules the body follows, by what `self.identity().log` holds:

- `Some(ObservedLog::Cohort { .. })`: build the open `CohortLocation` the pin names and call `cohort::append` on it with `log.cohort_writer()`. `Appended::Entry(n)` is `Ok(Some(n))`, `Appended::Conflict` is `Ok(None)`, `Appended::Moved(_)` is `StreamChanged`. The location cache and `append_target` are not used.
- `Some(ObservedLog::Legacy { stream_created_at })`: `log.find_stream()`. No stream, or a stream whose `cached_info().created` differs from the pin, is `StreamChanged`; the stream is never created. Otherwise `log.publish_legacy`, with a sequence conflict as `Ok(None)`.
- `None` (the cut saw no stream): if `log.find_stream()` finds the stream, publish to it. Otherwise read the record fresh (`resolve(.., Freshness::Fresh)`): a cohort answer is `StreamChanged`; a legacy answer goes on to `log.ensure_stream()` and the publish.
- First, `ensure!` that `log.storage_key()` is the cut's `identity().storage_key`.

- [ ] **Step 1: Write the failing tests** in `pinned_append_tests.rs`, each against a real broker (`cohort_test_support::broker()`), using `cohort_test_support` (`session_with_entries`, `re_create_at`, `another_incarnation`, `store_entries`, `location_in`, `purge`, `put_record`) and `location::forget` for a cold cache. Build a cut with `DurableObserver::new(log, store, metadata.created_at).capture_cut()`.

Cohort, each asserting with a raw stream read that the new prefix holds exactly what the test stored there:

```rust
// For each cache state in [Cold, NamesOld, NamesNew] and each tail in [0, 2]:
// capture a cut over `tail` entries, delete and re-create the session at a new
// incarnation holding `tail` entries of its own, set the cache state, then
// cut.try_append(&log, &entry, Some(tail), "m1") must be Err downcasting to
// ObserverIdentityLost::StreamChanged, and the new prefix still holds `tail` entries.
async fn nats_pinned_append_refuses_a_session_created_again()
// Same with expected_tail None (unfenced), tail 2.
async fn nats_unfenced_pinned_append_refuses_a_session_created_again()
// A handle that appended entry 3 itself (so it holds the tail position), then
// the session is created again with 3 entries: try_append(.., Some(3), ..) is refused.
async fn nats_pinned_append_with_a_held_tail_refuses_a_session_created_again()
// Closed and purged, not created again, tail 2: refused, and the old prefix stays empty.
async fn nats_pinned_append_refuses_a_closed_session()
// Happy path: Some(2) on a log of 2 answers Ok(Some(3)); entry 3 is under the pinned prefix.
async fn nats_pinned_append_stores_the_next_entry()
// Another writer appended entry 3 first: Some(2) answers Ok(None).
async fn nats_pinned_append_answers_a_tail_conflict()
// The same call twice (a retry after a lost ack) answers Ok(Some(3)) both times, one entry stored.
async fn nats_pinned_append_retry_answers_the_stored_entry()
```

Set the cache states this way: `Cold` is `location::forget(key)`; `NamesOld` is a read through the handle before the re-creation; `NamesNew` is `resolve(js, key, Freshness::Fresh)` after it.

Legacy (a record with no cohort location, stream `SESSION_<hash>` from `stream_name_for_session`):

```rust
// Cut pinned the stream; the stream is deleted and created again empty,
// then filled to the same count: Some(n) is refused, the new stream unchanged.
async fn nats_legacy_pinned_append_refuses_a_stream_created_again()
// Cut pinned the stream; the stream is deleted: refused, and no stream exists afterwards
// even though the handle was made with new_with_replicas.
async fn nats_legacy_pinned_append_never_creates_a_missing_pinned_stream()
// Cut saw no stream, record is legacy, handle may create: Some(0) answers Ok(Some(1)).
async fn nats_legacy_unpinned_cut_creates_the_first_stream()
// Cut saw no stream; another writer creates it and appends entry 1: Some(0) answers Ok(None).
async fn nats_legacy_unpinned_cut_answers_a_tail_conflict()
// Cut saw no stream; the session is deleted and created again as cohort: refused,
// no SESSION_ stream created, the cohort prefix empty.
async fn nats_legacy_unpinned_cut_refuses_a_session_created_again_as_cohort()
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo nextest run -p harnx-runtime -E 'test(/pinned_append_tests/)'`
Expected: compile error, `try_append` not found.

- [ ] **Step 3: Implement `ObserverCut::try_append`** in `pinned_append.rs` by the rules above. Keep each function under 60 lines: one function per pin kind.

- [ ] **Step 4: Run the tests**

Run: `cargo nextest run -p harnx-runtime -E 'test(/pinned_append_tests/) | test(/nats_session_log::/)'`
Expected: all pass.

- [ ] **Step 5: Extend the module doc of `observer.rs`** with two or three sentences: a writer that decides from a cut appends through `ObserverCut::try_append`, because `NatsSessionLog`'s own appends go wherever the record now points.

- [ ] **Step 6: Lint and commit**

Run: `cargo fmt --all` and `cargo clippy -p harnx-runtime --all-targets -- -D warnings`

```bash
git add crates/harnx-runtime/src/nats_session_log
git commit -m "feat(runtime): append through an observer cut's pinned log"
```

---

### Task 2: Observer-backed writers append through the cut

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session/observed/append.rs` (line 129)
- Modify: `crates/harnx-runtime/src/nats_session/interrupt/observed.rs` (line 53)
- Modify: `crates/harnx-runtime/src/nats_session/interrupt/observed/session.rs` (line 57)
- Modify: `crates/harnx-runtime/src/nats_session/compaction_request/observed.rs` (line 58)
- Modify: `crates/harnx-runtime/src/nats_session/surface_action.rs` (lines 284-308)
- Modify: `crates/harnx-runtime/src/nats_session/observed/recovery.rs` (lines 80-92)
- Modify: `crates/harnx-runtime/src/nats_session/cohort_layout_support.rs` (a re-creation injection for `TailGate`)
- Test: `crates/harnx-runtime/src/nats_session/compaction_request/observed/tests/cohort.rs`, and the existing observed-writer tests
- Create: `.changeset/observed-writes-stay-in-their-session.md`

**Interfaces:**
- Consumes: `ObserverCut::try_append(&self, log: &NatsSessionLog, entry: &SessionLogEntry, expected_tail: Option<u64>, message_id: &str) -> Result<Option<u64>>` from Task 1.
- Produces: nothing later tasks use.

- [ ] **Step 1: Write the failing writer-level test** in `compaction_request/observed/tests/cohort.rs`:

```rust
/// The session is deleted and created again, with as many entries as the
/// old one had, after the writer's last validation and before its publish.
async fn cohort_observed_compaction_refuses_a_session_created_again_mid_append()
```

Arrange it with `TailGate` (`cohort_layout_support.rs`), which fires an injection once a read has returned the watched tail entry: that read is the append's own tail lookup, which comes after `plan.cut().validate()`. Extend the gate's `Injection` so one can re-create the session at a new incarnation and store `tail` entries there (`re_create` plus `store_entries`), instead of appending. Assert `assert_incarnation_refused(result)`, that the new prefix holds exactly the `tail` entries the injection stored, and `announcements.assert_quiet`.

- [ ] **Step 2: Run it and see it fail**

Run: `cargo nextest run -p harnx-runtime -E 'test(/cohort_observed_compaction_refuses_a_session_created_again_mid_append/)'`
Expected: FAIL, the compaction request is stored as an entry of the new incarnation.

- [ ] **Step 3: Switch the writers.** In each, the cut already in hand makes the append; the fence value and message ID stay what they are today:

| Writer | Call today | Becomes |
| --- | --- | --- |
| `observed/append.rs` | `log.try_append_fenced(entry, tail, message_id)` | `plan.cut().try_append(log, entry, Some(tail), message_id)` |
| `interrupt/observed.rs` | `log.try_append_fenced(&entry, tail, &request.cancellation_id)` | `plan.cut().try_append(&log, &entry, Some(tail), &request.cancellation_id)` |
| `interrupt/observed/session.rs` | `log.try_append_fenced(&entry, tail, &request.cancellation_id)` | `cut.try_append(&log, &entry, Some(tail), &request.cancellation_id)` |
| `compaction_request/observed.rs` | `log.try_append_fenced(&entry, plan.cut().upper_sequence(), &request.compaction_id)` | `plan.cut().try_append(&log, &entry, Some(plan.cut().upper_sequence()), &request.compaction_id)` |
| `surface_action.rs`, when `read.cut` is `Some(cut)` | `log.append_fenced(&entry, expected_tail, &id)` | `cut.try_append(&log, &entry, Some(expected_tail), &id)`: `Some(_)` is the `Appended` arm, `None` the `Conflict` arm |
| `surface_action.rs`, when `read.cut` is `None` | `log.append_fenced(..)` | unchanged |
| `observed/recovery.rs` compaction request | `log.append_event_with_message_id_async(&entry, id)` | `expected.try_append(&log, &entry, None, id)`, failing if it answers `None` |

In `observed/recovery.rs`, also follow `append_user_content_unchecked` to its log append and confirm it reaches `append_observer_prompt` (it sets `observer_admission` from `expected`); if it reaches an unpinned append instead, route it through the cut the same way and say so in the report.

- [ ] **Step 4: Validate after the append in the two interrupt writers.** Call the cut's `validate().await?` after a successful `try_append` and before `announce`, as `compaction_request/observed.rs` does.

- [ ] **Step 5: Run the writer tests**

Run: `cargo nextest run -p harnx-runtime -E 'test(/nats_session::/)'`
Expected: all pass, including the new test.

- [ ] **Step 6: Add the changeset** `.changeset/observed-writes-stay-in-their-session.md`:

```markdown
---
harnx: patch
---

Fix a prompt, interrupt, compaction request or surface action sent through `harnx serve` being written to a session that was deleted and created again under the same ID in the instant before the write. The write is now refused with "Observer stream disappeared or incarnation changed".
```

- [ ] **Step 7: Lint and commit**

Run: `cargo fmt --all`, `cargo clippy -p harnx-runtime --all-targets -- -D warnings`, `python3 scripts/check_changesets.py`

```bash
git add crates/harnx-runtime/src/nats_session .changeset/observed-writes-stay-in-their-session.md
git commit -m "fix(runtime): keep observer-backed writes in the session their cut pinned"
```

---

### Task 3: The `/events` ticker refreshes identity only

**Files:**
- Modify: `crates/harnx-runtime/src/nats_event_sink/observer.rs`
- Modify: `crates/harnx-serve/src/session_routes/observer.rs` (the `ticker.tick()` arm)
- Create: `crates/harnx-runtime/src/nats_event_sink/observer_tests.rs` (declared from `nats_event_sink.rs` like `isolation_tests`)
- Modify: `docs/development/observer-memory.md`, `docs/development/sessions.md`

**Interfaces:**
- Consumes: `DurableObserver::refresh_identity(&mut self) -> Result<()>`.
- Produces:

```rust
impl SessionObserver {
    /// Recheck the session's identity, adopting a log first seen absent,
    /// without reading any entry and without changing the initial cut.
    pub async fn refresh_identity(&mut self) -> Result<()>;
}
```

- [ ] **Step 1: Write the failing tests** in `observer_tests.rs`. Count tail reads with a second connection subscribed to `$JS.API.STREAM.MSG.GET.>`, counting only subjects whose stream token starts with `SESSIONS_` (a record read is the same request on a `KV_` stream). Flush that subscription before acting, and read the count after a `flush` round trip on the observing connection.

```rust
/// After attach: three refresh_identity() calls on a cohort session with
/// entries count zero SESSIONS_ MSG.GETs; one capture_cut() then counts at
/// least one, which shows the counter sees them.
async fn nats_cohort_identity_refresh_reads_no_tail()
/// An advisory published for the session and taken with next() counts zero.
async fn nats_cohort_advisory_intake_reads_no_tail()
/// The session is deleted and created again: refresh_identity() fails with
/// an error downcasting to ObserverIdentityLost.
async fn nats_identity_refresh_refuses_a_session_created_again()
/// A legacy session whose stream is created after attach: refresh_identity()
/// succeeds, then the stream is deleted and created again and it fails.
async fn nats_legacy_identity_refresh_adopts_then_pins_the_stream()
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo nextest run -p harnx-runtime -E 'test(/nats_event_sink::observer_tests/)'`
Expected: compile error, `refresh_identity` not found on `SessionObserver`.

- [ ] **Step 3: Add `SessionObserver::refresh_identity`**, delegating to `self.reader.refresh_identity()`.

- [ ] **Step 4: Use it on the ticker.** In `crates/harnx-serve/src/session_routes/observer.rs`, the `ticker.tick()` arm calls `observer.refresh_identity()` in place of `observer.capture_cut()`. Add a comment there: the tick only needs to notice a session that is gone or was created again, and a cut would read a cohort session's newest entry on every tick of every idle client.

- [ ] **Step 5: Run the tests**

Run: `cargo nextest run -p harnx-runtime -E 'test(/nats_event_sink::/)'` and `cargo nextest run -p harnx-serve -E 'test(/events/) | test(/observer/)'`
Expected: all pass.

- [ ] **Step 6: Correct the docs.**
  - `docs/development/observer-memory.md`: the opening paragraph says `/events` subscriptions read metadata and advisories without fetching transcript payloads. Make it exact: attaching to a cohort session reads its newest entry once, to bound the cut; identity checks on the ticker and on advisory intake read only the record. Update the sentence near line 68 the same way.
  - `docs/development/sessions.md`: where observers are described, add that a writer deciding from an observer cut appends with `ObserverCut::try_append`, which writes only to the log the cut pinned, and why `NatsSessionLog`'s own appends are wrong for it.

- [ ] **Step 7: Lint and commit**

Run: `cargo fmt --all`, `cargo clippy -p harnx-runtime -p harnx-serve --all-targets -- -D warnings`

```bash
git add crates/harnx-runtime/src/nats_event_sink.rs crates/harnx-runtime/src/nats_event_sink crates/harnx-serve/src/session_routes/observer.rs docs/development
git commit -m "fix(serve): check identity on the events ticker without reading the log tail"
```

---

## Decisions and learnings

Written from the session that designed and ran this work: the conversation, the design review, the subagent reports and task reviews, the whole-branch review, two independent reviews, and the branch's commits.

### Decisions

- **Both issues are fixed in one pull request, ahead of the creation-switch one.** The developer decided, after asking whether issues #3359 and #3360 had to be fixed before cohort creation is turned on in production. The design reviewer preferred two pull requests because the fixes share no files; the developer chose one.
- **The append is made at the log the cut pinned, not by refusing `Moved`.** The issue suggested refusing `Moved`. The agent found, and a design review on a more capable model confirmed, that the append's first lookup can itself name the session created again, in a process whose location cache is cold or already names the new location, with no `Moved` involved. The developer approved the revised design.
- **Admission recovery's compaction request is included.** It was not in the issue; the design review found it, and it was unfenced, so it followed a session created again at any entry count.
- **The identity check after the append lives in `try_append`, for every writer.** The approved design had only the two interrupt writers re-check. Three reviews of the built branch found that the prompt append, the surface action and recovery could report an entry as committed that landed in a log already closed, and that a per-writer check failing on a broker blip left a stored cancel unannounced. The agent moved the check into `try_append`: an identity loss is a refusal, any other failure of the check is logged and the entry stands. The compaction writer's older check after the append was removed with the others. Cost: one record read per append made through `harnx serve`.
- **A cut that saw no legacy stream checks the record's identity, not just its layout.** The plan read the record's layout only. Two independent reviews showed that this created a stream for a deleted session and wrote into a session created again as legacy. The agent fixed it; one fresh layout lookup was kept before creating the stream, because a process whose cache still names an old cohort location otherwise retries for fifteen seconds and fails.
- **Preparing a legacy stream is retried as the unpinned append retried it.** The plan made one attempt. Three reviews pointed out that legacy is the production layout and the old path rode out a brief broker outage. No test simulates the outage.
- **`try_append_fenced` became private,** so a prompt, compaction or interrupt writer switched back to it does not compile. The surface action and recovery writers have no such guard and no mid-append test of their own; the agent left it there.
- **No changeset for the ticker change.** It lowers broker load for cohort sessions, which nothing outside tests creates. The agent decided.
- **Not closed, by decision:** a legacy session created again as legacy between the stream check and the publish still receives the entry (the writer then reports a refusal); writers that are not observer-backed keep following a session created again, which is tested behaviour; admission writes to the metadata bucket are keyed by storage key only and were not examined.

### Learnings

- A fix that names the symptom's last step (`Moved`) can miss the same outcome reached earlier: here the lookup before the append. Tests of the refusal had to run with the location cache cold, naming the old location and naming the new one to tell the two fixes apart.
- A check made after a durable write must not be allowed to fail the operation for reasons unrelated to what it checks, or the write's follow-up (an announce, a wake-up) is lost while the write stays.
- `resolve` answers "legacy" for a session with no record, so it cannot be used to decide that a session still exists.
- A record read is the same broker request as a log tail read (`STREAM.MSG.GET`), on a `KV_` stream; a test that counts tail reads has to filter by stream name.
- The repository's affected-test selector treats a docs-only commit as the whole workspace, so even a wording fix runs the full suite.
