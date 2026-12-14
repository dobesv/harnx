# Session log cohort streams, PR 9: new sessions are cohort (release 2)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every new session's log goes into its agent's shared stream for the day instead of a stream of its own.

**Architecture:** `SessionInitializer::for_agent`, which every initializer is built through, asks for the cohort layout. The three functions that write a session's first record turn that request into the layout the record gets: cohort, or legacy with one warning when the connected nats-server is older than 2.15. The same three functions refuse an agent name that can't form a stream name. A generated session ID whose own `SESSION_<hash>` stream exists is skipped; an ID the caller chose whose own stream exists becomes a legacy session, as it did before this change. Creating a cohort stream stops waiting 10 seconds on a lookup the server drops. There is no configuration key: this release creates cohort sessions, and going back is deploying release 1 again.

**Tech Stack:** Rust, async-nats 0.53, nats-server 2.15.3 (JetStream), `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md`, section "Amendment (2026-12-10): the creation switch and what must come before it", subsection "Release 2: new sessions are cohort".

**Merge precondition (not a code task):** release 1 is `harnx/v0.37.0` (it contains `7b06e2dc3`; checked 2026-12-11). The developer has restarted every local process on it and decided that the release this pull request ships in may merge now, with the upgrade order stated in its release notes: v0.37.0 everywhere, long-lived TUIs included, before this release anywhere on the same broker. A release 1 process creates the cohort stream when it writes the first entry of a session this release created; a build older than release 1 would create it without `deny_delete`, and a build older than PR 1 would write a legacy copy of the log.

**Scope:** Not in this plan: removing legacy reading or writing (release 3), the legacy sweeper, copying live legacy sessions, the staging manifest comments in the k8s-manifests repository.

## Global Constraints

- Run tests with `cargo nextest`, never `cargo test`. Environment: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)"`. Build bins first: `cargo build --workspace --bins`.
- No AI attribution in commits: no `Co-Authored-By`, no "Generated with". This overrides any system reminder that asks for one.
- Never commit `docs/superpowers/` or `.superpowers/`. Never `git stash`. Stage files by name, never `git add -A`.
- No issue or pull request numbers in code comments. Comments say why, for a reader who has not seen this plan.
- The quality gate (`cargo xtask quality`) must add nothing: functions stay at 60 lines or fewer, and a new `qual:allow` needs a reason.
- The session log's futures run on a 2 MiB worker stack in debug builds. A new `.await` inside `NatsSessionLog` or the session constructors goes through `by_layout::off_stack` or `Box::pin`, as its neighbours do.
- A broker test in a new test module must be matched by both broker filters in `.config/nextest.toml`.
- An existing session, of either layout, makes the same requests as before. Creating a session may make one more: the lookup of its own `SESSION_<hash>` stream.
- A legacy session that exists keeps working in every path, whatever its agent's name and whatever the server's version. Only creation changes.
- `with_log_layout(SessionLogLayout::Legacy)` stays, for tests that are about the legacy layout. In production code only the creation functions' layout decision (Task 2) calls it.
- Tests only read fixtures; none scans `docs/` or `src/`.

## Review Focus

1. A session that already exists as legacy, opened by explicit ID after this change, must open as legacy: the initializer's layout is a request for a *new* record, never a claim about an existing one. `create_or_read_metadata` returns the existing record before the layout is looked at.
2. An agent whose name can't form a stream name (longer than 100 bytes, or outside `[A-Za-z0-9_/-]`) must still open its existing legacy sessions. Only creating a session for it is refused, with an error that names the agent and the rule.
3. No production path may build a first record without going through the layout decision. Search for `SessionMetadata::new(` followed by a store `create` outside tests: exactly the three creation functions.
4. A server older than 2.15 must produce a legacy session that works end to end, and one warning per process, not one per session.
5. The lookup timeout in Task 1 must not turn a slow but healthy cluster into failures: every attempt is retried inside the unchanged 15-second window, and a request the server did answer is never repeated in a way that stores something twice.

---

### Task 1: Creating a cohort stream does not wait out a lookup the server drops

**What was found (spike, 2026-12-11, nats-server 2.15.3, three servers):** the unanswered request is `STREAM.INFO`, the lookup `get_or_create_stream` makes first, not the create. `STREAM.CREATE` was answered every time: for a new stream, for an equal create racing it, for an equal create later, and with error 10058 for a different configuration. The server source (`jsStreamInfoRequest`) says why: once the meta leader has accepted a create, only the stream's leader or its preferred replica answers a lookup, and until that replica has applied the assignment neither exists. A lookup that arrives in that gap, a few milliseconds wide, is answered by nobody, and async-nats waits its full 10-second request timeout. In the spike, 3 of 9 creators hit it in 2 rounds of 3.

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort.rs` (`open_or_create_stream`, `require_stream`)
- Test: `crates/harnx-runtime/src/nats_session_log/cohort_tests.rs`
- Docs: `docs/development/nats.md` (the list of server behaviours the log layer works around), `docs/nats/recovery.md` if it gives the 10-second figure

**Interfaces:**
- Produces, private to `cohort.rs`:

  ```rust
  /// How long one lookup or creation of a cohort stream waits for its answer.
  const STREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

  /// `js` with `STREAM_REQUEST_TIMEOUT` as its request timeout.
  fn with_short_requests(js: &Context) -> Context;
  ```

- `open_or_create_stream` and `require_stream` keep their signatures, their 15-second `RECOVERY_TIMEOUT` window and their error contexts. Each attempt inside `retry_until` is made on `with_short_requests(js)`. A timed-out attempt is retried like any other failure that is not stream-not-found; the next attempt's lookup is answered, because the stream has a leader by then.
- `stream_for_required_read` is unchanged: it makes one lookup and does not retry.
- Rejected, record in the code comment: sending the create first. The server re-proposes the stream's assignment to the meta group for every equal create, so every session start would become a write to the cluster's meta log. The lookup is a read.

- [ ] **Step 1: Write the failing test** in `cohort_tests.rs`, next to `first_entries_of_a_new_cohort_through_every_server_all_land`:

  ```rust
  /// Several handles creating one new cohort stream through different
  /// servers. The server drops a lookup that arrives while the stream is
  /// being assigned; none of the creators may wait out a full request timeout.
  #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
  async fn creators_of_a_new_cohort_stream_do_not_wait_out_a_dropped_lookup()
  ```

  Body: `spawn_nats_cluster()`; 4 rounds, each with a location in a stream no round used before (a distinct agent label per round, built with the helpers `cohort_test_support` already has); 9 connections, 3 per server, behind a `tokio::sync::Barrier`; each calls `cohort::open_or_create_stream(&js, &loc, cluster.len())` and returns its elapsed time. Assert every call is `Ok` and took less than 8 seconds (below async-nats's 10-second default, above three 2-second attempts).

- [ ] **Step 2: Run it five times and see it fail.** `cargo nextest run -p harnx-runtime --stress-count 5 -E 'test(creators_of_a_new_cohort_stream_do_not_wait_out_a_dropped_lookup)'`. Expected: most runs fail with a creator at about 10 s. If all five pass, raise the rounds until the failure shows before continuing.
- [ ] **Step 3: Implement `with_short_requests` and use it** in both functions. `Context::set_timeout` exists in async-nats 0.53 (`jetstream/context.rs`); clone the context, set the timeout, use the clone for the attempt.
- [ ] **Step 4: Run the test 20 times.** Same command with `--stress-count 20`. Expected: 20 passes. Then run `cargo nextest run -p harnx-runtime -E 'test(/cohort_tests|ensure_tests|cold_cohort_tests|append_recovery_tests/)'`.
- [ ] **Step 5: Docs.** One entry in `docs/development/nats.md`: what the server drops, when, and that the log layer bounds the wait at 2 s per attempt. Say that any other `STREAM.INFO` racing a stream's creation has the same gap and waits the client's full timeout.
- [ ] **Step 6: Commit.** `fix(runtime): don't wait ten seconds for a dropped lookup when creating a cohort stream`

---

### Task 2: The creation functions decide the layout

**Files:**
- Modify: `crates/harnx-runtime/src/session_log_layout.rs` (version check)
- Modify: `crates/harnx-runtime/src/nats_session_metadata/store.rs` or a new `store/creation.rs` (`creation_initializer`)
- Modify: `crates/harnx-runtime/src/nats_session_metadata/session_log.rs` (`record_cohort_location` no longer panics)
- Modify: `crates/harnx-runtime/src/nats_session/metadata.rs` (`create_or_read_metadata`, `prepare_and_create`)
- Modify: `crates/harnx-runtime/src/utils/session_name.rs` (`reserve_short_session_id`, `InvocationReservation`)
- Test: unit tests beside each; broker tests in `crates/harnx-runtime/tests/it/nats_session_creation.rs` and `crates/harnx-runtime/src/config/session_id_tests.rs`

This task does **not** change `for_agent`'s default. Its tests ask for the cohort layout with `with_log_layout(SessionLogLayout::Cohort)`, so the task is reviewable alone and the suite stays green.

**Interfaces:**
- Produces, in `session_log_layout.rs`:

  ```rust
  /// Whether a nats-server reporting `version` enforces the per-prefix
  /// append fence the cohort layout relies on: 2.15 or newer. A version
  /// that can't be read counts as too old, since a legacy session always works.
  pub(crate) fn cohort_logs_supported(version: &str) -> bool;
  ```

  Parse the leading `major.minor` (an optional `v` prefix, anything after the minor ignored). `"2.15.3"`, `"v2.15.0"`, `"2.16.0-preview.1"`, `"3.0.0"` are supported; `"2.14.9"`, `"2.11.6"`, `""`, `"dev"` are not.
- Produces, on `SessionMetadataStore`:

  ```rust
  /// The initializer a new session's first record is built from on this
  /// broker. A request for the cohort layout becomes the legacy layout,
  /// with one warning per process, when the connected server is too old;
  /// otherwise it is refused when the agent's name can't form a stream name.
  pub(crate) fn creation_initializer(&self, initializer: &SessionInitializer) -> Result<SessionInitializer>;
  ```

  - A legacy request is returned unchanged, whatever the agent name and server.
  - The server's version is `self.client.server_info().version`.
  - The warning is logged once per process (`std::sync::Once` or an `AtomicBool`), at `warn`, and names the server's version, 2.15 as the minimum, and that a later release requires it.
  - The refusal's message names the agent and carries `agent_label`'s own reason.
- `SessionMetadata::new` stays infallible and must not panic for any initializer: `record_cohort_location` stamps nothing when `CohortLocation::mint` fails. Its doc comment says a first record is built only from `creation_initializer`'s answer, which has already refused such a name. `validate_prospective_extensions` (`child_patch.rs`) calls `new` with an unresolved initializer and relies on this.
- `create_or_read_metadata`: an existing record is returned first, as today. Only when there is none does it call `store.creation_initializer(initializer)?`; the probe choice, `prepare` and the layout-unchanged check in `prepare_and_create` all use that answer.
- `create_or_read_metadata`, own stream present: when the resolved layout is cohort and the key's own `SESSION_<hash>` stream exists, the session is created as legacy (`initializer.with_log_layout(SessionLogLayout::Legacy)`), and the legacy rules then apply unchanged: an empty stream is adopted, a stream holding entries with no record is refused as today. This replaces the refusal `a_cohort_claim_over_an_empty_session_stream_is_refused` pins. Why: reading a session that has no record yet creates an empty `SESSION_<hash>` stream (`load_events_async` on a missing key does it, in this release and in v0.37.0), so refusing would make a name unusable until the hourly sweep, for anyone who looked at it before creating it. The invariant holds either way: a cohort record is never written for a key whose own stream exists. Say this in the comment that replaces the one at the `SessionLogLayout::Cohort` arm of the probe.
- `reserve_short_session_id` keeps its signature and delegates to a private `reserve_short_session_id_from(store, initializer, first_second: u64)` so a test can fix the first candidate. It resolves the initializer once. For a cohort session, a candidate whose own stream exists (`NatsSessionLog::new(store.jetstream().clone(), initializer.session_key(&candidate)).own_stream_exists()`) is skipped like a taken ID.
- `reserve_invocation_session_id_with_initializer`: the prepared initializer is resolved once, right after `prepare` succeeds (so a replay that finds its own record never reaches the label check). For a cohort session, a vacant candidate whose own stream exists is treated as `Occupied`.

- [ ] **Step 1: Unit tests for `cohort_logs_supported`** with the eight versions above. Run, see them fail to compile, implement, see them pass.
- [ ] **Step 2: Unit tests for `SessionMetadata::new` with a name that can't form a stream name** (101 bytes of `a`, and `"bad.name"`) and a cohort request: no panic, no `dev.harnx.session_log` extension. Update the existing `session_log.rs` tests that expect `with_log_layout` to be the only gate.
- [ ] **Step 3: Broker tests for `creation_initializer`** on a real 2.15.3 server: a cohort request for `"alpha"` stays cohort; for a 101-byte name it is an error naming the agent; a legacy request for the same name is `Ok`.
- [ ] **Step 4: A test of the old-server branch.** The decision is a pure function of (requested layout, server version, agent name): extract it as `fn creation_layout(requested: SessionLogLayout, server_version: &str, agent: Option<&str>) -> Result<SessionLogLayout>` beside `creation_initializer`, and test `("2.14.9", Cohort, "alpha") -> Legacy`, `("2.14.9", Cohort, <101 bytes>) -> Legacy` (an old server never refuses a name), `("2.15.3", Cohort, <101 bytes>) -> Err`.
- [ ] **Step 5: Broker tests for the three creation functions**, each asking for cohort explicitly:
  - `create_or_read_session_metadata` for an ID that exists as a legacy session returns `Existing` with no location, though the initializer asks for cohort.
  - `create_or_read_session_metadata` for a new ID and a 101-byte agent is an error; nothing is written at the record's key.
  - `reserve_short_session_id_from(.., first_second)` with a `SESSION_<hash>` stream pre-created for the first candidate returns the second candidate, and its record names a cohort location.
  - `reserve_invocation_session_id` with a `SESSION_<hash>` stream pre-created for the candidate of `started_at_ms` returns the next candidate; a replay of the same invocation returns that same ID.
  - A legacy request with the same pre-created stream takes the first candidate, as today.
  - `create_or_read_session_metadata` asking for cohort, for a new ID whose empty `SESSION_<hash>` stream exists, returns `Created` with no location; no `SESSIONS_` stream exists afterwards; entry 1 appended through `NatsSessionLog` lands in the `SESSION_<hash>` stream. Rename `a_cohort_claim_over_an_empty_session_stream_is_refused` (`tests/it/nats_session/metadata_claim.rs`) to `a_claim_over_an_empty_session_stream_creates_a_legacy_session` and rewrite its first half to this.
  - The same call when that stream holds one entry and no record exists is refused with "no canonical metadata", and writes no record.
- [ ] **Step 6: The creator race.** In `tests/it/nats_session_creation.rs`:

  ```rust
  /// A creator asking for the legacy layout and one asking for the cohort
  /// layout claim the same new ID at once. One record exists afterwards,
  /// both creators got it, and both logs live where it says.
  async fn a_legacy_and_a_cohort_creator_racing_for_one_id_share_one_record()
  ```

  20 rounds, a fresh ID each: two `create_or_read_session_metadata` calls behind a `Barrier`, one initializer per layout. Assert: exactly one `Created` and one `Existing`; both carry the same revision and location; a `NatsSessionLog::new_with_replicas` for the key appends entry 1 and a second handle reads it back; when the record is cohort, `own_stream_exists()` is false after the append. Assert over the 20 rounds that each layout won at least once; if one never wins, stagger the starts by alternating which task is spawned first.
- [ ] **Step 7: Implement**, in the order of the interfaces above. Run each step's tests as it goes green.
- [ ] **Step 8: Run** `cargo nextest run -p harnx-runtime -E 'test(/session_name|session_id_tests|nats_session_creation|nats_session_metadata|child_metadata/)'` and the quality gate.
- [ ] **Step 9: Commit.** `feat(runtime): decide a new session's log layout where its record is created`

---

### Task 3: New sessions ask for the cohort layout

**What was measured (2026-12-11):** with `for_agent` asking for cohort and nothing else changed, 85 of 7,738 affected tests fail and 3 never finish. Each was read against the code. None is a confirmed product fault: every one opens, deletes, purges or counts requests on `SESSION_<hash>` itself, injects a fault keyed on that stream's API subjects, or (2 tests) hits the label panic Task 2 removes. Tasks 3 to 6 fix them. Until Task 6 is committed the suite is expected to be red in exactly the tests those tasks list.

**Rules for every test changed in Tasks 3 to 6:**

- **Legacy-only** (the test is about something only a per-session stream has: single-message deletion, a stream deleted and created again under an unchanged record, a mapping on that stream's API subjects): pin the layout with `.with_log_layout(SessionLogLayout::Legacy)` at the place the task names. Never pin in a fixture shared with tests that pass on the default layout, unless the task says to: a pin there silently takes cohort coverage away from them.
- **Either layout** (the behavior applies to every session and only a helper hard-codes the legacy stream): make the helper find the log through the record (`session_log_location(&record.metadata)`, `nats_session_log::location::resolve`, `cohort_layout_support::location_of_session`, `cohort_test_support::location_in`), and leave the test on the default layout. Entry numbers of a cohort log equal the stream sequences the legacy test used, so numeric expectations usually stand.
- A fault injected into a cohort read uses a code the reader does not retry (10999, as `tests/it/nats_observer/cohort.rs` does). Error 503 with code 10008 is retried for 15 seconds by every cohort leader read.
- A cohort stream refuses single-message deletion (`deny_delete`). A test that needs a hole in the middle of a log is legacy-only.
- No test waits without a bound: a responder loop's `sub.next()` goes inside a `tokio::time::timeout`.
- If a test still fails after the named fix and the cause is how the product treats a cohort session, stop and report it with the evidence. Do not weaken the assertion and do not pin legacy to get past it.
- Do not change production code in Tasks 4 to 6, with the one exception Task 4 names.

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_metadata/initializer.rs` (`for_agent`, the comments on `log_layout` and `with_log_layout`)
- Modify: `crates/harnx-tui/src/remote_session.rs` (the comment above `for_agent` in the reload path, near line 111)
- Modify: `crates/harnx-runtime/src/nats_session_metadata/session_log.rs` (tests), `crates/harnx-runtime/tests/it/nats_session/metadata_claim.rs`, `tests/it/nats_session.rs`, `tests/it/nats_session_agent_identity.rs`, `tests/it/nats_session_creation.rs`
- Modify: `crates/harnx-runtime/src/nats_session/cohort_layout_support.rs`, `nats_session_log/cohort_test_support.rs` (drop `with_log_layout(Cohort)` where it is now the default; keep it where a test's point is that it asked for cohort)

**Interfaces:**
- `SessionInitializer::for_agent` sets `log_layout: SessionLogLayout::Cohort`. Its doc comment says the layout is a request that the creation functions resolve (Task 2).
- `with_log_layout` keeps its signature. Its comment says it exists for tests of the legacy layout while legacy sessions exist.

- [ ] **Step 1: Flip `for_agent`** and update the three comments.
- [ ] **Step 2: `session_log.rs` tests.** `legacy_is_the_default_and_records_nothing` becomes two tests: `cohort_is_the_default_and_records_a_location` (a `SessionInitializer::named("alpha", ..)` record carries a location whose label is `alpha`) and `a_legacy_request_records_nothing` (explicit pin). `a_legacy_record_has_no_log_to_close`: explicit pin where its record is built (line 347).
- [ ] **Step 3: `metadata_claim.rs`.** `a_legacy_claim_ignores_orphaned_cohort_entries`: explicit legacy pin at its initializer (line 484). The second half of the test Task 2 renamed (line 568) uses the pinned legacy initializer only if it still needs one after Task 2's rewrite; the helper `initializer()` at line 173 stays unpinned.
- [ ] **Step 4: The two tests that used to panic.** `nats_session::metadata_creation_failure_leaves_the_transcript_empty` (agent `""`) and `nats_session_agent_identity::reserved_inline_name_cannot_create_a_named_session` (agent `"%%"`). Read what each meant to prove. If the failure it wants comes later than the label check, give it a legacy pin so it still reaches that failure, and add an assertion in one of them (or a neighbour) that the unpinned call is refused with the label error naming the agent. Neither may pass only because some error happened.
- [ ] **Step 5: `nats_session_creation.rs`.**
  - `empty_legacy_stream_survives_metadata_write_failure_and_retry` needs no pin after Task 2 (the retry creates a legacy session over the empty stream). Confirm it passes unchanged; if not, stop and report.
  - `explicit_session_metadata_write_failure_does_not_create_a_stream`: after the retry, assert the log exists where the record says (line 96 expects `SESSION_<hash>`); `assert_no_stream` also asserts no `SESSIONS_` stream and no entries exist after the failed attempt.
  - `concurrent_explicit_creators_share_one_metadata_record_and_stream`: assert no `SESSION_` stream, one record with one location, and keep the final "both creators' entries are in one log" check (2 entries read back through a fresh handle). That check never ran in the measurement; it must pass.
- [ ] **Step 6: Run** `cargo nextest run -p harnx-runtime -E 'test(/session_log::tests|metadata_claim|metadata_creation_failure|nats_session_agent_identity|nats_session_creation|cohort_layout|cohort_tests/)'`. Expected: all pass.
- [ ] **Step 7: Commit.** `feat(runtime): store new sessions' logs in shared cohort streams`

---

### Task 4: Runtime unit tests that assumed a stream per session

All in `crates/harnx-runtime/src/`. Apply Task 3's rules. 26 tests.

| Tests | Kind | Cause | Fix |
|---|---|---|---|
| `nats_session::interrupt_tests::{prompt_append_fails_closed_on_unreadable_admission_history, the_interrupt_watch_reads_nothing_below_the_prompt}` | either | `plant_undecodable_entry` (`interrupt_tests.rs:178`) publishes on the legacy subject | publish on `location_of_session(&session).entry_subject(n)` when the session has a location |
| `observed::tests::cancel::{observed_session_cancel_pinned_ignores_unreadable_long_prefix, …_unpinned_ignores_unreadable_long_prefix, …_conflict_reads_only_newer_suffix_and_reuses_id, …_conflict_terminal_with_nonuser_suffix_is_idle, …_conflict_folds_terminal_across_bounded_windows, observed_prompt_cancel_uncompacted_conflict_advances_suffix_and_recognizes_own_receipt}` | either | `ReadGate` (`cancel.rs:51`) expects every `STREAM.MSG.GET` to carry `seq`; cohort reads send `last_by_subj`, the gate task panics and stops answering | the gate takes the entry number from `seq` or, for a cohort read, from the requested subject with `CohortLocation::entry_number`, as `TailGate` in `cohort_layout_support.rs:178` does |
| `cancel::observed_session_cancel_rejects_recreated_stream_for_explicit_and_handle_pins`; `cancel::observed_session_cancel_fences_physical_tail_after_last_row_deleted`; `observed::tests::{observed_append_uses_physical_tail_after_last_row_deleted, observed_interrupt_without_actor_cut_handles_idle_and_deleted_tail, first_receipt_pins_created_stream_and_follow_rejects_recreation}`; `child_repair::bounded_follow_repairs_lost_child_progress_once_within_watched_prompt_terminal` | legacy-only | delete the stream or single messages | a legacy variant of `test_support::session_with_log` (`nats_session.rs:2613`, initializer at 2623) used by these six only; the shared `fixture()` at `observed/tests.rs:20` stays on the default |
| `compaction_request::observed::tests::{nats_observed_compaction_conflict_rechecks_completed_tail, …_rechecks_pending_tail, nats_observed_compaction_retries_stale_tail_and_announces_committed_sequence}` | legacy-only | `tap_appends` listens on the legacy log subject and asserts `Nats-Expected-Last-Sequence` | pin legacy in this file's `fixture` (line 16). The whole file becomes the legacy twin; `tests/cohort.rs` beside it holds the cohort twins, which pass |
| `nats_worker::daemon_session_exec::attention_tests::an_interrupted_turn_records_no_error_entry` | either | the fixture makes the transcript exist with a creating read (`daemon_session_exec.rs:1366`), which creates a legacy stream and never a cohort one | append a real first entry (a prompt) instead of the creating read |
| `nats_worker::tests::nested_subagent_prompt_returns_final_message_over_nats` | either | asserts `get_stream(SESSION_<child>)` (`nats_worker/tests.rs:1508`) | assert the child's record names a location and its log loads; drop the stream lookup |
| `observation::tests::{joined_tests::unrelated_observer_rejects_invocation_content_substituted_for_joined_content, lifecycle_tests::retained_or_missing_original_and_gaps_never_substitute_a_compaction_copy_or_later_result, progress_tests::content_mismatch_cannot_be_replaced_by_a_later_correct_copy_or_terminal, recheck_tests::purged_original_after_cached_pending_snapshot_cannot_be_repaired, watcher_tests::bind_time_evidence_gap_announces_nothing, watcher_tests::mid_run_evidence_gap_stops_the_watcher_without_a_terminal}` | legacy-only | each deletes one message from the child's `SESSION_<hash>` | the child's layout is chosen in product code (`SubagentSessionRoute::session_config`, `subagent_toolset.rs:120`). First try: a legacy variant of the observation `Fixture` that creates the child's record before the send, with `create_or_read_session_metadata` and a legacy-pinned `SessionInitializer::named(agent, ..)`. If a test then fails because the send no longer created the child, use the one allowed production change instead: a `#[cfg(test)]` field on `SubagentSessionRoute` holding an optional layout that `session_config` applies, set only by the fixture |
| `observation::tests::progress_tests::wait_spanning_compaction_returns_completed` | either | `LogReads` (`progress_tests.rs:130`) counts only requests naming the legacy stream | count requests naming the stream the child's record resolves to |

- [ ] **Step 1: Apply the fixes**, one row at a time, running the row's tests after each.
- [ ] **Step 2: Add two cohort twins** the measurement showed missing, beside the legacy tests they mirror, using `cohort_layout_support`'s `re_create()`:
  - `follow_observed_prompt` refuses a session created again after the first receipt (twin of `first_receipt_pins_created_stream_and_follow_rejects_recreation`).
  - child progress is repaired once within the watched prompt's terminal, without deleting messages (twin of `bounded_follow_repairs_lost_child_progress_once_…`; drop the retention-gap half).
- [ ] **Step 3: Run** `cargo nextest run -p harnx-runtime -E 'test(/nats_session::(observed|compaction_request|interrupt_tests)|async_session::observation|attention_tests|nested_subagent_prompt/)'`. Expected: all pass. Run the six formerly 20-to-30-second tests once more and confirm each finishes in under 10 seconds.
- [ ] **Step 4: Commit.** `test(runtime): make session fixtures follow the log's recorded location`

---

### Task 5: Runtime integration, statistics and cleanup tests

`crates/harnx-runtime/tests/it/`, `crates/harnx-runtime/src/{session_stats,script_usage,nats_admin}`, `crates/harnx/tests/it/session_stats_cli_e2e.rs`. Apply Task 3's rules. 27 tests (the nine Task 3 already fixed are not repeated).

| Tests | Kind | Cause | Fix |
|---|---|---|---|
| `nats_observer::{nats_observer_read_error_and_cancel_do_not_advance_or_spawn_work, nats_observer_recreation_during_fetch_rejects_staged_batch, nats_observer_caps_physical_work_even_for_all_holes, nats_observer_decode_error_discards_partial_page_and_retry_keeps_holes, nats_observer_empty_stream_adoption_and_known_disappearance, nats_observer_holes_purge_and_distinct_scanned_record_positions, nats_observer_rejects_same_sequence_stream_recreation, nats_observer_subscribes_before_cut_and_catches_append_during_attachment}` | legacy-only | `Fixture::metadata()` (`nats_observer.rs:48`) builds the record; the tests map `SESSION_<hash>` API subjects, delete and purge that stream. The first two never finished: their responder waits on a mapped subject no cohort read uses | pin legacy at line 48 (this file is the legacy twin of `nats_observer/cohort.rs`); wrap `sub.next()` at lines 309 and 357 in a 30-second timeout that fails the test |
| `session_stats::nats_tests::{nats_cluster_stats_snapshot_requests_scale_with_pages_not_sessions, nats_public_collectors_report_cluster_agent_and_session, nats_session_stats_detail_reports_targeted_facts, nats_cluster_and_agent_stats_report_cohort_streams}` | legacy-only | `seed_session` (`nats_tests.rs:37`) is the legacy seed; cohort sessions are reported in separate fields on purpose | pin at line 37 |
| `session_stats::tests::snapshot_joins_read_the_cohort_stream_a_record_names` | legacy-only | the record named `legacy` (`tests.rs:1001`) | pin there |
| `harnx::it session_stats_cli_e2e::cli_info_sessions_agent_and_session_scopes` | legacy-only | `seed_session` (line 217) and the inline seed (line 231) write a record and make a `SESSION_` stream by hand | pin both |
| `nats_manual_session_cleanup::{deletes_stale_keeps_fresh_and_leases_and_leaves_orphans_and_marker_alone, dry_run_previews_bounded_selections_without_writes}` | legacy-only | same hand-made stream (`seed_stale_session`, line 104; inline seed, line 118) | pin both |
| `nats_admin::canonical_deletion_tests::canonical_metadata_is_purged_after_the_transcript_in_both_orders` | legacy-only | intercepts `STREAM.DELETE.SESSION_` | pin at line 24; the cohort case is `cohort_deletion_tests::the_record_is_closed_while_the_prefix_is_purged` |
| `nats_session_delete::{retention_gc_reselects_partially_deleted_session_without_activity_or_transcript, session_delete_keeps_owner_on_plan_cleanup_failure_and_can_retry}` | legacy-only | `PlanCleanupFailure::seed` (line 360) backdates `created_at` after the location is minted and asserts the legacy partial state | pin at line 360 |
| `nats_fixed_admission::edges::deleted_or_purged_transcript_is_not_empty_admission_and_never_recreated` | legacy-only | purges and deletes `SESSION_` (`edges.rs:108`) | a legacy variant of `open` (`nats_fixed_admission.rs:42`) for this test only |
| `script_usage::nats_tests::nats_script_usage_counts_an_unreadable_session` | either | `corrupt_log` (line 145) publishes on the legacy subject | publish on the location's `entry_subject(n)` |
| `script_usage::nats_tests::nats_script_usage_skips_sessions_created_after_until` | either | changes `created_at` after the location is minted (line 227), so the location no longer matches its record | mint the location again for the new time (`cohort_test_support::with_location`) |
| `nats_tool_provider::tool_round::no_middleware::no_middleware_round_log_reads_do_not_scale_with_history` | either | the request counter matches only the `SESSION_` name (`no_middleware.rs:40`) | count requests naming the record's stream. A cohort append also reads the tail, so measure the short- and long-history counts and assert what the test is for: the long-history count equals the short-history count. Keep an absolute ceiling, stated in a comment with its breakdown |
| `interruption::one_tool_round_adds_bounded_stream_entries_and_no_control_plane_keys` | either | counts messages on `SESSION_` (`interruption/mod.rs:771`) | count the session's entries (last entry number under the location) |
| `nats_worker::activation_size_failure::{pre_turn_size_error_skips_retry_budget, size_error_terminates_even_when_diagnostic_cannot_fit}` | either | set `max_message_size` on `SESSION_` (`activation_size_failure.rs:159`, `in_turn.rs:9`) | set it on the record's stream (one session in the test). Check the expected text ("JetStream did not ack…") against what a cohort append reports for an oversized entry; if the product reports something a user could not act on, stop and report |
| `nats_worker::experiments::experiment_post_control_metadata_read_failure_stops_listener_releases_lease_and_recovers` | unsure | the test restores the purged record with `SessionMetadata::new` (`experiments.rs:491`), which for a cohort session mints a new log: the session is created again mid-turn and the prompt stays in the old log | restore the record's original bytes (read before the purge, put back as read). If it then passes in its usual time, done. If it still fails, stop and report: that would be a product finding |

- [ ] **Step 1: Apply the fixes**, one row at a time, running the row's tests after each. Give the two formerly hung tests a Bash timeout of 5 minutes when running them.
- [ ] **Step 2: Add the cohort check the measurement showed missing:** `nats_cluster_stats_snapshot_requests_scale_with_pages_not_sessions` gets a cohort twin in `session_stats/nats_tests.rs` (seed N cohort sessions of one agent and day through `cohort_test_support`; assert the snapshot's request count does not grow with N: equal counts for N = 3 and N = 30).
- [ ] **Step 3: Run** `cargo nextest run -p harnx-runtime -p harnx -E 'test(/nats_observer|session_stats|script_usage|canonical_deletion|nats_manual_session_cleanup|nats_session_delete|nats_fixed_admission|no_middleware|interruption::one_tool_round|activation_size_failure|experiments::/)'`. Expected: all pass, none slower than before the flip by more than a few seconds.
- [ ] **Step 4: Commit.** `test(runtime): pin legacy-layout tests and measure the rest on the recorded log`

---

### Task 6: harnx-serve tests

`crates/harnx-serve/src/` and `crates/harnx-serve/tests/it/`. Apply Task 3's rules. 26 tests. No harnx-serve test names a layout today. Do not pin in `test_support.rs::seed_nats_session` (line 237): about 15 modules use it and pass on the default layout.

| Tests | Kind | Cause | Fix |
|---|---|---|---|
| `ag_ui_remote_follow::tests::coverage::{remote_nats_interrupt_gives_up_after_five_consecutive_read_failures, remote_nats_interrupt_retries_transient_read_failures_and_finds_cancel, remote_nats_interrupt_successful_poll_resets_consecutive_failure_count}` | either | the fault rule fails `STREAM.INFO.*` only (`coverage.rs:152`); a cohort cut makes no such request. The first never finished: nothing fails, so the poll runs forever, and the test has no timeout | key the fault on the read a cohort cut makes (`STREAM.MSG.GET.<location's stream>`, `last_by_subj` under the location's entries filter), with code 10999; wrap the first test's wait in a timeout like its siblings' |
| `ag_ui_remote_follow::output::tests::{remote_nats_refresh_marker_read_failure_falls_back_to_previous_cut_and_marker, …_without_previous_source_is_an_error}` | either | the fault matches a `MSG.GET` payload with `seq` (`output/tests.rs:85`) | match `seq` or the entry's subject; code 10999 |
| `nats_sse_read_gate::{http_nonempty_transcript_zero_gets_and_read_unread_gate, http_purged_tail_metadata_gate_zero_gets}` | either | the tap is `STREAM.MSG.GET.SESSION_<hash>` (`nats_sse_read_gate.rs:76`) and the helpers use the legacy stream | tap the record's stream. Attaching to a cohort session costs one tail read by design (`SessionObserver::attach`); assert exactly that one read at attach and none while following, and say why in a comment. "Purged tail" for a cohort session is a filtered purge of its subjects |
| `nats_sse_read_gate::http_deleted_tail_metadata_gate_zero_gets` | legacy-only | deletes single messages | pin legacy for this test |
| `ag_ui_rpc::interaction::recorded::tests::recorded_query_keeps_single_pass_first_answer_and_refetches_only_matching_payloads` | either | the counter subscribes to `MSG.GET.SESSION_<hash>` and reads `seq` (`recorded/tests.rs:118`) | subscribe to the record's stream and take the entry number from the requested subject; `[34,37]` should stand |
| `recorded::tests::recorded_query_missing_source_and_recreated_incarnation_fail_instead_of_omitting_answer`; `ag_ui_local::refresh::tests::coverage::local_nats_build_rejects_recreated_stream_before_response`; `ag_ui_remote_follow::tests::remote_attach_does_not_adopt_subscriptions_prompt_from_recreated_stream`; `session_actor::history::incarnation_tests::nats_stream_recreation_without_metadata_change_retires_actor` | legacy-only | delete a message or the stream, then append again | pin legacy per test (through a parameter on the module's fixture, not by changing its default) |
| `session_actor::history::incarnation_tests::nats_confirmed_stream_absence_retires_actor_without_aborting_active_run` | either | only the trigger is legacy (`delete_stream`, line 145) | trigger the absence with `harnx_runtime::nats_admin::delete_remote_session` |
| `access_sessions::incarnation::{access_nats_recreated_session_never_returns_previous_owner_pending_state, access_nats_prompted_run_after_recreation_reaches_new_incarnation}` | either | `recreate_for_bob` deletes the legacy stream before purging the record (`incarnation.rs:139`) | delete with `harnx_runtime::nats_admin::delete_remote_session`, then create again |
| `snapshot_source::tests::failures::{advisory_prefix_refresh_and_fallback_exclude_advanced_tail, candidate_preflight_failure_selects_previous_validated_source_before_event, mid_array_source_loss_aborts_body_without_snapshot_or_success_terminal, pre_response_preflight_failure_and_pre_event_fallback_keep_existing_cut, source_loss_after_response_return_before_first_poll_is_body_failure}`; `snapshot_source::tests::dedup::nats_contains_message_id_propagates_matching_group_refetch_failure`; `snapshot_source::tests::interactions::pending_interaction_fetch_and_stream_identity_failures_are_not_skipped`; `local_events::tests::{nats_legacy_attachments_missing_record_emits_nothing, nats_legacy_interaction_missing_request_emits_nothing_not_null}`; `session_actor::snapshot::tests::local_refresh::interaction::nats_local_interaction_read_error_does_not_clear_card_or_end_stream` | legacy-only as written | each fixture's `delete(seq)` removes one message from the middle of the log (`snapshot_source/tests/fixture.rs:55`, `local_events/tests.rs:60`, `local_refresh.rs:126`), which a cohort stream refuses | give each of these three fixtures a legacy constructor used by the listed tests only. For the "source loss" cases in `failures`, add one cohort twin, `cohort_source_loss_after_response_return_is_body_failure`: lose the log with `delete_remote_session` and assert the same body failure. `advisory_prefix…`'s `retained_tail == 5` assertion exists only for legacy |

- [ ] **Step 1: Apply the fixes**, one row at a time, running the row's tests after each. Run the formerly hung test with a Bash timeout of 5 minutes.
- [ ] **Step 2: Run** `cargo nextest run -p harnx-serve`. Expected: all pass.
- [ ] **Step 3: Run the whole affected set once**, in the background, as the measurement did: `cargo build --workspace --bins`, then `cargo nextest run $(cargo xtask affected --base 7b06e2dc3754dcd2f7d3c6bd3208b85035f64029) --no-fail-fast` with output to a file. Expected: no failure among the 88 tests of Tasks 3 to 6, and no test running longer than 5 minutes. Report any other failure with its output; do not fix a failure outside this task's files.
- [ ] **Step 4: Commit.** `test(serve): make session fixtures follow the log's recorded location`

---

### Task 7: The permission sample covers both sweeps and cohort streams

**Files:**
- Modify: `crates/harnx-a2a-server/tests/it/operations/nats-permissions.conf`
- Modify: `crates/harnx-a2a-server/tests/it/operations/permissions.md`
- Modify: `crates/harnx-a2a-server/tests/it/operations/permissions.rs`
- Docs: `docs/a2a-operations.md` (the permission section near line 197)

**Interfaces:**
- The worker principal gains `"$JS.API.STREAM.LIST"`, with a comment that the hourly sweeps list streams by name prefix for both layouts. The backend principal does not get it: nothing there lists streams.
- No other subject changes. The worker already has `$JS.API.CONSUMER.>`, `STREAM.DELETE.*` and `STREAM.PURGE.*`; the backend has `slog.>` and no `STREAM.DELETE.*`.

- [ ] **Step 1: Extend the worker flow** (`worker_permissions_flow` or a new test beside `restricted_worker_can_purge_session_resources_and_preserve_sibling`) with, on a `SESSIONS_<date>_<label>` stream holding two sessions' entries:
  - `harnx_runtime::session_stream_orphans::list_orphan_session_streams` succeeds (it lists streams the way both sweeps do; a hand-written `STREAM.LIST` request would not prove the product's call is allowed);
  - a filtered purge of one session's subjects (`slog.<date>.<label>.<storage key>.>`) removes its entries and leaves the other's. `purge_cohort_log` is crate-private, so make the JetStream call directly, as the existing cohort flow in this file does;
  - a follower on the remaining session reads its entries (consumer create on the shared stream);
  - deleting the stream once it is empty succeeds.
- [ ] **Step 2: Extend the backend flow:** `STREAM.LIST` and `STREAM.DELETE.SESSIONS_…` are permission violations (`expect_permissions_violation`).
- [ ] **Step 3: Run, see the listing fail** with a permissions violation, add the subject to the sample, see it pass. `cargo nextest run -p harnx-a2a-server -E 'test(/operations::permissions/)'`.
- [ ] **Step 4: Update `permissions.md` and `docs/a2a-operations.md`** to list `STREAM.LIST` for the worker and say what uses it.
- [ ] **Step 5: Commit.** `test(a2a): cover cohort streams and stream listing in the NATS permission sample`

---

### Task 8: Cache size, documentation, operator notes and the changeset

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/location.rs` (`CACHE_CAPACITY`)
- Modify: `docs/nats/storage.md`, `docs/nats/setup.md`, `docs/deployment/overview.md`, `docs/development/sessions.md`, `docs/development/identity-and-storage.md`, `docs/nats/retention.md`, `docs/cli/storage.md`, `docs/a2a-operations.md`; `crates/harnx-worker/README.md` and `crates/harnx-serve/docs/identity.md` where they describe one stream per session
- Create: `.changeset/session-logs-in-cohort-streams.md`

**Interfaces:**
- `CACHE_CAPACITY` goes from 4096 to 16384. The cache is keyed by server and storage key, so on a three-server cluster one session can hold three entries, and every operation on a cohort session whose entry was evicted costs a record read. An entry is a storage key and a location, about 300 bytes; 16384 of them are about 5 MB. Say this in the constant's comment.

- [ ] **Step 1: Cache size** and its comment. No test: the eviction tests take the capacity as a parameter.
- [ ] **Step 2: `docs/nats/storage.md`:** replace "no configuration creates cohort sessions yet" with what is true now: new sessions are cohort, existing legacy sessions stay where they are until they expire, and both layouts are read, written, deleted, swept and reported. Add a section "Upgrading to shared session streams" for operators:
  - every process must run v0.37.0 before any process runs this release, long-lived TUIs included, and why (`deny_delete`, and what an older build does);
  - how to check: `nats stream ls` shows `SESSIONS_<date>_<label>` streams appearing and the `SESSION_` count falling as sessions expire;
  - a `SESSIONS_` stream reported as "not ours" because it allows single-message deletion is fixed with `nats stream edit <stream> --deny-delete`, and the setting can't be turned off again;
  - going back is deploying the previous release, which keeps reading and writing the cohort sessions that exist;
  - the worker's NATS user needs `$JS.API.STREAM.LIST`.
- [ ] **Step 2b: What the reports show for the new layout.** Where `docs/cli/storage.md` (or the page that documents `harnx info sessions` and `harnx delete expired-sessions`) describes "largest sessions" and the cleanup preview's byte count, say what is true for sessions in shared streams: they are not in the largest-sessions list, and the cleanup preview counts their entries and reports 0 stream bytes, because a shared stream's bytes can't be attributed to one session without reading it. If the page already says so, leave it.
- [ ] **Step 3: Server version.** `docs/nats/setup.md` and `docs/deployment/overview.md` say nats-server 2.15 or newer; on 2.11 to 2.14 harnx still runs, warns once per process and keeps creating one stream per session, which a later release removes. `docs/development/sessions.md` describes the creation functions' decision (Task 2) in the paragraph on where a session's log lives.
- [ ] **Step 4: Sweep the other documents** for statements that a session has its own stream, or that nothing creates cohort sessions, and correct each. `grep -rn -i "SESSION_<hash>\|one stream per session\|per-session stream\|creates cohort" docs crates/*/README.md crates/*/docs` is the starting list; read each hit.
- [ ] **Step 5: Changeset** `.changeset/session-logs-in-cohort-streams.md`, in the format `docs/development/releases.md` gives, a minor change for `harnx`:
  - new sessions keep their log in a stream shared by their agent's sessions of the same UTC day, so a broker holds a few streams per agent per day instead of one per session;
  - existing sessions are unchanged and expire as before;
  - needs nats-server 2.15 or newer for the new layout (older servers keep the old one, with a warning);
  - upgrade order, as its own paragraph so it reads as a requirement in the release notes: v0.37.0 must run in every process that uses the broker, long-lived TUIs included, before any process is updated to this release; a process older than v0.37.0 that meets a session this release created can create its shared stream wrongly or write a second copy of its log;
  - the worker's NATS user needs `$JS.API.STREAM.LIST`.
- [ ] **Step 6: Run** `python3 scripts/check_changesets.py` and the documentation tests the changed pages feed (`cargo xtask affected` selects them).
- [ ] **Step 7: Commit.** `docs: describe shared session streams and how to upgrade to them`

---

## After the tasks

The whole-branch review, an independent review (`gemini-4-neon` plus a parallel `openai-responses` run: this change is concurrency and data layout), the full verification pipeline with the stress list extended by this plan's timing-sensitive tests (`creators_of_a_new_cohort_stream`, `a_legacy_and_a_cohort_creator_racing`), knowledge reconciliation, then the squash. Stop for approval before publishing this plan or pushing.

## Decisions and learnings

Written from the working session that executed this plan, its execution ledger, the task reviews, the whole-branch review and two independent reviews (Gemini and OpenAI through Open Code Review), and the branch's commits.

### Decisions

- **No feature flag; the release decides the layout.** A creation switch was planned and dropped before this plan. The developer decided: updating an environment variable and updating harnx cost them about the same, so a binary creates the layout its release creates, and v0.37.0 is rolled out everywhere first. The release notes carry the order.
- **A cohort request for an ID whose own `SESSION_<hash>` stream exists creates a legacy session.** The alternative was the previous release's refusal. The agent decided, and told the developer: reading a session that doesn't exist yet creates an empty stream, so with cohort as the default the refusal would turn an ordinary state into an error. The caller's legacy rules apply unchanged: `NatsSession::new` adopts an empty stream and refuses one with entries; `create_or_read_session_metadata` reports it orphaned, as it does for a legacy request.
- **The window between a creator's probe and its record is closed for processes on this release, after the pull request's review.** The plan left it open: a reader that creates the own stream in that window left a cohort record beside a legacy stream, and the developer had accepted that race when the hardening work found it. Two review bots rated it high once creation made it reachable by default, and the developer said to fix it. Each side now checks the other again after its own write: the record creator looks for the own stream after writing its record and, if one exists, rewrites its record to legacy; the stream creator reads the record again after creating and removes its empty stream if the record is cohort. The first version had the record creator delete the stray stream. A reviewer showed that an acknowledged entry could be lost between the lookup and the delete, that a stream holding messages stayed split for good, and that the A2A backend role may not delete streams, so the agent changed it to the rewrite. Still open, and listed in `docs/development/sessions.md`: a stream creator on v0.37.0; a record write whose acknowledgement was lost; a stream creator that may not delete streams; an entry appended to the stray stream in the one round trip before its delete; an entry 1 written under the cohort prefix by a process that read the record between its write and the rewrite.
- **Lookup timeouts double per timed-out attempt (2, 4, 8 seconds) instead of a fixed 2 seconds.** The plan said 2 seconds. The agent decided during Task 1's review: a fixed short timeout turns a slow but healthy cluster into a failure, which the plan's own review focus forbids. Creating the stream first, without a lookup, was tried and rejected: it re-proposes the stream to the meta group on every call.
- **An invocation's session takes an ID whose own stream exists, as a legacy session.** The plan had the scan skip such an ID, first after preparation, then before it and again after. A review bot found that a replay made after the hourly sweep removed the stray stream took the earlier ID and created a second child session, which the agent had parked as rare. The developer said to fix it. The scan no longer looks at streams: the record is created at that ID with the legacy layout, which is what a named session's claim does and what this reservation did before cohort creation, so a replay finds it. This also removed the extra stream lookups the earlier re-check cost, and the skip of an ID a legacy session could take on an old server. The record re-check after preparation stays. Short IDs still skip.
- **`with_log_layout` keeps returning `Result` although it can no longer fail.** It stopped validating the agent name so that a bad name reaches the creation functions, which is where the design refuses it. Changing the signature would have touched every test that calls it. The agent decided; dropping the `Result` is left for a later cleanup.
- **An agent name that can't form a stream label is refused, not given a legacy session.** This is the design's choice from 2026-12-03. The whole-branch review found the refusal was swallowed by the local broker's reservation loop, which retried it for 15 seconds and reported a timeout; the loop now returns it at once. The refusal is a typed error so the loop can tell it from a broker that is still starting. A name with a character outside ASCII letters, digits, `-`, `_` and `/` already panicked on every prompt before this change (`NatsSession::session_ref`), so the only names newly refused are valid ones longer than 100 bytes. The panic is not fixed here.
- **Tests that assert the legacy wire shape were pinned to the legacy layout and given cohort twins that assert the property.** The alternative was rewriting each to accept either layout. The agent decided when three cancel-conflict tests reached the right outcome on a cohort session by different requests: the twin states what must hold (nothing read below the tail; one cancel published) and the pinned test keeps the exact legacy sequence.
- **A proxy that counts entry reads does not count a cohort tail probe.** It plays the part of the legacy `STREAM.INFO`, which those proxies never counted. The agent decided.
- **The permission sample gained flow-control subjects, beyond the plan's "no other subject changes".** The implementer measured a follower stopping at exactly 2 MiB under the sample on both layouts, because neither role could answer the server's flow-control requests. The agent decided to fix it in the same task: a sample whose tests claim followers work must let one run past the first window. The worker gets `$JS.FC.>` because session stream names are made at runtime and a NATS wildcard can't match a prefix; the backend gets its two KV streams.
- **The permission test makes the sweeps' library calls on a worker connection instead of calling `list_orphan_session_streams`.** harnx authenticates with a token or a TLS certificate, the sample falls back to its admin user, and async-nats does not send a user and password written in a URL, so the product function would have run as admin and proved nothing. The agent accepted the implementer's deviation after a reviewer confirmed it against the code.
- **The documents no longer say the multi-replica test proves the restricted roles' grants.** For the same reason, that test's worker and runner connect as admin. The test itself was left alone. Deferred: an issue for harnx's missing password authentication, and renaming the test.
- **"Upgrade every nats-server to 2.15" although the code checks only the server it is connected to.** The server that leads a stream applies the append check and any server can lead. The agent decided; the cost is operators upgrading servers they might not strictly need to.
- **The location cache holds 16,384 entries and evicts in constant time.** The plan raised the size; both independent reviews pointed out that eviction shifted the whole table under a process-wide lock, which the larger size made four times slower.
- **Left as they are, with reasons recorded at the time:** a broker that answers stream lookups in 8 to 10 seconds now fails where the old 10-second timeout let it pass; a replay after the hourly sweep removed a skipped candidate's stray stream can reserve a second ID; on a server older than 2.15 the invocation scan still skips an own-stream candidate a legacy session could have taken. Each needs two unusual conditions at once and costs an ID or a retry.
- **Known differences for sessions in shared streams, documented, not fixed:** `harnx info sessions` ranks only sessions with their own stream in its largest-sessions list, and the cleanup preview reports 0 stream bytes for them, because a shared stream's bytes can't be attributed to one session without reading it. A remote follower's interrupt poll gives up after five failed reads that can each take 15 seconds.

### Learnings

- Flipping the default broke 88 of about 7,700 tests and none of them showed a product bug. Nearly all opened, deleted or counted requests on `SESSION_<hash>` directly; three hung because a test responder waited without a timeout on a subject the cohort layout never uses. Measuring first and classifying each failure before writing the plan is what made the test tasks mechanical.
- A test that restores a session's record by building a new one mints a new cohort log mid-turn. Restore the original bytes.
- The server can drop a `STREAM.INFO` request while a stream is being assigned to a leader. With async-nats's default request timeout that is a 10-second stall for one of several concurrent creators of a new shared stream.
- A cohort read asks for an entry by subject, not by sequence, and a cohort append reads the tail before it publishes. A test fault keyed on `seq` or on `STREAM.INFO` never fires on a cohort session, and a 503 with code 10008 is retried for 15 seconds, so an injected read failure needs a code the reader doesn't retry.
- Deleting a cohort session removes its record as well as its log. A test that wants "log gone, record still there" can't get it through the product's deletion.
- An ordered push consumer answers flow control on `$JS.FC.<stream>.…`. Without publish permission there, delivery stops after the first window (2 MiB in the tests) with nothing but a permissions violation on the connection.
- "Nothing was created" assertions that name only `SESSION_` pass vacuously on a cohort session. Compare the broker's stream list before and after.
- An error that a retry loop treats like a transient one becomes a timeout with no cause. The refusal added here was correct everywhere except behind the one loop that retries everything.
- rustqual resolves calls into the workspace by name. A test-only `fn len(&self)` added to the location cache made every `.len()` call count as a workspace call, and the quality gate reported six findings in files the change never touched. Renaming the method cleared them; `docs/development/quality.md` now records the case.
- The first escalating-timeout version counted every failed attempt, so a burst of fast "no responders" errors during a failover pushed the next lookup straight to the longest wait. Only a timed-out attempt lengthens the next one now.
- A check on one side of a race closes nothing when the other side's write can land after it. Each side has to write first and then look for the other's write; then at least one of them sees the conflict.
- Resolving such a conflict by deleting needs a conditional delete, which JetStream doesn't have: a count read before the delete is stale by one round trip. Rewriting the record this call just created, guarded on its own location, loses nothing and needs no delete permission.
- A race test proved its worth only after both checks were disabled and it failed 10 of 10 stress runs. Starting the two sides at a different offset each round is what makes it cover more than one interleaving.
- async-nats 0.53 bounds a JetStream API request by the context timeout only when one is set; otherwise by the connection's request timeout, 10 seconds by default. The 5-second default applies to publish acks.
