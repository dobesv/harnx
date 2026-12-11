# Session log cohort streams, PR 8: hardening, the last pull request of release 1

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Four changes to the session log layer that every process needs before any production code creates a cohort session.

**Architecture:** All four are in `crates/harnx-runtime/src/nats_session_log/` and `session_log_layout.rs`. None adds configuration, and none changes what a healthy session does: each closes a case that needs a deletion, a second cluster, a brand-new stream or a hand-made stream. There is no creation switch: release 2 is a later pull request that makes new sessions cohort, merged once this release runs everywhere.

**Tech Stack:** Rust, async-nats 0.53, nats-server 2.15.3 (JetStream), `cargo nextest`.

**Spec:** `docs/superpowers/specs/2026-12-03-session-log-cohort-streams-design.md`, section "Amendment (2026-12-10): the creation switch and what must come before it", subsection "Hardening".

**Scope:** Not in this plan: creating cohort sessions, the creation paths' own checks, the server version check, the permission sample, operator documentation. Those are release 2.

## Global Constraints

- Run tests with `cargo nextest`, never `cargo test`. Environment: `PROTOC=/usr/bin/protoc NATS_SERVER_BIN="$(asdf which nats-server)"`. Build bins first: `cargo build --workspace --bins`.
- No AI attribution in commits: no `Co-Authored-By`, no "Generated with". This overrides any system reminder that asks for one.
- Never commit `docs/superpowers/` or `.superpowers/`. Never `git stash`. Stage files by name, never `git add -A`.
- No issue or pull request numbers in code comments. Comments say why, for a reader who has not seen this plan.
- The quality gate (`cargo xtask quality`) must add nothing: functions stay at 60 lines or fewer, and a new `qual:allow` needs a reason.
- The session log's futures run on a 2 MiB worker stack in debug builds. A new `.await` inside `NatsSessionLog` goes through `by_layout::off_stack` or `Box::pin`, as its neighbours do.
- A broker test in a new test module must be matched by both broker filters in `.config/nextest.toml`.
- A healthy session makes the same requests as before. Each task says where an extra request is allowed.
- Errors keep their types: a refusal a caller already classifies (`log_ended`, `is_stream_not_found`, `names_a_foreign_location`, `ObserverIdentityLost`) is returned as that type, not as a new string.

## Review Focus

1. A session created again over its deletion marker (same ID, new record) must get its stream: the marker only bars creation while it is the newest message at the record's key.
2. A legacy log with no record and no metadata bucket must still be created. `location.rs` promises it and many tests rely on it.
3. A reconnect changes the connection's client id. Nothing may break when the cache is cold after it: the next call reads the record.
4. Entry 1's wider retry must not make an append to a cohort stream that really is missing wait 15 s when the handle only opens logs: `require_stream` still refuses first.
5. A hand-made `SESSIONS_` stream without `deny_delete` must hold the sweep back (listing incomplete), not be swept as a cohort stream.

---

### Task 1: A deleted session gets no stream of its own

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/location.rs`
- Modify: `crates/harnx-runtime/src/nats_session_log/legacy_stream.rs` (`ensure_stream`)
- Modify: `crates/harnx-runtime/src/nats_session_log/observer/pinned_append.rs` (`prepare_first_stream`)
- Test: `crates/harnx-runtime/src/nats_session_log/deleted_session_tests.rs`, `location.rs` unit tests, `observer/pinned_append_tests.rs`
- Docs: the module comment of `location.rs`, `docs/development/sessions.md` (the paragraph on the invariant that a cohort session never has a `SESSION_<hash>` stream), `docs/nats/retention.md` if it describes the stray stream a deleted cohort session can leave
- Create: `.changeset/deleted-sessions-get-no-stream.md`

**Interfaces:**
- Produces, in `location.rs`:

  ```rust
  /// What a fresh read of a session's record found.
  pub(super) enum RecordState {
      /// A record, naming this layout.
      Live(LogLocation),
      /// No record, and the newest message at its key is a deletion marker.
      Deleted,
      /// No record and no marker: never created, or the marker has expired,
      /// or there is no bucket.
      Never,
  }

  /// Read the record fresh, cache the answer as `resolve(.., Fresh)` does, and say which.
  pub(super) async fn record_state(jetstream: &jetstream::Context, storage_key: &str) -> Result<RecordState>;
  ```

  `resolve(.., Freshness::Fresh)` keeps its signature and answers (`Deleted` and `Never` are both `LogLocation::Legacy`). `known_cohort` and `KnownCohort` are unchanged.
- `NatsSessionLog::ensure_stream` keeps its signature. Its creating branch (`creation_replicas` set, `known_cohort` is `None`) changes to: look the stream up; return it when it exists; when it is missing, call `record_state` and then
  - `Live(Legacy)` or `Never`: `get_or_create_stream` as today;
  - `Live(Cohort(_))`: the error `missing_known_cohort(KnownCohort::Located)` gives;
  - `Deleted`: the error `missing_known_cohort(KnownCohort::Deleted)` gives.

  An existing stream still costs one lookup. Creating one costs a lookup and a record read more than today.

- [ ] **Step 1: Write the failing tests.**

  In `location.rs`'s unit tests, with the helpers already there for building observations:

  ```rust
  #[test]
  fn a_deletion_marker_reads_as_deleted_and_no_message_as_never() {
      // absent, message: Some(..)  => RecordState::Deleted
      // absent, message: None      => RecordState::Never
      // location: Some(Legacy)     => RecordState::Live(LogLocation::Legacy)
      // location: Some(Cohort(l))  => RecordState::Live(LogLocation::Cohort(l))
  }
  ```

  In `deleted_session_tests.rs`, replace `a_process_that_never_saw_the_record_takes_the_session_for_legacy` (it asserts the stray stream) with:

  ```rust
  /// A process that never read the record still finds the deletion marker.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_process_that_never_saw_the_record_creates_no_stream_while_the_marker_remains() {
      // deleted_session(), then location::forget(key).
      // append_event_async, append_fenced, ensure_log_async and a required read through
      // the new_with_replicas handle each fail with assert_deleted, and
      // assert_no_stream_of_its_own holds after each.
  }

  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_deleted_legacy_session_gets_no_new_stream() {
      // create a legacy record, append one entry (creates SESSION_<hash>),
      // delete the stream, purge_record, location::forget(key).
      // A new_with_replicas handle's append fails with assert_deleted;
      // assert_no_stream_of_its_own.
  }

  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_session_created_again_over_the_marker_gets_its_stream() {
      // as above up to forget, then create_record again (legacy).
      // append_event_async returns 1 and the session's own stream exists.
  }

  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_log_with_no_record_at_all_still_gets_its_stream() {
      // bucket exists (another session's record), this key was never written.
      // append_event_async through new_with_replicas returns 1.
  }
  ```

  In `pinned_append_tests.rs`:

  ```rust
  #[test]
  fn a_first_stream_refused_as_deleted_is_a_missing_session() {
      // first_stream_refusal(cohort::deleted("k")) downcasts to
      // ObserverIdentityLost::SessionMissing;
      // first_stream_refusal(anyhow!("other")) is returned unchanged.
  }
  ```

- [ ] **Step 2: Run them and see them fail.**

  Run: `cargo nextest run -p harnx-runtime -E 'test(/deleted_session_tests|a_deletion_marker_reads|a_first_stream_refused/)'`
  Expected: the new tests fail to compile (`RecordState`, `first_stream_refusal`) or, for the two "no stream" tests, fail because the stream exists.

- [ ] **Step 3: Implement `RecordState` and `record_state` in `location.rs`.** `resolve`'s fresh branch and `record_state` share the read and the `remember`; neither duplicates the other.

- [ ] **Step 4: Change `ensure_stream`'s creating branch** as the Interfaces block says. Keep the function at 60 lines or fewer; the lookup-then-decide part can be a helper beside it. The new record read goes through `off_stack`.

- [ ] **Step 5: In `pinned_append.rs`, add `fn first_stream_refusal(error: anyhow::Error) -> anyhow::Error`.** It turns an error for which `log_ended` is true into `ObserverIdentityLost::SessionMissing` and returns any other error unchanged. `prepare_first_stream` applies it to `log.ensure_stream()`'s error. Its own record check and fresh `resolve` stay.

- [ ] **Step 6: Run the tests.**

  Run: `cargo nextest run -p harnx-runtime -E 'test(/nats_session_log/)'`
  Expected: all pass. A test elsewhere that deleted a session's record and then expected its log handle to create a stream was asserting the stray stream; change it to expect the refusal. If a test shows production code that creates a session's stream after purging its record on purpose, stop and report it.

- [ ] **Step 7: Update the docs and write the changeset.** `location.rs`'s module comment says a process that never read the record "can't tell"; it now can while the marker lasts, and the comment says how long that is and what is left. Changeset, `harnx: patch`:

  > Fix a write to a session that was deleted within the last hour creating a leftover stream for it. The write is now refused as "deleted", as it already was in the process that deleted the session.

- [ ] **Step 8: Commit.** `fix(runtime): create no stream for a session whose record was deleted`

---

### Task 2: The location cache is keyed by connection

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/location.rs`
- Modify: the callers of `known_cohort`: `legacy_stream.rs`, `existing.rs`
- Test: `location.rs` unit tests, `crates/harnx-runtime/src/nats_session_log/location_tests.rs`
- Docs: the module comment of `location.rs`; `docs/development/sessions.md` where it describes the location cache

**Interfaces:**
- Consumes: `record_state` from Task 1 (it goes through the same cache).
- Produces:

  ```rust
  /// The connection an answer was read through. Two clusters never share one,
  /// and a reconnect gets a new client id, so a stale answer is at worst
  /// forgotten.
  #[derive(Debug, Clone, PartialEq, Eq, Hash)]
  struct ConnectionId { server_id: String, client_id: u64 }

  fn connection_id(jetstream: &jetstream::Context) -> ConnectionId; // from jetstream.client().server_info()

  pub(super) fn known_cohort(jetstream: &jetstream::Context, storage_key: &str) -> Option<KnownCohort>;
  ```

  `LocationCache::entries` is keyed by `(ConnectionId, String)`. `resolve`, `record_state` and `resolve_fresh_for_append` keep their signatures. The test-only `forget(storage_key)` keeps its signature and drops the key's entries for every connection.
- If async-nats 0.53's `ServerInfo` has no `client_id` field, stop and report; do not substitute another field.

- [ ] **Step 1: Write the failing tests.**

  Unit test in `location.rs`:

  ```rust
  #[test]
  fn answers_for_one_key_on_two_connections_are_kept_apart() {
      // remember a cohort location for ("a", 1, "k"); answer for ("b", 1, "k") is None;
      // known_cohort for ("b", 1, "k") is None; an absent answer remembered for
      // ("a", 1, "k") leaves ("b", ..) untouched and makes ("a", ..) Deleted.
  }
  ```

  Broker tests in `location_tests.rs`:

  ```rust
  /// The same agent and session ID on two clusters are two sessions.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_key_deleted_on_one_broker_is_still_created_on_another() {
      // Two brokers. On A: a cohort record for id, one entry, purge its prefix and record,
      // append again through the same handle (refused as deleted: A now knows it as deleted).
      // On B: a legacy record for the same agent and id.
      // A new_with_replicas handle on B appends: returns 1, and B has the session's own stream.
  }

  /// What the narrower key costs: another connection to the same broker starts cold.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_second_connection_to_the_same_broker_reads_the_record_itself() {
      // resolve(Fresh) through connection 1 answers Cohort.
      // resolve(Cached) through connection 2 answers Legacy (no answer held).
      // resolve(Fresh) through connection 2 answers Cohort.
  }
  ```

- [ ] **Step 2: Run them and see them fail.**

  Run: `cargo nextest run -p harnx-runtime -E 'test(/location/)'`
  Expected: the unit test fails to compile; `a_key_deleted_on_one_broker_is_still_created_on_another` fails with the deleted refusal; the second-connection test fails at the `Cached` assertion.

- [ ] **Step 3: Key the cache by `(ConnectionId, storage key)`** and pass the context to `known_cohort` from its three callers. `connection_id` is computed once per call, outside the cache lock.

- [ ] **Step 4: Run the tests.**

  Run: `cargo nextest run -p harnx-runtime -p harnx-serve -p harnx-a2a-server -p harnx-tui -E 'test(/session|cohort|location|observer/)'`
  Expected: all pass. A test that read a record through one connection and expected another connection in the same process to answer from the cache now sees a legacy answer or one more read; make it use one connection or read fresh. Report any such test whose production counterpart relied on the shared answer.

- [ ] **Step 5: Update the module comment and `sessions.md`.**

- [ ] **Step 6: Commit.** `fix(runtime): keep the session log location cache per connection`

---

### Task 3: The first entry waits for a new stream to be known everywhere

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/conflict.rs`
- Modify: `crates/harnx-runtime/src/nats_session_log/cohort/append.rs` (`publish`, and the comment on `prepare_first_entry`)
- Test: `conflict.rs` unit tests, `crates/harnx-runtime/src/nats_session_log/cohort_tests.rs`
- Docs: `docs/nats/failover.md` or `docs/nats/recovery.md`, whichever lists what an append retries

**Interfaces:**
- Produces, in `conflict.rs`:

  ```rust
  /// A publish of entry 1 worth repeating unchanged: what `transient_cohort_publish`
  /// accepts, or stream-not-found, which is how a server that has not yet learned of
  /// a stream this handle just looked up or created answers.
  pub(super) fn transient_first_publish(error: &PublishError) -> bool;
  ```

- `append.rs::publish` uses `transient_first_publish` when the entry being published is number 1 and `transient_cohort_publish` otherwise. The window stays `RECOVERY_TIMEOUT`.

- [ ] **Step 1: Write the failing tests.**

  In `conflict.rs`, with the `refused` helper:

  ```rust
  #[test]
  fn stream_not_found_is_transient_for_a_first_entry_only() {
      let missing = PublishError::new(PublishErrorKind::StreamNotFound);
      assert!(transient_first_publish(&missing));
      assert!(!transient_cohort_publish(&missing));
      // and everything transient_cohort_publish accepts, transient_first_publish accepts
  }
  ```

  In `cohort_tests.rs`:

  ```rust
  /// The first sessions of a cohort starting together, through different servers.
  #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
  async fn first_entries_of_a_new_cohort_through_every_server_all_land() {
      // spawn_nats_cluster(); nine sessions of AGENT with cohort records, no stream yet.
      // Nine new_with_replicas(cluster.len()) handles, three per server, each on its own
      // connection, append their entry 1 at once (a Barrier releases them).
      // Every append returns 1.
  }

  /// A handle that only opens logs is still refused at once when the stream is missing.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_first_entry_through_an_open_only_handle_does_not_wait_for_a_missing_stream() {
      // cohort record, no stream; NatsSessionLog::new (no replicas) appends entry 1:
      // is_stream_not_found(&error), and it returned in under 5 s.
  }
  ```

- [ ] **Step 2: Run them.**

  Run: `cargo nextest run -p harnx-runtime -E 'test(/stream_not_found_is_transient|first_entries_of_a_new_cohort|a_first_entry_through_an_open_only/)'`
  Expected: the unit test fails to compile. The cluster test depends on timing and may pass by luck before the change; run it 20 times (`--stress-count 20`, or the repo's stress command from `docs/development/verification.md`) and record how many fail. The open-only test passes already and must keep passing.

- [ ] **Step 3: Implement `transient_first_publish` and use it for entry 1.** Rewrite the last sentence of `prepare_first_entry`'s comment: it says a publish to a subject no stream covers is retried for the whole recovery window, which was not true and now is, for entry 1 only.

- [ ] **Step 4: Run the tests, the cluster test 20 times.**

  Expected: 20 of 20.

- [ ] **Step 5: Update the doc and commit.** `fix(runtime): retry a session's first entry while its new stream is not yet known`

---

### Task 4: Cohort streams deny single-message deletion

**Files:**
- Modify: `crates/harnx-runtime/src/session_log_layout.rs` (`cohort_stream_config`)
- Modify: `crates/harnx-runtime/src/cohort_stream_orphans/mapping.rs` (`mapped_stream`, `entry_removing_settings`)
- Test: unit tests in both files; `crates/harnx-runtime/src/nats_session_log/cohort_tests.rs`
- Docs: `docs/nats/storage.md` (the cohort stream's settings), `docs/nats/retention.md` (which streams the sweep leaves out)

**Interfaces:**
- `cohort_stream_config` sets `deny_delete: true`. `deny_purge` stays `false`: deleting a session is a filtered purge.
- `mapped_stream` returns `Unmapped::Settings("it allows single messages to be deleted".to_string())` for a stream whose name and subjects are a cohort stream's and whose `deny_delete` is `false`.

- [ ] **Step 1: Write the failing tests.**

  ```rust
  // session_log_layout.rs
  #[test]
  fn a_cohort_stream_denies_single_message_deletion_and_allows_purge() {
      let config = /* a stream_config(1) built as the other tests there build one */;
      assert!(config.deny_delete);
      assert!(!config.deny_purge);
  }

  // mapping.rs
  #[test]
  fn a_stream_that_allows_single_message_deletion_is_not_mapped() {
      // the config stream_config(1) gives, with deny_delete = false:
      // mapped_stream is Err(Unmapped::Settings(reason)) and reason mentions "deleted".
      // and may_hold_session_logs() is true for it.
  }

  // cohort_tests.rs
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn the_server_refuses_to_delete_one_entry_and_still_purges_a_session() {
      // a cohort session with entries 1..=3 created through new_with_replicas.
      // stream.delete_message(<entry 2's stream sequence>) is an error.
      // The session's purge (the helper the deletion tests use) leaves no entry under its prefix.
  }
  ```

- [ ] **Step 2: Run them and see them fail.**

  Run: `cargo nextest run -p harnx-runtime -E 'test(/denies_single_message|allows_single_message_deletion|refuses_to_delete_one_entry/)'`
  Expected: all three fail (the broker test at the `delete_message` assertion).

- [ ] **Step 3: Implement both changes.** The reason string for `deny_delete` is its own check, not folded into the retention message.

- [ ] **Step 4: Run the sweep, stats and log tests.**

  Run: `cargo nextest run -p harnx-runtime -p harnx -E 'test(/cohort|session_stats|orphan|manual_session_cleanup/)'`
  Expected: all pass. A fixture that builds a `SESSIONS_` stream's config by hand, and means it to be a real cohort stream, now needs `deny_delete: true`; build it from `stream_config` where it can be.

- [ ] **Step 5: Update the two docs and commit.** `feat(runtime): deny single-message deletion on cohort streams`

---

## Decisions and learnings

Written from the session that built this plan, the task and whole-branch reviews, two independent reviews (Gemini and GPT through Open Code Review), and the branch's commits.

### Decisions

- **No creation switch; the release decides the layout.** The plan first had a `cohort_session_logs` configuration key. The developer decided against it: deploying a version and changing a setting cost them about the same, so release 1 only has to keep working beside a newer build that creates cohort sessions, and going back means deploying release 1 again.
- **A deleted session is recognised by its deletion marker, not by a missing record.** Refusing whenever there is no record was considered and rejected by the agent: `location.rs` promises that a legacy log works without the metadata bucket, and tests of the log alone rely on it.
- **The marker check is in `ensure_stream` only.** Reads that create nothing (a required read, the tail number, a follower) keep answering stream-not-found for a deleted session on a process that never read its record. The agent decided this after the implementer found the plan's test expected "deleted" from a required read: changing those reads would change an error type callers classify, for legacy sessions too.
- **The location cache is keyed by server id, not by connection.** The plan keyed it by server id and client id. The implementer found that `harnx serve` and the TUI open a connection per request, so that key never answers there and fills the cache with entries for closed connections. The agent changed the key to the server id alone. The cluster name was rejected earlier: same-named clusters exist and a lone server has none. A connection with no server id yet neither reads nor writes the cache.
- **Stream-not-found is transient for entry 1 only.** Decided by the agent: entry 1's publish always follows a lookup or creation of the stream by the same handle, so there it means a server has not caught up. For later entries it keeps its meaning.
- **`deny_delete` is set on cohort streams and compared by `mapped_stream`; `deny_purge` stays off.** Decided by the agent: deleting a session is a filtered purge, and nothing deletes single messages.
- **After the record read, the creating path asks the process's cache again.** Suggested by the Gemini review and taken by the agent: it makes no request and catches a newer cohort record another task cached during the read.
- **`get_or_create_stream` stays, at the cost of a second lookup.** Calling `create_stream` directly was considered in review. Kept by the agent: the lookup avoids a configuration-mismatch error on a stream another process just made, and a legacy stream is created once per session.
- **No changeset for the cache key, the entry 1 retry or `deny_delete`.** Decided by the agent and agreed by the whole-branch review: none changes anything for a deployment that has only legacy sessions.
- **Declined from the independent reviews**, each by the agent:
  - carrying "was cohort" across a failover during the record read (the marker guards for an hour on every server; the memory after that is best-effort);
  - re-reading the location between entry 1's retries (every publish retry has the same check-then-publish gap, and the orphan-prefix sweep removes an entry under a purged prefix);
  - a fresh confirmation before an observer append reports the session missing (needs a failover in the milliseconds between two calls; costs one failed call);
  - the account in the cache key (the server's info carries none; documented instead);
  - taking the server id before the read (a client reconnects only inside one cluster).
- **Accepted, not built:** a key with no record claimed as cohort while a legacy writer is creating its stream (no production path writes to a key with no record); the orphan sweep racing a creator of the same key; a legacy stream created again in the middle of its deletion cascade.
- **Deferred to the release that makes new sessions cohort:** the 10-second unanswered create described below; the creation-side checks (own-stream probe in the short-ID and invocation reservations, a bad agent label, nats-server older than 2.15); the permission sample; revisiting the cache's 4096-entry limit, now shared across servers.

### Learnings

- `deny_delete` is one-way, not fixed at creation. nats-server 2.15.3 accepts an update that turns it on for an existing stream (single-message deletion is then refused with 10057, a filtered purge still works) and refuses to turn it off (10052). The first version of this branch's comments and docs said it could only be set at creation; the whole-branch reviewer disproved that with a probe.
- A release 1 process does create cohort streams in a mixed fleet: a handle with a replica count creates the stream when it writes the first entry of a session that a newer build created. So every process, long-lived TUIs included, must run this build before any build creates cohort sessions, or a stream is created without `deny_delete`.
- When several handles create the same new stream through different servers of a three-server cluster, one to four of the `get_or_create_stream` calls get no answer and time out after async-nats's 10-second request timeout; the next attempt succeeds. The create step's window is 15 seconds. The cause is not known yet.
- async-nats 0.53 reports "no responders" on a publish as `PublishErrorKind::StreamNotFound`. Before the entry 1 retry, a test that started nine first sessions of one cohort through three servers failed 20 runs out of 20.
- async-nats's `get_or_create_stream` returns an existing stream without comparing its configuration, so a cohort stream made by an older build keeps working for its sessions.
- A test meant to show the cross-cluster cache collision passed before the fix when the second broker held a legacy record: the append's fresh read there replaced the other broker's entry. The collision only shows when the second broker has no record for the key.
- rustqual reports a function as dead code when it is only passed as a function pointer; calling it from a closure avoids a `qual:allow`.
- `ServerInfo.server_id` is empty until the first connect completes (a client built with `retry_on_initial_connect`). No production client is built that way.
