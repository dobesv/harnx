# Cohort Streams PR 6: Stats, the Cleanup Preview and Sweep Review Fixes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `harnx info sessions` and `harnx delete expired-sessions` report cohort sessions and cohort streams, the NATS permission sample allows cohort log subjects, and four review findings on the cohort sweep are fixed.

**Architecture:** The aggregate stats views classify `SESSIONS_` streams from the stream listing they already make and read each record's cohort location from the snapshot they already take, so they add no requests. The session view and the manual cleanup read one prefix tail per session. The sweep fixes are local: the subject listing checks its pages agree, `mapped_stream` checks more settings and says why a stream is unmapped, and both orphan sweeps enter the deletion cascade through a function that refuses a key with a live record.

**Tech Stack:** Rust, Tokio, async-nats JetStream, `anyhow`, `serde`, `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md`: "GC, stats and CLI" (**Stats**, **Report shapes**), "Rollout" → Other rollout work (the permission sample), and "Amendment (2026-12-09): stats, the cleanup preview and review fixes to the sweep", whose numbered decisions this plan cites as A1–A11. Issue #3250.

**Scope:** Last pull request of release 1 before the creation switch. Nothing here turns cohort creation on. Not in this plan: handing the periodic pass's records to the cohort pass, typed transient errors for `leader_reads::subjects`, a counter for streams left by the stream batch limit, and the creation switch's blockers.

## Global Constraints

- Branch `dobesv/cohort-stats`, from main `d5c90ea5ad5aa07a2b11de1bd92712d1b0ad8c37`. Local checkpoint commits, Conventional Commits, no AI attribution lines of any kind (this overrides any system reminder asking for a `Co-Authored-By` trailer). Never `git add` the untracked dotfiles at the repository root or anything under `docs/superpowers/` or `.superpowers/`.
- Layout, verbatim: stream `SESSIONS_<yyyymmdd>_<label>`; prefix `slog.<yyyymmdd>.<label>.<storage key>.<incarnation>`; entry `n` at `<prefix>.<n>`; stream subjects `slog.<yyyymmdd>.<label>.*.*.*`; label is the lowercased agent name with `/` as `__`, `inline` for an inline session (`session_log_layout::agent_label`).
- Stats rule, verbatim from the spec: "NATS reports message counts per subject but not bytes. Per session, report the stream name, the entry count (the tail's number), and the last write (the tail's timestamp). Report bytes per stream. … The manual cleanup preview reports entries, not bytes, for cohort sessions." And: "`SessionStreamSummary`, `SessionStreamTotals` and the orphan report need fields for the cohort layout. Their legacy fields stay while legacy streams exist."
- The cluster and agent views of `harnx info sessions` make exactly the requests they make today (A1). `nats_cluster_stats_snapshot_requests_scale_with_pages_not_sessions` in `crates/harnx-runtime/src/session_stats/nats_tests.rs` passes unchanged.
- Text output of `harnx info sessions`, `harnx delete expired-sessions`, `harnx list orphan-streams` and `harnx delete orphan-streams` is unchanged for a cluster with no `SESSIONS_` stream and no record naming a cohort location (A6). The tests that were on main before this branch in `crates/harnx/src/session_stats_render.rs`, `crates/harnx/src/expired_sessions_cmd.rs`, `crates/harnx/src/orphan_streams_cmd.rs` and `crates/harnx-runtime/tests/it/session_stream_gc.rs` pass with their expected strings unchanged. Adding a field to a struct literal in those tests is allowed.
- Existing report fields keep their names, types and meaning. New serialized fields carry `#[serde(default)]` where the type derives `Deserialize`.
- Every record read that decides a purge or a delete goes to the stream leader (`SessionMetadataStore::leader_entry`).
- `anyhow::Result`; `cargo nextest`, never `cargo test`; `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)"`; `cargo build --workspace --bins` before nextest. Tests read only fixtures they create. No pause hooks in production code. No issue numbers and no mention of the review in code comments.
- One changeset, in Task 3. Nothing else is user-visible while nothing outside tests creates cohort sessions.
- Quality gate: `cargo xtask quality --base d5c90ea5ad5aa07a2b11de1bd92712d1b0ad8c37` must end "0 added or made worse".
- The session log's futures are stack-sensitive in debug builds: new async code that calls into `nats_session_log` uses the existing `prefix_tail` and `list_cohort_prefixes` wrappers, which already go through `off_stack`.

## Review Focus

1. **A session created again in the gap before the cascade keeps everything.** The orphan cascade's entry reads the record from the leader and, finding a live one, returns before the A2A fence, the lease delete or any purge. (Task 3 tests.)
2. **A page shift never reads as a complete listing.** A subject removed between two pages makes the listing retry, and a listing that never settles is an error, not a shorter list. (Task 1 tests.)
3. **A cohort session is not reported as metadata-only, and its bytes are never invented.** A record naming a cohort location counts under cohort sessions; no per-session byte figure is printed for it anywhere. (Task 4 and Task 5 tests.)
4. **A cohort stream with changed settings is never swept and never hides a sibling.** It is unmapped, and the pass defers no-record cascades because its prefixes were not listed. (Task 2 test.)
5. **A cohort record whose stream does not exist yet is reported, not failed.** A session created but never written has a location and no stream: the session view prints zero entries and the cleanup preview reports zero. (Task 5 tests.)

---

### Task 1: The subject listing detects pages that disagree

**Files:**
- Modify: `crates/harnx-nats-common/src/leader_reads.rs` (`subjects`, its doc comment, new unit tests in the existing `tests` module)
- Modify: `docs/nats/recovery.md` (the sentence on subject listings in "Read a record that was just written", if it describes the page shift)

**Interfaces:**
- Consumes: `subject_page`, `SubjectPage`, `answered_by_leader` (same file).
- Produces: `pub async fn subjects(js: &jetstream::Context, stream: &str, filter: &str) -> Result<BTreeMap<String, u64>>`, signature unchanged. New behaviour: a listing whose pages disagree is listed again, at most `SUBJECT_LISTING_ATTEMPTS = 3` times in all, then fails with an error whose message contains `changed while they were listed`.

- [ ] **Step 1: Write the failing tests** in `leader_reads.rs`'s `tests` module, against a private helper that takes the page fetch as a closure:

```rust
// async fn subjects_from<F, Fut>(stream: &str, filter: &str, fetch: F) -> Result<BTreeMap<String, u64>>
// where F: FnMut(usize) -> Fut, Fut: Future<Output = Result<SubjectPage>>
// `fetch(offset)` returns one page; the tests script the pages in call order.

#[tokio::test]
async fn pages_that_agree_are_returned_from_one_listing() {
    // pages: {total: 3, [a, b]} at offset 0, {total: 3, [c]} at offset 2
    // result == {a, b, c}; fetch was called exactly twice, with offsets 0 then 2
}

#[tokio::test]
async fn a_subject_removed_between_pages_is_listed_again() {
    // attempt 1: {total: 3, [a, b]} at 0, then {total: 2, []} at 2
    // attempt 2: {total: 2, [a, c]} at 0
    // result == {a, c}
}

#[tokio::test]
async fn a_subject_listed_twice_is_listed_again() {
    // attempt 1: {total: 3, [a, b]} at 0, then {total: 3, [b]} at 2  (2 distinct subjects, total 3)
    // attempt 2: {total: 3, [a, b, c]} at 0
    // result == {a, b, c}
}

#[tokio::test]
async fn a_listing_that_never_settles_fails() {
    // every attempt: {total: 3, [a, b]} at 0, then {total: 2, []} at 2
    // Err whose message contains "changed while they were listed"; fetch ran for exactly 3 attempts
}

#[tokio::test]
async fn a_page_that_names_no_leader_fails_without_a_retry() {
    // {total: 1, [a], cluster: {}} -> Err containing "has no leader"; fetch called once
}
```

- [ ] **Step 2: Run them, expect a compile failure** (`subjects_from` is not defined).

Run: `PROTOC=/usr/bin/protoc cargo nextest run -p harnx-nats-common -E 'test(leader_reads)'`

- [ ] **Step 3: Implement.** One attempt collects the pages as today and is whole when every page reported the first page's `total` and the number of distinct subjects collected equals that total. `subjects` calls `subjects_from` with a closure over `subject_page`. Rewrite `subjects`' doc comment: it no longer says a shifted subject "is not listed at all"; it says a changed listing is listed again and then fails, and that a caller still must not take the listing as proof about subjects created after it started.

- [ ] **Step 4: Run the unit tests and the broker tests, expect PASS.** The broker tests in `crates/harnx-nats-common/tests/it/nats_leader_reads.rs` must pass unchanged: they show a one-page listing's `total` equals its subject count on the pinned server.

Run: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)" cargo nextest run -p harnx-nats-common`

- [ ] **Step 5: Commit** — `fix(nats): list a stream's subjects again when the pages disagree`

---

### Task 2: Stricter cohort stream mapping, and streams that list no session log

**Files:**
- Modify: `crates/harnx-runtime/src/cohort_stream_orphans.rs` (`mapped_stream`, the inventory of one stream)
- Modify: `crates/harnx-runtime/src/cohort_stream_gc/listing.rs` (`list_stream`), `crates/harnx-runtime/src/cohort_stream_gc/removal.rs` (caller of `mapped_stream`)
- Modify: `crates/harnx-runtime/src/session_log_layout.rs` (comment on `cohort_stream_config` only, if the settings it names change)
- Test: `crates/harnx-runtime/src/cohort_stream_orphans/tests.rs`, `crates/harnx-runtime/src/cohort_stream_gc/tests.rs`
- Modify: `docs/nats/retention.md` ("Cohort Stream Sweep": which streams are swept)

**Interfaces:**
- Produces:

```rust
/// Why a `SESSIONS_` stream is not read as a cohort stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unmapped {
    /// Its name or its subjects are not a cohort stream's.
    NotCohort(String),
    /// It has a cohort stream's name and subjects, and settings under which
    /// one entry of a prefix can leave on its own.
    Settings(String),
}
impl Unmapped { pub(crate) fn reason(&self) -> &str }

pub(crate) fn mapped_stream(config: &StreamConfig) -> std::result::Result<CohortStream, Unmapped>
```

- `Settings` when any of these differs from `stream.stream_config(1)`: the four limits checked today (reason unchanged: `its limits can remove entries individually`), or the retention policy, rollup permission, per-message TTL permission or subject delete marker TTL (reason: `its retention, rollup or message TTL settings can remove entries individually`). Use the `stream::Config` fields the pinned async-nats has for these; name in the report any it lacks.
- The sweep's listing: a `Settings` stream counts in `stats.unmapped` and sets `listed.incomplete = true`; a `NotCohort` stream counts in `stats.unmapped` only, as today.
- A mapped stream whose info shows `messages > 0` and whose listing returns no location and no unparsed subject: the inventory calls `report_unmapped(&stream.name, None, "the stream holds messages but no session log's first entry")`; the sweep logs a warning and adds 1 to `stats.unmapped`. The stream is otherwise handled as today.

- [ ] **Step 1: Write the failing tests.**

In `cohort_stream_orphans/tests.rs` (pure, on configs built from `CohortStream::parse(..).unwrap().stream_config(1)`):

```rust
#[test] fn a_stream_with_work_queue_retention_is_unmapped_for_its_settings()   // Err(Unmapped::Settings(_))
#[test] fn a_stream_that_allows_rollup_is_unmapped_for_its_settings()
#[test] fn a_stream_that_allows_message_ttl_is_unmapped_for_its_settings()
#[test] fn a_stream_with_an_age_limit_is_unmapped_for_its_settings()           // existing limits case, now typed
#[test] fn a_stream_with_other_subjects_is_not_a_cohort_stream()               // Err(Unmapped::NotCohort(_))
#[test] fn a_stream_created_with_the_cohort_config_maps()                      // Ok
```

Broker test in `cohort_stream_orphans/tests.rs`:

```rust
/// A cohort stream holding only entry 2 of a prefix: nothing lists it.
async fn a_stream_with_messages_but_no_first_entry_is_reported()
// store_entries(js, &location, 2, 2); inventory.unmapped has one item for location.stream whose reason
// contains "holds messages but no session log's first entry"; inventory.orphans is empty
```

Broker test in `cohort_stream_gc/tests.rs`, modelled on the existing test for a stream whose prefixes can't be listed:

```rust
/// Stream A is a cohort stream with an idle prefix whose key has no record. Stream B has a cohort
/// stream's name and subjects and a `max_age`.
async fn a_cohort_stream_with_changed_settings_defers_no_record_cascades()
// after one pass: A's prefix still holds its entries; stats.purged == 0; stats.unmapped == 1;
// stats.deferred == 1
```

- [ ] **Step 2: Run them, expect FAIL** (the first six fail to compile until `Unmapped` exists).

Run: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)" cargo nextest run -p harnx-runtime -E 'test(cohort_stream_orphans) | test(cohort_stream_gc)'`

- [ ] **Step 3: Implement** the enum, the settings comparison, and the three call sites. Existing tests that matched on the `String` error are updated to the enum; their assertions about which streams map do not change.

- [ ] **Step 4: Run the same command, expect PASS,** then `cargo nextest run -p harnx -E 'test(orphan_streams)'` for the CLI's rendering of unmapped items (unchanged strings).

- [ ] **Step 5: Update `docs/nats/retention.md`:** the swept-stream rule names the settings, and a stream with changed settings defers no-record cascades for the pass.

- [ ] **Step 6: Commit** — `fix(runtime): leave cohort streams with entry-removing settings out of the sweep`

---

### Task 3: The orphan cascade refuses a key that has a record

**Files:**
- Modify: `crates/harnx-runtime/src/nats_admin.rs` (`SessionMetadataDeletion::begin`, `delete_session_state`, new `delete_orphan_session_state`)
- Modify: `crates/harnx-runtime/src/cohort_stream_gc.rs` (`purge_orphan_session`), `crates/harnx-runtime/src/session_stream_gc.rs` (`delete_guarded`)
- Test: `crates/harnx-runtime/src/nats_admin/deletion_tests.rs`
- Create: `.changeset/orphan-sweep-keeps-recreated-session.md`
- Modify: `docs/nats/retention.md` (the guard order in "Cohort Stream Sweep" and in the `SESSION_` orphan sweep's section), `docs/development/identity-and-storage.md` if it describes the sweep's last record read

**Interfaces:**
- Produces:

```rust
/// The session cascade for a key an orphan sweep found with no record, the
/// stream last. `None` when the key has a live record after all: nothing
/// was read past the record or changed.
pub(crate) async fn delete_orphan_session_state(
    jetstream: &async_nats::jetstream::Context,
    lease_bucket: Option<async_nats::jetstream::kv::Store>,
    session_id: &str,
) -> Result<Option<SessionDeleteResult>>
```

- The record is read with `leader_entry`, as `begin` does, and a live `Put` entry returns `None` before `a2a::fence` is taken. With no live record the steps and their order are exactly `delete_session_state(.., StreamDeletion::Last)`'s; share the code, do not copy it.
- `delete_session_state` keeps its signature and behaviour for `harnx delete session` and the retention GC.
- `purge_orphan_session` (cohort): drop the `ctx.metadata_present` read before the cascade and call `delete_orphan_session_state`; `None` → `GuardedPrefixPurge::Named`. Keep the `Box::pin`.
- `delete_guarded` (legacy): call `delete_orphan_session_state` in place of `delete_session_state`; `None` → `GuardedOrphanDelete::MetadataPresent`. Its first `metadata_present` check stays: it is the cheap early exit.

- [ ] **Step 1: Write the failing tests** in `nats_admin/deletion_tests.rs`, with the fixtures that file already uses:

```rust
/// A key with a `SESSION_` stream, a session lease and a live record.
async fn the_orphan_cascade_leaves_a_session_that_has_a_record()
// delete_orphan_session_state(..) == Ok(None); the record is at the revision it had; the stream
// still exists with its messages; the lease key is still live

/// The same fixture with an unresolved A2A context: the fence must not be taken.
async fn the_orphan_cascade_takes_no_fence_for_a_session_that_has_a_record()
// Ok(None); the A2A context key is unchanged (same revision)

/// A key with a `SESSION_` stream and leftovers but no record.
async fn the_orphan_cascade_deletes_a_session_with_no_record()
// Ok(Some(result)) with result.stream_deleted; the stream is gone
```

- [ ] **Step 2: Run them, expect a compile failure.**

Run: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)" cargo nextest run -p harnx-runtime -E 'test(nats_admin)'`

- [ ] **Step 3: Implement** the function and switch the two callers.

- [ ] **Step 4: Run the sweeps' tests, expect PASS.** `record_race_tests::a_record_created_while_the_guards_are_read_keeps_the_session` passes unchanged: the record it writes is now found by the cascade's own read.

Run: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)" cargo nextest run -p harnx-runtime -E 'test(nats_admin) | test(cohort_stream_gc) | test(session_stream_gc) | test(remote_session_cleanup)'`

- [ ] **Step 5: Write the changeset:**

```markdown
---
harnx: patch
---

Fix the orphan stream sweep (the hourly session GC and `harnx delete orphan-streams`) deleting a session that was created in the instant between the sweep's last check and its deletion. The deletion now reads the session's record itself and leaves a session that has one.
```

- [ ] **Step 6: Update the docs** named above: the cascade's entry is the last record read, and what remains is a record created after that read (the cascade does not purge a record it did not read, but removes the key's other state).

- [ ] **Step 7: Commit** — `fix(runtime): keep a session created again while the orphan sweep deletes its key`

---

### Task 4: Cohort streams in the cluster and agent stats

**Files:**
- Modify: `crates/harnx-runtime/src/session_stats/report.rs`, `snapshot.rs`, `aggregate.rs`, `crates/harnx-runtime/src/session_stats.rs` (re-exports)
- Modify: `crates/harnx/src/session_stats_render.rs`
- Test: `crates/harnx-runtime/src/session_stats/tests.rs` (pure), `crates/harnx-runtime/src/session_stats/nats_tests.rs` (broker), the `tests` module of `session_stats_render.rs`
- Modify: `docs/cli/storage.md` (`harnx info sessions`, cluster and agent views)

**Interfaces:**
- Consumes: `mapped_stream` and `Unmapped` (Task 2), `session_log_location(&SessionMetadata) -> Result<Option<CohortLocation>>`, `CohortStream { name, date, label }`, `agent_label(Option<&str>) -> Result<String>`, `INLINE_AGENT_LABEL`.
- Produces, in `report.rs` (all `pub`, re-exported from `session_stats`):

```rust
/// The cluster's cohort streams and the sessions whose records name one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CohortStreamTotals {
    /// Streams that read as cohort streams.
    pub streams: StreamBreakdown,
    /// `SESSIONS_` streams that do not.
    pub unmapped: StreamBreakdown,
    /// Sessions whose record names a cohort location.
    pub sessions: u64,
}

/// One cohort stream of an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CohortStreamEntry {
    pub name: String,
    pub date: chrono::NaiveDate,
    pub bytes: u64,
    pub messages: u64,
    /// How many of the agent's records name this stream.
    pub sessions: u64,
}
```

- New fields: `SessionStreamTotals.cohort: CohortStreamTotals`; `AgentTotals.cohort: StreamBreakdown` and `AgentTotals.cohort_sessions: u64`; `AgentStatsReport.cohort: StreamBreakdown`, `.cohort_sessions: u64`, `.cohort_streams: Vec<CohortStreamEntry>` (newest date first, then name).
- In `snapshot.rs`: `SessionInput.cohort_stream: Option<String>` (the stream its record names; a location that can't be read is logged with `log::warn!` and reads as `None`); `ClusterInputs.cohort_streams: Vec<CohortStreamInput>` with `pub(crate) struct CohortStreamInput { pub stream: Option<CohortStream>, pub bytes: u64, pub messages: u64 }` (`None` = unmapped), filled in `read_streams` from the same listing for every stream whose name starts with `SESSIONS_`. `ReportScope` carries the slice.
- Rules:
  - `metadata_only_sessions` counts sessions with neither a matched `SESSION_` stream nor a cohort stream. `SessionStreamTotals.total`, `matched`, `orphan_mapped`, `orphan_unmapped` are computed exactly as today.
  - A cohort stream belongs to the agent whose label it carries (A2): `agent_label(Some(name))` for a named agent, `INLINE_AGENT_LABEL` for inline. An agent whose name has no label owns none.
  - `AgentTotals` are sorted by `streams.bytes + cohort.bytes` descending, agent identity as tie-breaker.
  - `largest_sessions` leaves out sessions whose `cohort_stream` is `Some` (A3).
- Text, added only when the condition holds, so today's output is otherwise unchanged:
  - Cluster view, after the `orphan (unmappable)` line, when `cohort.streams.count + cohort.unmapped.count + cohort.sessions > 0`:
    `cohort streams: {count}, {bytes}, {messages} msgs, named by {sessions} sessions` and, when `cohort.unmapped.count > 0`, `  not readable as cohort streams: {count} streams, {bytes}, {messages} msgs`.
  - Cluster view's agent line, when `agent.cohort.count + agent.cohort_sessions > 0`, gains the suffix `; {count} cohort streams, {bytes}, {messages} msgs, {cohort_sessions} sessions`.
  - Agent view, after the `session streams:` line, when `cohort.count + cohort_sessions > 0`: `cohort streams: {count}, {bytes}, {messages} msgs, named by {cohort_sessions} sessions`, then one line per entry: `  {name}: {bytes}, {messages} msgs, {sessions} sessions`.
  - `{bytes}` is `format_bytes`.

- [ ] **Step 1: Write the failing pure tests** in `session_stats/tests.rs`, building `SessionInput`/`StreamInput`/`CohortStreamInput` by hand as the existing tests do:

```rust
#[test] fn a_cohort_session_is_not_metadata_only()
// 1 legacy session with a stream, 1 cohort session, 1 session with neither:
// streams.metadata_only_sessions == 1; streams.cohort.sessions == 1; streams.total.count == 1

#[test] fn cohort_streams_are_totalled_apart_from_session_streams()
// 2 mapped cohort streams (100 B/3 msgs, 50 B/1 msg) and 1 unmapped (7 B/1 msg):
// cohort.streams == {2, 150, 4}; cohort.unmapped == {1, 7, 1}; total/matched/orphan_* as without them

#[test] fn a_cohort_stream_is_attributed_to_the_agent_its_label_names()
// streams SESSIONS_20261201_alpha (100 B) and SESSIONS_20261201_inline (40 B); agents alpha, beta, inline:
// alpha.cohort == {1, 100, ..}; beta.cohort == default; inline.cohort == {1, 40, ..}

#[test] fn agents_are_ranked_by_session_and_cohort_bytes_together()
// alpha: 10 B legacy + 500 B cohort; beta: 300 B legacy -> alpha first

#[test] fn the_agent_view_lists_its_cohort_streams_newest_first()
// agent "team/alpha" (label team__alpha), streams of 20261201 and 20261203, two records naming the later:
// cohort_streams == [20261203 (sessions 2), 20261201 (sessions 0)]; cohort_sessions == 2

#[test] fn the_largest_sessions_list_leaves_cohort_sessions_out()
// 1 legacy session (10 B) + 1 cohort session -> largest_sessions has only the legacy one
```

- [ ] **Step 2: Write the failing broker test** in `nats_tests.rs`, with `crate::nats_session_log::cohort_test_support` (`session_with_entries` or `store_session`) next to a legacy session seeded as that file already does:

```rust
async fn nats_cluster_and_agent_stats_report_cohort_streams()
// cluster report: streams.cohort.streams.count == 1 and .messages == the entries stored;
// streams.cohort.sessions == 1; streams.metadata_only_sessions == 0; streams.total.count == 1 (the legacy stream)
// agent report for the cohort session's agent: cohort_streams.len() == 1, cohort_streams[0].sessions == 1
```

- [ ] **Step 3: Write the failing render tests** in `session_stats_render.rs`:

```rust
#[test] fn cluster_text_adds_cohort_lines_only_when_there_are_cohort_streams()
// with cohort {streams: {2, 2048, 5}, unmapped: {1, 1024, 1}, sessions: 3}: out contains
// "cohort streams: 2, 2.0 KiB, 5 msgs, named by 3 sessions" and
// "  not readable as cohort streams: 1 streams, 1.0 KiB, 1 msgs";
// with the default: out does not contain "cohort"

#[test] fn agent_text_lists_each_cohort_stream()
// out contains "cohort streams: 1, 1.0 KiB, 4 msgs, named by 2 sessions" and
// "  SESSIONS_20261203_alpha: 1.0 KiB, 4 msgs, 2 sessions"
```

- [ ] **Step 4: Run, expect compile failures, then implement, then expect PASS.**

Run: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)" cargo nextest run -p harnx-runtime -E 'test(session_stats)'` and `cargo nextest run -p harnx -E 'test(session_stats)'`

`nats_cluster_stats_snapshot_requests_scale_with_pages_not_sessions` must pass unchanged.

- [ ] **Step 5: Update `docs/cli/storage.md`:** what the cohort lines mean, that orphan prefixes are in `harnx list orphan-streams`, and that a cohort session has no per-session size in these views.

- [ ] **Step 6: Commit** — `feat(runtime): report cohort streams in the cluster and agent session stats`

---

### Task 5: A cohort session in the session view and the manual cleanup

**Files:**
- Modify: `crates/harnx-runtime/src/session_stats/report.rs`, `detail.rs`, `crates/harnx-runtime/src/session_stats.rs`
- Modify: `crates/harnx-runtime/src/manual_session_cleanup/report.rs`, `candidate.rs`
- Modify: `crates/harnx/src/session_stats_render.rs`, `crates/harnx/src/expired_sessions_cmd.rs`
- Test: `crates/harnx-runtime/src/session_stats/nats_tests.rs`, the manual cleanup's existing broker tests (find them with `grep -rn "ManualCleanupOverrides" crates/harnx-runtime/src`), the `tests` modules of the two CLI files
- Modify: `docs/cli/storage.md` (session view; `harnx delete expired-sessions`)

**Interfaces:**
- Consumes: `session_log_location`, `crate::nats_session_log::prefix_tail(js, &CohortLocation) -> Result<Option<PrefixTail { entries, last_write_unix_secs }>>` (`None` for an empty prefix or a missing stream), `nats_admin::stream_missing`.
- Produces, in `session_stats/report.rs`:

```rust
/// A cohort session's log, from its record's location and the log's tail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CohortLogSummary {
    pub stream: String,
    pub prefix: String,
    /// The location is closed: a deletion of the session has started.
    pub closed: bool,
    /// The newest entry's number; 0 when the log holds none.
    pub entries: u64,
    pub last_write: Option<DateTime<Utc>>,
    /// The shared stream's size, every session's entries included; `None`
    /// while the stream does not exist.
    pub stream_bytes: Option<u64>,
    pub stream_messages: Option<u64>,
}
```

- `SessionStatsDetail.cohort_log: Option<CohortLogSummary>` (`None` for a legacy session). `stream_present` and `stream` keep their meaning: the session's own `SESSION_` stream. A record whose location can't be read fails the session view with that error.
- In `manual_session_cleanup/report.rs`: `CleanupCandidate.cohort_log: Option<CohortLocation>` (from `session_log_location`; unreadable reads as `None`), `SessionCleanupResult.log_entries: u64` (0 for a legacy session), `ManualCleanupReport.log_entries_deleted: u64` and the matching `CleanupCounters` field, summed over `Deleted` results as `stream_bytes_deleted` is.
- In `candidate.rs`: `session_stream_bytes` becomes one probe returning both numbers, `struct LogSize { stream_bytes: u64, log_entries: u64 }`. A cohort candidate reads `prefix_tail` and no `SESSION_` stream; a legacy candidate reads what it reads today. Every site that sets `stream_bytes` on a result sets `log_entries` beside it. The `fail_stream_probe_for` hook fails the probe for either kind.
- Text:
  - Session view, in place of `stream: (no session stream)` when `cohort_log` is `Some`: `log: {entries} entries in cohort stream {stream}, last write {time or "(none)"}`, then `  prefix {prefix}{", closed" when closed}`, then `  shared stream: {bytes}, {messages} msgs` or `  shared stream: (not created)`. A legacy session's lines are unchanged.
  - Cleanup result line: after the status, `({n} log entries)` when `log_entries > 0`, in the place `({n} B session stream)` takes for a legacy session.
  - Cleanup summary: `  cohort log entries deleted: {n}` after the `session-stream bytes deleted` line, only when `log_entries_deleted > 0`.

- [ ] **Step 1: Write the failing broker tests.**

In `session_stats/nats_tests.rs`:

```rust
async fn nats_session_stats_detail_reports_a_cohort_log()
// a cohort session with 3 entries: detail.cohort_log == Some(summary) with entries == 3, last_write.is_some(),
// stream == the location's stream, stream_messages == Some(3), closed == false; detail.stream == None

async fn nats_session_stats_detail_reports_a_cohort_log_with_no_stream()
// a record naming a location, nothing stored: entries == 0, last_write == None, stream_bytes == None
```

In the manual cleanup's broker tests:

```rust
async fn the_preview_reports_a_cohort_sessions_entries()
// dry run over one expired cohort session with 4 entries: its result is WouldDelete with log_entries == 4
// and stream_bytes == 0; the entries are still stored

async fn deleting_a_cohort_session_counts_its_entries()
// real run: Deleted with log_entries == 4; report.log_entries_deleted == 4; report.stream_bytes_deleted == 0;
// the prefix holds nothing
```

- [ ] **Step 2: Write the failing render tests.**

```rust
// session_stats_render.rs
#[test] fn session_text_describes_a_cohort_log()
// contains "log: 3 entries in cohort stream SESSIONS_20261203_alpha, last write 2026-12-03T"
// and "  shared stream: 1.0 KiB, 9 msgs"; does not contain "stream: (no session stream)"
#[test] fn session_text_marks_a_closed_cohort_log_and_a_missing_stream()
// contains ", closed" and "  shared stream: (not created)"

// expired_sessions_cmd.rs
#[test] fn a_cohort_session_is_listed_with_its_entries()
// "k-cohort: would delete (4 log entries)"; with log_entries_deleted == 4 the summary contains
// "cohort log entries deleted: 4"; with 0 it does not contain "cohort log entries"
```

- [ ] **Step 3: Run, expect compile failures, implement, expect PASS.**

Run: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)" cargo nextest run -p harnx-runtime -E 'test(session_stats) | test(manual_session_cleanup)'` and `cargo nextest run -p harnx -E 'test(session_stats) | test(expired_sessions)'`

- [ ] **Step 4: Update `docs/cli/storage.md`** for both commands: entries, not bytes, for a cohort session, and why.

- [ ] **Step 5: Commit** — `feat(runtime): report a cohort session's log in the session stats and the manual cleanup`

---

### Task 6: The NATS permission sample allows cohort log subjects

**Files:**
- Modify: `crates/harnx-a2a-server/tests/it/operations/nats-permissions.conf` (the `a2a_backend` and `worker` publish lists)
- Modify: `crates/harnx-a2a-server/tests/it/operations/permissions.rs`
- Modify: `crates/harnx-a2a-server/tests/it/operations/permissions.md`, `docs/a2a-operations.md` (where they list the session log subject)

**Interfaces:**
- Consumes: `harnx_runtime::session_log_layout::CohortLocation::mint(agent, storage_key, created_at)` and its `stream_config(replicas)` if they are public from the test crate; otherwise the layout from Global Constraints written out in the test.
- Produces: `"slog.>"` in both roles' publish allow lists, on the line after `"sessions.*.log"`, with the comment `# Session log appends to cohort streams (slog.<date>.<agent label>.<storage key>.<incarnation>.<n>)`. `"sessions.*.log"` stays.

- [ ] **Step 1: Write the failing test** in `permissions.rs`, following `backend_permissions_flow` and `worker_permissions_flow` for how a restricted connection is opened:

```rust
/// Each restricted role creates a cohort stream, publishes entry 1 of a session log to it with an
/// ack, and reads it back from the stream.
#[tokio::test]
async fn restricted_roles_can_append_to_a_cohort_session_log() -> Result<()>
// for role in [a2a_backend, worker]: stream create Ok; publish(...).await?.await is Ok;
// get_last_raw_message_by_subject returns the payload
```

- [ ] **Step 2: Run it, expect FAIL** with a permissions violation on the `slog.` publish.

Run: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)" cargo nextest run -p harnx-a2a-server -E 'test(restricted_roles_can_append_to_a_cohort_session_log)'`

- [ ] **Step 3: Add the two lines to the sample; run the whole permissions module, expect PASS.**

Run: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)" cargo nextest run -p harnx-a2a-server -E 'test(permissions)'`

- [ ] **Step 4: Update the two documents.** If the test showed a role needs another right for cohort logs (a consumer on a `SESSIONS_` stream for the backend, say), do not widen the sample: write it in the report as an open item for the creation switch.

- [ ] **Step 5: Commit** — `test(a2a): allow cohort session log subjects in the permission sample`

---

## Decisions and learnings

Written from the session that planned and ran this work: the conversation, the subagent reports and reviews, the branch's commits, and the review comments on the previous pull request (#3343) and on this one (#3365).

### Decisions

- **Four findings from an automated review of the previous pull request were folded into this one; three were declined.** The developer asked for the feedback to go into the next pull request. The agent chose which: fixed are the cascade deleting a session created again, the page shift in the subject listing, streams with other retention settings, and subjects no listing reports. Declined are fencing purges against a late append (only a deleted or superseded session's writer can append there), a lagging record listing removing an empty stream (nothing is lost; the stream is created again), and new public struct fields (an internal crate).
- **The aggregate stats views spend no request per session or per cohort stream.** The agent decided; the alternative was listing each stream's prefixes for per-session entry counts and an orphan count. Reason: those views are documented to scale with listing pages, and a test counts their requests. Orphan prefixes stay in `harnx list orphan-streams`.
- **A cohort session has no size of its own in the cluster and agent views, and is left out of the agent view's largest-sessions list.** The agent decided. NATS reports no bytes per subject, and an entry count costs a read per session.
- **A cohort stream is attributed to an agent by its label.** The agent decided. Agent names with one label share streams, and each one's totals include them. A stream whose label matches no agent that has sessions is in the cluster total and on no agent line.
- **The session view does not walk the log to sum bytes.** The design allowed it; the agent left it out. It shows the entry count, the last write and the shared stream's size, labelled as shared.
- **The session view prints the stream lines and the cohort log lines both when a session has both,** and "(no session stream)" only when it has neither. The agent decided; the plan's text covered only the usual case.
- **The subject listing overlaps consecutive pages by one subject.** The plan's check (every page reports the same total, and the distinct subjects equal it) accepted a listing in which one subject was removed and another created between two pages, with a subject that existed throughout missing. Two independent reviews and the whole-branch review found it. The whole-branch review asked only for an honest doc comment; the agent fixed it in code, because the check was meant to make that claim true.
- **A stream that holds messages but lists no session log marks the pass's listing incomplete,** once a fresh, leader-answered stream info confirms it still holds messages. The plan only counted it. Two independent reviews pointed out that its entries could be the recent log of a key whose other prefix is an idle candidate. The agent decided. Cost: one stray stream holds back every no-record cascade until an operator removes it.
- **Prefixes kept because the listing was incomplete have their own counter, `kept_unlisted`,** apart from `deferred`, which is the batch limit only. The whole-branch review found `harnx delete orphan-streams` blaming the batch limit for both. The counter is printed only when it is not zero, because two tests from before this branch compare the whole line.
- **The cluster view's heading reads "agents by session and cohort stream bytes" only when an agent has cohort streams.** The plan kept the old heading everywhere; an independent review noted the ranking no longer matched it.
- **Declined: the `SESSION_` sweep consulting the cohort listing before its cascade.** An independent review raised it for a key with an idle `SESSION_` stream and a recent prefix in a stream the sweep cannot list. The agent declined, as in the previous pull request: a cohort entry cannot exist before its record, so a recent cohort prefix of a key with no record belongs to a deleted session's stale writer.
- **Declined: the manual cleanup's `log_entries_deleted` counting what the purge removed.** It stays the tail number read before the cascade, as `stream_bytes_deleted` is the size read before it. The agent decided.
- **Declined: a leader check on the session view's shared-stream size.** Read-only display; the legacy view reads the same way. The agent decided.
- **No changeset for the new fields of `harnx info sessions --json`.** They are additive and zero without cohort streams. The one changeset is for the orphan sweep leaving a session created again.
- **Six findings from the automated reviews of this pull request were fixed in a second commit on the branch; six were deferred or declined.** The agent proposed the split and the developer approved it. Fixed:
  - a page of the subject listing must begin at the last subject listed, not just repeat one listed subject. The looser check accepted a page taken after the last listed subject was removed and another created before it, keeping the removed subject and leaving out the new one;
  - a `SESSIONS_` stream that is not a cohort's by name or subjects, but has a subject that reaches the session logs' (first token `slog`, `*` or `>`), marks the listing incomplete, and so does a first-entry subject of no minted prefix. A stream whose subjects are all elsewhere still keeps nothing back;
  - the session view reports no cohort log, and logs a warning, when the record's location can't be read, as the cluster and agent views do;
  - the stats tests compare the reported bytes with the stream's;
  - the sweep's broker tests are in both nextest broker groups.
- **Deferred from that review to the creation-switch work:** a session created after the orphan cascade's own record read losing its key's other state, which needs the creator to refuse a key that is being deleted; creating cohort streams with single-message deletion denied, since comparing that setting changes nothing while streams are created allowing it, and it may not be changeable on an existing stream; an explicit unreadable-location state in the manual cleanup's report; reading only the tail's number in the manual cleanup's probe.
- **Declined from that review:** counting a stray `SESSION_` stream into a cohort session's size, which only a stream the orphan sweep removes can cause; and finding a prefix that lost its entry 1 beside listed prefixes, which would take a listing of every entry.
- **Deferred to the creation-switch work:**
  - a settings-changed stream missing from the agent view;
  - re-validating a stream's configuration from the listing response;
  - a malformed tail subject failing the manual cleanup's probe;
  - an unreadable location shown as legacy in the cleanup report (it is now logged);
  - "named by N sessions" printed with zero streams;
  - a stream with some listed prefixes plus a prefix that lost its entry 1 not marking the listing incomplete;
  - rights for backend consumers on `SESSIONS_` streams, and worker delete and purge-by-filter on them, which the permission test does not exercise;
  - the invocation journal's own paging loop, which has the gap the subject listing had;
  - handing the periodic pass's records to the cohort pass, typed transient errors for the subject listing, and a counter for streams left by the stream batch limit, as planned.

### Learnings

- Equal page totals and a matching count of distinct subjects do not show that a paged listing is complete: one removal and one creation between two pages cancel out. Requesting each page one subject early and requiring it to begin at the last subject listed does, because any net shift before the offset moves where the page begins. Requiring only that the page repeat exactly one listed subject is not enough: when the last listed subject is removed and another created before it, the page begins at the subject before and still repeats just one.
- The session deletion cascade never purged a record it had not read, so a record written after the cascade's own read survives. What the sweep could delete was the record that existed at that read; refusing there, before the A2A fence, closes it. A session created after that read still loses its `SESSION_` stream, lease and other key-scoped state.
- A test of "the record appeared, so the sweep stopped" can pass on the sweep's early check and never reach the late one. The legacy sweep's new outcome needed a test that creates the record after the first check, by pausing the sweep at a broker request through a `mappings` rule.
- A count taken from the stream listing at the start of a pass is stale by the time a later listing is compared with it. A check that mixes the two flags a stream another deletion emptied in between.
- A counter that two causes feed makes the operator's message wrong as soon as one cause can occur without an error.
- nats-server sorts a stream's subjects by their bytes before it cuts a page of them (`jetstream_api.go`, 2.15.3), and only when the listing is paged; a `BTreeMap<String, _>` keeps the same order.
- `SESSIONS_` does not start with `SESSION_` (the eighth character differs), so the two stream-name prefixes never match the same stream.
- Rustqual's limits (300 lines of non-test code per file, 60 per function) moved code into new sibling modules in four of six tasks; plans for files near the limit should name the module to split into.
- Under load, two tests this branch does not touch failed once: `nats_worker::subagent_toolset::async_session::observation` reported `"unknown"` where it expects `"pending"`. They pass alone. Filed as #3358.
