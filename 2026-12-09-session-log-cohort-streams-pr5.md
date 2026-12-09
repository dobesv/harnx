# Cohort Streams PR 5: Sweeping Cohort Streams Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The hourly session GC, `harnx list orphan-streams` and `harnx delete orphan-streams` find and remove session log entries in cohort streams that no session record names, and remove cohort streams that are old and empty.

**Architecture:** A cohort stream's non-empty prefixes are listed with one leader `STREAM.INFO` subjects filter on entry 1 (`slog.<date>.<label>.*.*.1`), since every non-empty prefix holds entry 1. Each prefix is classified against the session record of its storage key, read from the stream leader. An orphan prefix is purged once its newest entry is older than the retention window; a key with no record at all also gets the session cascade, as a legacy orphan stream does. A `SESSIONS_` stream is deleted when its date is at least two days old, it holds no messages and no record names it.

**Tech Stack:** Rust, Tokio, async-nats JetStream, `anyhow`, `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md` ("Deleting" → **Deleting a stream**, "GC, stats and CLI" → **Orphans**, and decision 5 of the 2026-12-07 amendment). Issue #3250.

**Scope:** This is the first of two pull requests for the design's "GC, stats and CLI" section. Stats (`harnx info session-stats`, `SessionStreamSummary`, `SessionStreamTotals`), the manual cleanup preview for cohort sessions and the NATS permission sample are the next pull request, started from main after this one merges. Nothing here turns cohort creation on.

## Global Constraints

- Branch `dobesv/cohort-sweep`, from main `f9d997127`. Local checkpoint commits, Conventional Commits, no AI attribution lines of any kind. Never `git add` the untracked dotfiles at the repository root or anything under `docs/superpowers/` or `.superpowers/`.
- Layout, verbatim: stream `SESSIONS_<yyyymmdd>_<label>`; prefix `slog.<yyyymmdd>.<label>.<storage key>.<incarnation>`; entry `n` at `<prefix>.<n>`; stream subjects `slog.<yyyymmdd>.<label>.*.*.*`; incarnation is 32 lowercase hex digits; storage key is one token of `[A-Za-z0-9_-]`; label is `[a-z0-9_-]+`; date is 8 digits.
- "Deleting a stream" rule, verbatim from the spec: the GC deletes a `SESSIONS_` stream when its date is at least two days old, it holds no messages, and no metadata record references it.
- "Orphans" rule, verbatim from the spec: an orphan is a prefix with entries whose storage key has no metadata, or whose metadata names a different prefix; apply the existing guards (leases, unresolved A2A tasks, retention age from the tail entry's timestamp). The legacy `SESSION_` sweep stays.
- Every record read that decides a purge or a delete goes to the stream leader (`SessionMetadataStore::leader_entry`). A subject listing page that names no leader is refused, never taken as "no prefixes" (see `docs/nats/recovery.md`, "Read a record that was just written").
- A legacy session, a cluster with no `SESSIONS_` stream, and the legacy orphan pass make the same requests and print the same output as today. Existing tests in `crates/harnx-runtime/tests/it/session_stream_gc.rs` and `crates/harnx/src/orphan_streams_cmd.rs` pass unchanged.
- Nothing is deleted that cannot be named from a parsed, validated stream name and prefix. A `SESSIONS_` stream or subject that does not parse is reported and never touched.
- `anyhow::Result`; `cargo nextest`, never `cargo test`; `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)"`; `cargo build --workspace --bins` before nextest. Tests read only fixtures they create. No pause hooks in production code. No issue numbers in code comments. No changeset: nothing outside tests creates cohort sessions, and output for a cluster without cohort streams is unchanged.
- Quality gate: `cargo xtask quality --base f9d997127bc07881dc292e25b93488fd2df9a1d9` must end "0 added or made worse".
- The session log's futures are stack-sensitive in debug builds: new async code that calls into `nats_session_log` from the GC goes through the existing `off_stack` helper where its neighbours do (`cohort/purge.rs` is the model).

## Review Focus

1. **A closed location a live record still names is not an orphan.** An interrupted deletion leaves the record closed over its entries; the sweep must leave both for `harnx delete session` or the retention GC. (Task 2 test.)
2. **A session created again keeps its new entries.** The old incarnation's prefix is purged; the new incarnation's prefix, in the same stream under the same storage key, is untouched. (Task 3 test.)
3. **A stream with a leaderless or failed subject listing is skipped, not swept and not deleted.** A listing error must never read as "no prefixes" or "all orphans". (Task 1 test for the refusal; Task 4 test that an error skips removal.)
4. **A record written between the listing and the purge wins.** The guarded purge re-reads the record from the leader immediately before purging. (Task 3 test.)
5. **An empty stream that a record names, or that is younger than two days, stays.** (Task 4 tests.)

---

### Task 1: Name parsing and listing a stream's prefixes

**Files:**
- Modify: `crates/harnx-runtime/src/session_log_layout.rs`
- Modify: `crates/harnx-nats-common/src/leader_reads.rs`
- Modify: `crates/harnx-runtime/src/interaction_checkpoint/listing.rs` (use the shared listing)
- Create: `crates/harnx-runtime/src/nats_session_log/cohort/prefixes.rs`; register in `cohort.rs`, re-export from `nats_session_log.rs` next to `purge_cohort_log`
- Test: unit tests in `session_log_layout.rs`; `crates/harnx-runtime/src/nats_session_log/cohort/prefixes_tests.rs` (broker tests, using `cohort_test_support`)

**Interfaces:**
- Produces, in `session_log_layout.rs`:
  - `pub struct CohortStream { pub name: String, pub date: chrono::NaiveDate, pub label: String }`
  - `impl CohortStream { pub fn parse(name: &str) -> Option<Self>; pub fn first_entries_filter(&self) -> String /* slog.<date>.<label>.*.*.1 */; pub fn location_of(&self, subject: &str) -> Option<CohortLocation> }`. `location_of` accepts only a subject `slog.<date>.<label>.<key>.<incarnation>.<n>` of this stream's cohort whose key and incarnation have the shapes in Global Constraints, and returns the open location (`closed: false`) for that prefix. The existing private `cohort()` name check must share its parsing with `parse` rather than duplicate it.
  - `impl CohortLocation { pub fn storage_key(&self) -> Option<&str> }`: the token before the incarnation.
- Produces, in `harnx_nats_common::leader_reads`:
  - `pub async fn subjects(js: &jetstream::Context, stream: &str, filter: &str) -> Result<BTreeMap<String, u64>>`: every subject of `stream` matching `filter` with its message count, paged through `STREAM.INFO` with `subjects_filter` and `offset`, failing with an error that says the stream has no leader when a page's `cluster` names none (the rule `interaction_checkpoint/listing.rs` applies today). `CheckpointStore::keys` is rewritten on top of it; the tool invocation journal's copy in `harnx-toolset-server` is left alone.
- Produces, in `cohort/prefixes.rs`:
  - `pub(crate) async fn list_cohort_prefixes(js: &Context, stream: &CohortStream) -> Result<CohortPrefixes>` with `pub(crate) struct CohortPrefixes { pub locations: Vec<CohortLocation>, pub unparsed: Vec<String> }`: one location per subject the first-entry filter lists; subjects `location_of` refuses go to `unparsed`.
  - `pub(crate) async fn prefix_tail(js: &Context, location: &CohortLocation) -> Result<Option<PrefixTail>>` with `pub(crate) struct PrefixTail { pub entries: u64, pub last_write_unix_secs: u64 }`, from the newest message under `<prefix>.*` (its entry number and its stream timestamp); `None` for an empty prefix or a missing stream. Build it on the existing `cohort::tail`.

The module doc of `prefixes.rs` states why entry 1 is enough: an append is accepted only while the entry it follows is the newest under the prefix (`cohort/append.rs::publish`), numbering starts at 1, the stream has no age or per-subject limits, and a purge removes a whole prefix, so a prefix with entries always has entry 1.

- [ ] **Step 1: Failing unit tests in `session_log_layout.rs`**

```rust
#[test] fn a_cohort_stream_name_parses_into_its_date_and_label()      // SESSIONS_20261203_pkg__agent -> 2026-12-03, "pkg__agent"
#[test] fn names_that_mint_could_not_give_do_not_parse()              // "SESSION_abc", "SESSIONS_2026123_x", "SESSIONS_20261340_x", "SESSIONS_20261203_", "SESSIONS_20261203_Up"
#[test] fn a_first_entry_subject_gives_the_location_mint_gave()       // mint -> entry_subject(1) -> location_of == minted location
#[test] fn subjects_outside_the_cohort_or_misshapen_give_no_location() // other date, other label, short incarnation, extra token, non-numeric entry, entry 0
#[test] fn a_location_knows_its_storage_key()
```

- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/session_log_layout/)'` — expected: the new tests fail to compile.
- [ ] **Step 3: Implement `CohortStream` and `CohortLocation::storage_key`.**
- [ ] **Step 4: Failing broker tests in `prefixes_tests.rs`**

```rust
async fn every_prefix_with_entries_is_listed_once()            // two sessions, 3 and 1 entries, plus another_incarnation with entries -> 3 locations
async fn a_purged_prefix_is_not_listed()
async fn a_missing_stream_lists_nothing()                      // Ok, empty
async fn the_tail_reports_the_entry_count_and_last_write()     // entries == 3, last_write within a few seconds of now
async fn an_empty_prefix_has_no_tail()
```

And in `harnx-nats-common` (`leader_reads` tests, broker): `subjects_lists_matches_with_counts` and `subjects_fails_for_a_stream_that_does_not_exist`. The no-leader refusal is a pure function over the decoded page (`fn answered_by_leader`), unit-tested with `{"cluster": {}}`, `{"cluster": {"leader": ""}}`, no `cluster`, and a named leader.

- [ ] **Step 5: Implement `leader_reads::subjects`, switch `CheckpointStore::keys` to it, implement `prefixes.rs`.**
- [ ] **Step 6: Run** `cargo nextest run -p harnx-nats-common -p harnx-runtime -E 'test(/leader_reads|prefixes_tests|session_log_layout|interaction_checkpoint/)'` — expected: all pass.
- [ ] **Step 7: Commit** `feat(runtime): list the session prefixes of a cohort stream`.

### Task 2: The cohort inventory and `harnx list orphan-streams`

**Files:**
- Create: `crates/harnx-runtime/src/cohort_stream_orphans.rs`; register in `lib.rs` beside `session_stream_orphans`
- Modify: `crates/harnx-runtime/src/session_stream_orphans.rs` (`OrphanStreamInventory` gains `pub cohort: CohortOrphanInventory`; `list_orphan_session_streams` fills it)
- Modify: `crates/harnx/src/orphan_streams_cmd.rs` (`render_orphan_inventory`)
- Test: `crates/harnx-runtime/src/cohort_stream_orphans/tests.rs` (broker), unit tests in `orphan_streams_cmd.rs`

**Interfaces:**
- Consumes: `CohortStream`, `list_cohort_prefixes`, `prefix_tail` (Task 1); `StreamGcContext` (`session_stream_gc.rs`); `recorded_session_log_location` / `recorded_log_to_close` (`nats_session_metadata/session_log.rs`).
- Produces:

```rust
pub enum OrphanPrefixKind {
    /// The storage key has no live record.
    NoRecord,
    /// A live record names another location, or none: the session was created again.
    Superseded,
}
pub struct OrphanPrefixReport {
    pub stream_name: String, pub prefix: String, pub storage_key: String, pub incarnation: String,
    pub kind: OrphanPrefixKind,
    pub entries: u64, pub last_write_unix_secs: u64,
    pub session_lease_present: bool, pub a2a_lease_present: bool, pub a2a_unresolved_tasks: bool,
}
pub struct CohortStreamReport { pub stream_name: String, pub date: chrono::NaiveDate, pub messages: u64, pub bytes: u64, pub prefixes: usize }
pub struct UnmappedCohortReport { pub stream_name: String, pub subject: Option<String>, pub reason: String }
#[derive(Default)] pub struct CohortOrphanInventory {
    pub streams: Vec<CohortStreamReport>, pub orphans: Vec<OrphanPrefixReport>, pub unmapped: Vec<UnmappedCohortReport>,
}
pub(crate) enum PrefixOwner { Named, NoRecord, Superseded, Unreadable }
pub(crate) async fn prefix_owner(ctx: &StreamGcContext, location: &CohortLocation) -> Result<PrefixOwner>;
pub(crate) async fn cohort_inventory(ctx: &StreamGcContext) -> Result<CohortOrphanInventory>;
```

`prefix_owner` reads the key's record from the leader: no live record → `NoRecord`; a live record whose location has the same stream, prefix and incarnation, open or closed → `Named`; a live record naming another location or none → `Superseded`; a live record whose location cannot be read → `Unreadable` (logged, reported as unmapped with the reason, never purged). The lease and A2A fields of a `Superseded` report describe the live session and are for information only.

A `SESSIONS_` stream whose name does not parse, or whose configured subjects are not exactly `[first_entries_filter with the last token widened to *]`, is one `UnmappedCohortReport` with `subject: None`, and its prefixes are not listed.

Rendering: when `inventory.cohort` has no streams the output is byte-identical to today. Otherwise a second section follows the legacy one, headed `Cohort session logs with no session record on cluster '<cluster>' (dry run, nothing is deleted):`, then per orphan the prefix, storage key, kind (`no session record` / `session created again`), entries, last write with age, and the three guard lines for `NoRecord` only; then a line per empty stream that is at least two days old (`<name>: empty, eligible for removal` or `kept: a session record names it`, which needs Task 4's `stream_is_removable`; until Task 4 lands print only `<name>: empty`); then unmapped entries. `none` when the section has streams but nothing to report.

- [ ] **Step 1: Failing broker tests** (`cohort_stream_orphans/tests.rs`)

```rust
async fn a_prefix_whose_record_is_gone_is_an_orphan_with_no_record()
async fn a_prefix_of_a_session_created_again_is_superseded_and_the_new_one_is_not_listed()
async fn a_prefix_of_a_session_created_again_as_legacy_is_superseded()
async fn a_closed_location_a_live_record_names_is_not_an_orphan()          // Review Focus 1
async fn a_record_whose_location_cannot_be_read_is_reported_and_not_an_orphan()
async fn a_cohort_stream_with_foreign_subjects_is_unmapped_and_not_listed() // stream created by hand with subjects ["slog.>"]
async fn the_report_carries_entries_last_write_and_guards()
```

- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/cohort_stream_orphans/)'` — expected: fail to compile.
- [ ] **Step 3: Implement `cohort_stream_orphans.rs`, extend `OrphanStreamInventory` and `list_orphan_session_streams`.**
- [ ] **Step 4: Failing render tests** in `orphan_streams_cmd.rs`: `an_inventory_without_cohort_streams_renders_as_before` (compare with the string the existing test expects), `cohort_orphans_render_in_their_own_section`, `a_superseded_prefix_renders_without_guard_lines`.
- [ ] **Step 5: Implement the rendering. Run** `cargo nextest run -p harnx -p harnx-runtime -E 'test(/orphan/)'` — expected: all pass, existing tests unchanged.
- [ ] **Step 6: Commit** `feat(runtime): report cohort prefixes that no session record names`.

### Task 3: Sweeping orphan prefixes

**Files:**
- Create: `crates/harnx-runtime/src/cohort_stream_gc.rs`; register in `lib.rs`
- Modify: `crates/harnx-runtime/src/session_stream_gc.rs` (`cleanup_orphan_session_streams` returns both passes' stats; expose what the new pass shares: the window, `last_write_unix_secs`, `fresh_stream_info`)
- Modify: `crates/harnx-runtime/src/remote_session_cleanup.rs` (`run_remote_cleanup_inner`, `RemoteCleanupStats`, its log line)
- Modify: `crates/harnx/src/orphan_streams_cmd.rs` (`render_cleanup_report`)
- Test: `crates/harnx-runtime/src/cohort_stream_gc/tests.rs` (broker); one integration test in `crates/harnx-runtime/tests/it/session_stream_gc.rs` for the periodic pass

**Interfaces:**
- Consumes: Task 1 and Task 2; `purge_cohort_log`; `nats_admin::delete_session_state(.., StreamDeletion::Last)`; `StreamGcContext::{is_active, metadata_present}`; `OrphanStreamCleanupOptions`, `OrphanStreamCleanupWindow`.
- Produces:

```rust
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CohortCleanupStats {
    pub streams: usize,           // SESSIONS_ streams listed
    pub prefixes: usize,          // non-empty prefixes seen
    pub idle_orphans: usize,      // orphan prefixes past the window: the candidates
    pub purged: usize,            // prefixes purged
    pub entries_purged: u64,
    pub sessions_deleted: usize,  // NoRecord keys whose cascade ran
    pub skipped_active: usize, pub skipped_metadata: usize, pub skipped_recent: usize,
    pub deferred: usize, pub unmapped: usize,
    pub streams_deleted: usize,   // Task 4
    pub errors: usize,
}
pub enum GuardedPrefixPurge { AlreadyGone, Named, Active, Recent, Purged { entries: u64, session_deleted: bool } }
pub(crate) async fn cohort_cleanup_pass(ctx: &StreamGcContext, now_unix_secs: u64, options: &OrphanStreamCleanupOptions) -> Result<CohortCleanupStats>;
```

Rules the guarded purge applies, each read from live state immediately before acting, in this order:

1. `prefix_owner` again, from the leader. `Named` or `Unreadable` → keep (`skipped_metadata`).
2. The prefix's tail. No tail → `AlreadyGone`. Tail at or after the cutoff → `Recent`.
3. `Superseded` → purge this prefix and nothing else. No lease or A2A guard: they belong to the live session, whose entries are under another prefix or in its own stream.
4. `NoRecord` → the key is an orphan session. Keep it (`Active`) while `ctx.is_active(key)`. Keep it (`Recent`) while any other log of the key is recent: its own `SESSION_<hash>` stream, if one exists, by `last_write_unix_secs`, or another prefix of the same key in any cohort stream listed this pass. Otherwise run `delete_session_state(.., StreamDeletion::Last)`, then purge every prefix of the key that this pass listed. The cascade goes first so one that fails part way leaves the prefixes, and with them the key, for the next pass.

The pass lists every stream first and purges afterwards. It stops purging at `options.max_deletions` purged prefixes and counts the rest as `deferred`; this limit is counted separately from the legacy pass's. A stream whose listing fails is logged, counted in `errors` and skipped; the pass goes on.

Wiring: `run_remote_cleanup_inner` runs the cohort pass after the legacy orphan pass, with the same options, and records it in new `RemoteCleanupStats` fields `cohort_orphans`, `cohort_purged`, `cohort_kept`, `cohort_unmapped`, `cohort_streams_deleted`; a failed pass is one error, as the legacy pass's is. `cleanup_orphan_session_streams` (the CLI's pass) returns `OrphanCleanupReport { pub streams: OrphanStreamCleanupStats, pub cohort: CohortCleanupStats }`, and `render_cleanup_report` prints today's lines unchanged followed by a cohort block only when `cohort.streams > 0`.

- [ ] **Step 1: Failing broker tests** (`cohort_stream_gc/tests.rs`; idle is reached by passing a `now` beyond the window, as `tests/it/session_stream_gc.rs::idle_clock` does)

```rust
async fn an_idle_prefix_with_no_record_is_purged_with_the_keys_leftovers()   // seeded lease-free key with an activity key and a journal row or plan: gone after the pass
async fn a_prefix_written_within_the_window_is_kept()
async fn an_orphan_key_held_by_a_lease_is_kept()
async fn an_orphan_key_with_a_recent_own_stream_is_kept()
async fn a_superseded_prefix_is_purged_and_the_new_incarnation_keeps_its_entries()  // Review Focus 2; the live session's lease does not block it
async fn a_closed_location_a_live_record_names_is_left_alone()
async fn a_record_written_after_the_listing_keeps_its_prefix()               // Review Focus 4: call the guarded purge directly after writing a record naming the prefix
async fn the_batch_limit_defers_the_rest()                                   // 3 idle orphans, max 2 -> purged 2, deferred 1
async fn a_stream_that_cannot_be_listed_is_counted_and_the_pass_goes_on()    // a hand-made SESSIONS_ stream with foreign subjects beside a good one
async fn other_sessions_in_the_stream_keep_their_entries()
```

Integration (`tests/it/session_stream_gc.rs`): `the_periodic_pass_sweeps_cohort_orphans` — assert at the stream (message counts under each prefix), since reads through a new handle answer from the process-wide location cache.

- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/cohort_stream_gc|session_stream_gc/)'` — expected: new tests fail.
- [ ] **Step 3: Implement the pass and the guarded purge.**
- [ ] **Step 4: Wire the periodic GC, the CLI pass and the report. Add a render test** `a_cleanup_without_cohort_streams_renders_as_before` and `the_cohort_block_reports_purges_and_kept`.
- [ ] **Step 5: Run** the Step 2 filter plus `-p harnx -E 'test(/orphan/)'` and `-p harnx-runtime -E 'test(/remote_session_cleanup|worker_remote_session_cleanup/)'` — expected: all pass.
- [ ] **Step 6: Commit** `feat(runtime): sweep cohort prefixes that no session record names`.

### Task 4: Removing old, empty cohort streams

**Files:**
- Modify: `crates/harnx-runtime/src/cohort_stream_gc.rs`, `crates/harnx-runtime/src/cohort_stream_orphans.rs` (the inventory's per-stream line), `crates/harnx/src/orphan_streams_cmd.rs`
- Test: `crates/harnx-runtime/src/cohort_stream_gc/tests.rs`

**Interfaces:**
- Produces:

```rust
pub(crate) const COHORT_STREAM_MIN_AGE_DAYS: i64 = 2;
/// Whether `stream`'s date is at least two days before `now`'s UTC date.
pub(crate) fn old_enough(stream: &CohortStream, now_unix_secs: u64) -> bool;
/// The streams that live records name, from one listing of the records.
pub(crate) async fn streams_named_by_records(store: &SessionMetadataStore) -> Result<HashSet<String>>;
```

Removal runs at the end of `cohort_cleanup_pass`, after the purges, for each parsed stream: `old_enough`, not in `streams_named_by_records`, and a fresh `STREAM.INFO` read immediately before the delete showing zero messages. `streams_named_by_records` uses `SessionMetadataStore::list` and `session_log_location`, counting a closed location as naming its stream; a record whose location cannot be read makes the pass skip stream removal entirely (it may name any stream) and log why. If the listing itself fails, removal is skipped and counted as one error. Deletions count in `streams_deleted` and stop at `options.max_deletions`, counted separately from prefix purges. A stream emptied by this pass's own purges is removed in the same pass.

The comment on the removal states why no writer can target such a stream: a location is minted from the record's `created_at` when the record is created (`nats_session_metadata/session_log.rs`), so a stream two days old is named only by records at least a day old, which any listing holds. It also states the fallback: a writer that does target a removed stream creates it again on its first append (`cohort::open_or_create_stream`), so a wrong removal of an empty stream loses nothing.

- [ ] **Step 1: Failing tests**

```rust
#[test] fn a_stream_is_old_enough_two_utc_dates_after_its_own()   // 20261203: false at 2026-12-04T23:59:59Z, true at 2026-12-05T00:00:00Z
async fn an_old_empty_stream_no_record_names_is_deleted()
async fn an_old_empty_stream_a_record_names_is_kept()            // Review Focus 5; a record that never wrote an entry
async fn an_old_empty_stream_a_closed_record_names_is_kept()
async fn a_young_empty_stream_is_kept()                          // Review Focus 5
async fn an_old_stream_with_entries_is_kept()
async fn a_stream_emptied_by_the_sweep_is_deleted_in_the_same_pass()
async fn an_unreadable_record_location_stops_stream_removal()    // Review Focus 3
```

- [ ] **Step 2: Run** `cargo nextest run -p harnx-runtime -E 'test(/cohort_stream_gc/)'` — expected: new tests fail.
- [ ] **Step 3: Implement removal; finish the inventory's per-stream line and its render test** (`an_old_empty_stream_is_reported_as_eligible_or_kept`).
- [ ] **Step 4: Run** the same filter plus `-p harnx -E 'test(/orphan/)'` — expected: all pass.
- [ ] **Step 5: Commit** `feat(runtime): remove old, empty cohort streams`.

### Task 5: Documentation and full verification

**Files:**
- Modify: `docs/nats/retention.md` (orphan GC section; the sentences saying nothing removes orphan entries or empty cohort streams yet), `docs/development/identity-and-storage.md`, `docs/development/sessions.md` (every "nothing removes those entries yet" / "until the orphan sweep" statement), `docs/cli/storage.md` (`list`/`delete orphan-streams`), `docs/nats/storage.md` if it describes stream lifetime, `docs/nats/recovery.md` (the leader listing helper's new home)
- Modify: `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md` (local only: an amendment recording this plan's decisions)

- [ ] **Step 1:** Search the docs for statements this change makes false: `grep -rn "nothing removes\|orphan sweep\|orphan-prefix\|empty cohort\|stays after its last session" docs crates/*/README.md crates/*/docs`. Rewrite each to say what now happens, with the rules of Tasks 3 and 4 stated once in `docs/nats/retention.md` and linked from the others.
- [ ] **Step 2:** Document, in `docs/nats/retention.md`: what an orphan prefix is; the two kinds and what each removes; the guards; that a closed location a record names is left to the session's own deletion; the two-day rule; the batch limit applying to prefixes and streams separately; what `list orphan-streams` and `delete orphan-streams` print; that a stream that cannot be listed is skipped. In `docs/development/sessions.md`: the entry-1 invariant the listing relies on and what would break it.
- [ ] **Step 3: Full pipeline** (`docs/development/verification.md`): build, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask affected` → nextest, the stack-headroom suite, `--stress-count 20` on every new or changed broker test, `cargo xtask quality --base f9d997127bc07881dc292e25b93488fd2df9a1d9`, the changeset check. Expected: all green, quality "0 added or made worse".
- [ ] **Step 4: Commit** `docs: describe the cohort stream sweep`.

## Decisions this plan makes beyond the spec

- **Two pull requests, not one.** Sweep and CLI here; stats, the manual cleanup preview and the permission sample next.
- **Prefixes are listed by their entry 1.** One subject per session instead of one per entry.
- **A superseded prefix is purged without the lease and A2A guards,** which describe the live session. It still waits out the retention window.
- **A key with no record gets the whole session cascade,** as a legacy orphan stream does, and only when every log found for the key is idle.
- **A closed location that a live record names is not an orphan.**
- **Prefix purges and stream deletes each have their own batch limit,** equal to the legacy pass's.
- **`list orphan-streams` output is unchanged on a cluster without cohort streams,** so there is no changeset.

## Decisions and learnings

Written at delivery from the session that planned and ran this work: the task reports and reviews,
the whole-branch review, two independent model reviews, and the branch's commits.

### Decisions

- **A changeset was added after all.** The plan said none was needed because output is unchanged on a cluster without cohort streams. The final review's fix made `fresh_stream_info` refuse a reply that names no leader, and the released `SESSION_` sweep uses that helper, so its behaviour during an election changed. Decided by the agent.
- **`cleanup_orphan_session_streams` keeps its signature; the CLI calls a new `cleanup_orphan_sessions`.** The plan changed the existing function's return type while also requiring that its integration tests pass unchanged. Decided by the agent before Task 1.
- **`cohort_inventory` and `cohort_cleanup_pass` take the already-listed `SESSIONS_` stream infos.** The plan had each list the cluster's streams itself. A Task 3 ruling first allowed a second listing in the sweep; the whole-branch review pointed out that this is a second full `STREAM.LIST` every hour on clusters with 15,000 `SESSION_` streams, and the ruling was reversed. One listing now feeds both passes, and a test counts the requests. Decided by the agent on the reviewer's finding.
- **For a key with no record, the record is read from the leader a second time, last before the cascade,** and the guards run in the order: recency of the key's other logs, lease and A2A, record. The plan put the lease check first; with one tail read per sibling after it, the lease answer was older at the cascade than in the `SESSION_` sweep. Decided by the agent on two review findings.
- **A pass whose listing is incomplete defers every no-record cascade.** When one stream's prefixes cannot be listed, the key's other logs cannot be shown idle, so the candidate is kept and counted in `deferred`; a superseded prefix is still purged, and the unlisted stream is not a removal candidate. The plan only said such a stream is skipped. Both independent reviews and the whole-branch review raised this.
- **A stream info that names no leader never decides a delete,** in the cohort pass and in the `SESSION_` sweep. Not in the plan; all three final reviews raised it.
- **A `SESSIONS_` stream whose limits could remove single entries is unmapped,** reported and never swept, because the entry-1 listing is only sound while entries leave a prefix all together. Not in the plan. Decided by the agent on a review finding.
- **An unreadable record location counts an error and stops stream removal for the pass.** The plan stopped removal silently. Decided by the agent on a reviewer's minor finding, which also removed a `thiserror` dependency the task had added.
- **`harnx delete orphan-streams` prints `streams_deleted`, and the cohort pass cannot fail after the `SESSION_` pass has deleted something:** every cohort failure is a counter. The exit status with errors counted is 0, as it was for the `SESSION_` sweep.
- **The inventory heading reads "Cohort session logs that no session record names".** The plan's "with no session record" is false for a superseded prefix.
- **Declined: making the `SESSION_` sweep look for a recent cohort prefix of the same key before its cascade.** Three independent-review findings asked for it. A cohort entry cannot exist before its record, so a recent cohort prefix with no record belongs to a deleted session's stale writer, not to a session being created. Decided by the agent.
- **Declined: fencing a purge against an append made after the tail check, validating every subject under a prefix before the wildcard purge, and checking the `SESSION_<hash>` stream's subject mapping before the cohort cascade.** Session deletion already behaves this way for a key it names. Decided by the agent.
- **Deferred to the next pull request or before the creation switch:** one leader read per listed prefix per pass and a second record listing (hand the periodic pass's records to the cohort pass); marking the listing incomplete when a real cohort stream is unmapped only because of an added limit; `retention` policy and per-message TTL in the limits check; typed transient errors for `leader_reads::subjects`; a label length bound in the stream-name parser; counting purges that succeeded before a sibling purge failed; a counter for streams left over by the stream batch limit; the mutual imports between `cohort_stream_gc` and `cohort_stream_orphans`.

### Learnings

- While a replicated stream has no leader, any replica answers a plain `STREAM.INFO` from its own store, and `STREAM.DELETE` is executed by the meta leader, so an emptiness check answered by a lagging replica can delete a stream that holds entries. The subject listing already refused such pages; the state read did not.
- The server reports an unset count or byte limit as -1 where the config a stream is created with has 0. A check that a stream "has no limit" must treat zero or less as none, or every real stream fails it.
- A sweep that deletes by date needs tests whose stream dates come from the pass's own clock. Tests that minted dates from the wall clock and passed a later `now` failed when run near UTC midnight.
- The "existing tests pass unchanged" rule has to say which tests. It was written for tests on main, and twice an implementer left a gap (an unprinted counter, a test-only conversion) to avoid changing a test an earlier task of the same plan had added.
- A fix that makes a guard test pass can still leave the guard unpinned: `a_stream_that_cannot_be_listed…` asserted `errors == 0` on an unmapped stream, so the listing-error branch could have been deleted with every test green. The `mappings` forwarder used for the record race also makes a leaderless reply testable on a single server.
- The quality gate's length rules pushed the sweep into child modules (`listing.rs`, `removal.rs`, `cleanup_report.rs`) and once into a dependency added to satisfy a boilerplate rule. Check what a gate-driven change adds before accepting it.
