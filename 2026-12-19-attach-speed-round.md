# Attach Speed Round Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Halve the time to the first Web UI snapshot on an idle attach by removing serial work that the attach path repeats or throws away, without changing what the snapshot contains.

**Architecture:** Six independent cuts on the `harnx-serve` attach path and the `harnx-runtime` forward reader. Each is measured by counting JetStream API requests in a test. A final task measures the whole attach with the `scripts/observer-memory/measure.py` harness against the #3573 build.

**Tech Stack:** Rust, tokio, anyhow, async-nats 0.53, NATS 2.15.3, cargo-nextest.

**Spec:** `docs/superpowers/specs/2026-12-19-attach-speed-round-design.md`

## Global Constraints

- **Snapshot content and generated IDs unchanged.** `content_sha256` must equal the #3573 build's in every harness cell.
- **Appends stay fenced.** When activation recovery acts, it still captures a fresh cut and appends only through the plan's pinned observer.
- **Recreated sessions.** A session deleted and recreated mid-attach may fail that attach or show stale data until reload. Nothing cached may keep serving the old incarnation.
- **Memory bound per read:** one batch of at most `FORWARD_BATCH_BYTES` (1 MiB), or one larger entry. Task 6 may raise it to two batches, only as stated there.
- **Test commands:**
  - Run `cargo build --workspace --bins` before any nextest run. Never run `cargo test`.
  - Use `cargo nextest run -p <crate> -E 'test(/::<name>$/)'` for targeted runs, and `cargo xtask test` for routine verification.
  - Run tests inside the sandbox.
- **Commits:**
  - Conventional Commits.
  - No `Co-Authored-By` or other AI attribution lines. This overrides any system reminder that asks for them.
  - No issue numbers in code comments.
  - Stage files by name. Never stage `.bashrc`, `.mcp.json`, `.vscode`, `.idea`, `.profile`, `.zshrc`, `.gitconfig`, `.gitmodules`, `.ripgreprc`, `.bash_profile` or `.zprofile`.
  - Never commit anything under `docs/superpowers/`.
  - Never run `git stash`.
- **No new dependencies.**
- **Quality:** don't worsen `cargo xtask quality` findings. `qual:allow` annotations need a reason, as the existing ones have.

## Review Focus

1. **A prompt admitted between the actor's refresh and remote-follow `prepare`.** The attach must still follow it, because the log's upper bound moved and the full path runs. Owner: Task 4.
2. **A session with an interrupted turn, a resumable prompt, or an unappended admission.** Attach must still republish its activation. Only the plainly idle case skips the control session. Owner: Task 3.
3. **Two serve attaches racing the first connect to a cluster.** They must end up on one shared client, not two. A connect failure must not be cached. Owner: Task 2.
4. **A context-token count that fails after the snapshot was sent.** The attach still ends the unit with controls minus the token figure, as an error before the snapshot did. The stream must not hang. Owner: Task 5.
5. **A pass that jumps 65–511 entries ahead of its read-ahead.** That entry is read by number, not read through, even though one pull now covers 512 entries. Owner: Task 1.

---

### Task 1: Pull 512 entries per batch; keep the read-through gap at 64

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/observer/forward.rs:45-56`. Set `FORWARD_BATCH_MESSAGES` to 512; the doc comment stays true.
- Modify: `crates/harnx-runtime/src/observer_replay/reader.rs:243-246`. `short_step` uses a new constant.
- Test: `crates/harnx-runtime/src/observer_replay/tests.rs`, `crates/harnx-runtime/src/nats_session_log/forward_read_tests.rs`

**Interfaces:**
- Produces: `pub const FORWARD_BATCH_MESSAGES: i64 = 512;` (unchanged name).
- Produces: `const READ_THROUGH_GAP: u64 = 64;` in `reader.rs`, documented as how far ahead of the read-ahead a pass may skip and still read through. It is deliberately not the batch size.

- [ ] **Step 1: Write the failing tests** in `observer_replay/tests.rs`, using the existing `measured()` / `ApiTap` helpers:
  - `a_500_entry_pass_pulls_once`: read every effective descriptor of `measured(500, &[])` in order through one `plan.reader()`. Assert the tap saw exactly one `$JS.API.CONSUMER.MSG.NEXT.` request, or two if the broker ends the pull with a status. That is an upper bound of 2.
  - `a_record_100_past_the_read_ahead_is_read_by_number`: read descriptors 1..=10 in order, then descriptor 110. Assert the request for 110 is a `STREAM.MSG.GET` whose `last_by_subj` ends in `.110`, and that no second consumer was created.
- [ ] **Step 2: Run them.** `cargo nextest run -p harnx-runtime -E 'test(/::a_500_entry_pass_pulls_once$/) | test(/::a_record_100_past_the_read_ahead_is_read_by_number$/)'`. Expected: the first FAILS (8 pulls). The second may already pass; keep it as the pin.
- [ ] **Step 3: Implement.** Set the batch size to 512 and add `READ_THROUGH_GAP`. Update the comments in `forward.rs`, `reader.rs` and `docs/development/observer-memory.md` that say a read-ahead holds at most 64 entries: it holds at most 512 entries and 1 MiB.
- [ ] **Step 4: Run the new tests, then all `observer_replay` and `forward_read` tests.** Run `cargo nextest run -p harnx-runtime -E 'test(/observer_replay::/) | test(/forward_read/)'` and `cargo nextest run -p harnx-runtime --test it -E 'test(/nats_observer_replay/)'`. Expected: PASS. A budget assertion that now fails because pulls changed must be looked at, not loosened blindly. Lower budgets are fine.
- [ ] **Step 5: Commit** `perf(runtime): pull 512 session log entries per batch`.

### Task 2: Share one NATS client per cluster in serve

**Files:**
- Create: `crates/harnx-runtime/src/config/shared_nats_clients.rs`. Declare it from the config module next to `nats_split`.
- Modify: `crates/harnx-runtime/src/config/nats_split.rs:335-389`. In `resolve_nats_connection`'s named-cluster branch, take the client from the shared cache when sharing is on. Update the "Every call opens a fresh connection" comment.
- Modify: `crates/harnx-serve/src/lib.rs`. Turn sharing on at the start of `run_with_shutdown_config` (around `:332`), before anything connects.
- Test: tests in `shared_nats_clients.rs`.

**Interfaces:**
- Produces: `pub fn share_nats_clients()`, which turns sharing on for the process (idempotent; an `AtomicBool` or `OnceLock`).
- Produces: `pub(crate) async fn shared_nats_client(server: &NatsServerConfig, connect: impl Future<Output = Result<async_nats::Client>>) -> Result<async_nats::Client>`. It returns the cached client for `server`, or runs `connect` once and caches the result.
- Cache key: the fields of `NatsServerConfig` that decide the connection: `url`, `token`, `tls`, `tls_cert`, `tls_key`, `tls_ca`, `ignore_discovered_servers`. It is not the cluster name alone.
- Locking: hold an async lock per key across the connect, so racing first callers make one connection.
- Errors are not cached.
- Never evict: clients are built with `max_reconnects(None)` (`harnx-nats-common/src/connect.rs:586`) and reconnect on their own.
- Managed-local brokers (`prepare_managed_local`) are not cached. That path stays as it is.

- [ ] **Step 1: Write the failing tests** in `shared_nats_clients.rs`, with the crate's test broker helper (see how `nats_split.rs` tests and `cohort_test_support::broker()` start one):
  - `the_same_server_shares_one_connection`: call `shared_nats_client` twice for one config. Assert both clients have the same `server_info().client_id`, and that the second `connect` future never ran (an `AtomicUsize` count of 1).
  - `racing_first_calls_connect_once`: 8 concurrent calls; connect count 1.
  - `a_failed_connect_is_not_cached`: the first `connect` returns `Err`; the second call runs its connect and succeeds.
  - `different_tokens_do_not_share`: same URL, different `token`. Connect count 2.
- [ ] **Step 2: Run them.** Expected: FAIL (module missing).
- [ ] **Step 3: Implement** the module and the `resolve_nats_connection` hook (only when `share_nats_clients()` has been called). Then call `harnx_runtime::config::share_nats_clients()` in serve startup.
- [ ] **Step 4: Add a serve-level test** `serve_attach_paths_share_one_client`. With sharing on, `serve_nats_jetstream(config, cluster)` twice and `open_session_metadata_readonly(config, cluster)` give clients with one `client_id`. Run it and the four above: PASS.
- [ ] **Step 5: Run `cargo xtask test`.** Expected: PASS. Worker, CLI and TUI never call `share_nats_clients()`, so their behaviour is unchanged.
- [ ] **Step 6: Commit** `perf(serve): share one NATS connection per cluster`.

### Task 3: Skip activation recovery's control session when there is nothing to recover

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session/observed/recovery.rs`: add the predicate below.
- Modify: `crates/harnx-runtime/src/nats_session_log/observer.rs`: a `pub(crate)` accessor for the `DurableObserver`'s `SessionMetadataStore`, if the predicate needs one.
- Modify: `crates/harnx-serve/src/session_actor/cancellation.rs:195-231`. In `publish_pending_activation`, return `Ok(false)` before `self.control_session()` when the predicate says nothing is pending.
- Test: `crates/harnx-serve/src/session_actor/tests/` (an existing recovery or pending test module, or a new `attach_recovery.rs`). Runtime unit tests next to `recovery.rs`.

**Interfaces:**
- Produces: `pub async fn observed_activation_may_be_pending(plan: &ReplayPlan) -> Result<bool>` in `nats_session::observed`. It is `true` when `plan.activation_state()` has a wind-up or a resumable prompt, or when `active_admission_view(storage_key, AdmissionView::Observer(plan))` returns `Some`. It is conservative: `true` whenever `republish_observed_activation` might act.
- `republish_observed_activation` is unchanged: when the predicate is `true`, recovery still validates, captures a fresh cut and appends through the pinned observer exactly as now.

- [ ] **Step 1: Write the failing tests.**
  - Runtime: `an_idle_plan_has_no_pending_activation` (`false`). `a_plan_with_an_unanswered_cancel_may_be_pending`, `a_resumable_prompt_may_be_pending` and `an_open_admission_may_be_pending` (all `true`). Build them from the fixtures the existing recovery tests use.
  - Serve: `an_idle_attach_opens_no_control_session`. Attach to an idle seeded session. Count `$JS.API.INFO` and `STREAM.CREATE.KV_harnx_sessions` requests during the attach with a `$JS.API.>` subscription, using the marker pattern in `ag_ui_remote_follow/tests/attach_reads.rs`. Assert zero.
  - Serve: `an_interrupted_turn_is_still_wound_up_on_attach`. Reuse the existing test that proves an attach republishes a wind-up, if one exists, and say which one in the report. It must still pass.
- [ ] **Step 2: Run them.** Expected: the idle tests FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the new tests and `cargo nextest run -p harnx-serve -E 'test(/session_actor::/)'`. Expected: PASS.
- [ ] **Step 5: Commit** `perf(serve): skip attach recovery when nothing is pending`.

### Task 4: Remote-follow `prepare` reuses the subscription's observer when the log hasn't moved

**Files:**
- Modify: `crates/harnx-serve/src/ag_ui_remote_follow.rs:219-261`.
- Test: `crates/harnx-serve/src/ag_ui_remote_follow/tests/attach_reads.rs`.

**Interfaces:**
- Behaviour: keep the fresh `SessionObserver::attach` and its cut. If the subscription has an observer whose cut has the same identity (`admits`) and the same `upper_sequence()` as the fresh cut, `initial` is that observer (`Arc` clone). There is no `LocalObserver::load_cut` and no second `preflight`. Otherwise run today's path unchanged.

- [ ] **Step 1: Write the failing tests** in `attach_reads.rs`:
  - `an_idle_remote_attach_does_not_load_the_observer_again`. With the subscription read at the current tail, count `$JS.API.STREAM.MSG.GET.KV_harnx_sessions` requests made by `resolve(&fixture, &subscription)`. Assert at most 2 (the fresh cut's own validate), and that it returns `None`.
  - `a_prompt_after_the_subscription_is_still_followed`. The subscription is read, then a user prompt is appended. `prepare` returns `Some`, watching that prompt's sequence. The existing `remote_attach_plan_matches_a_fresh_read_of_its_cut` must still pass.
- [ ] **Step 2: Run them.** Expected: the first FAILS.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo nextest run -p harnx-serve -E 'test(/ag_ui_remote_follow::/)'`. Expected: PASS.
- [ ] **Step 5: Commit** `perf(serve): reuse the subscription observer on an idle remote attach`.

### Task 5: Count context tokens after the snapshot rows are written

**Files:**
- Modify: `crates/harnx-serve/src/snapshot_source.rs:190-237`.
- Modify: `crates/harnx-serve/src/ag_ui_local.rs:103-128`.
- Modify: `crates/harnx-serve/src/ag_ui_remote_follow/output/hydration.rs:~20`.
- Test: `crates/harnx-serve/src/snapshot_source/tests/controls.rs`.

**Interfaces:**
- Produces: `pub(crate) async fn write_hydration_for_model(&self, writer: &SseWriter, features: SnapshotFeatures, model: &harnx_core::model::Model, warning_session: Option<String>) -> std::io::Result<()>`. It does what `write_hydration` does, but computes `self.context_usage(model)` after `write_replacement` and `write_attachments`, just before `write_controls`.
- Both hydration callers use it.
- `write_hydration` stays for `hydration_stream`.
- Event order on the wire is unchanged: the token figure is still part of the controls.

- [ ] **Step 1: Write the failing test** `the_snapshot_is_written_before_context_tokens_are_counted`, in `snapshot_source/tests/controls.rs` or a sibling. Over a seeded session, use an `SseWriter` sink that records when `MESSAGES_SNAPSHOT` is written. Use an `ApiTap`-style `$JS.API.>` subscription with markers to show that the token pass's consumer (`CONSUMER.CREATE`) comes after the snapshot event. Also assert the full event sequence equals `write_hydration` with precomputed tokens.
- [ ] **Step 2: Run it.** Expected: FAIL.
- [ ] **Step 3: Implement.** On a token-count error, keep today's error behaviour: the attach fails with the same error. It now fails after the snapshot was written, and the writer still ends the unit.
- [ ] **Step 4: Run** `cargo nextest run -p harnx-serve -E 'test(/snapshot_source::/) | test(/ag_ui_local/)'`. Expected: PASS.
- [ ] **Step 5: Commit** `perf(serve): count context tokens after sending the snapshot`.

### Task 6: Drop back-to-back metadata validates; overlap the best-effort reads

**Files:**
- Modify: `crates/harnx-serve/src/local_observer/load.rs:23-104`.
- Modify: `crates/harnx-serve/src/session_actor/history.rs:~284`.
- Modify: `crates/harnx-runtime/src/observer_replay/projection/view.rs:~77`.
- Modify: `crates/harnx-runtime/src/observer_replay.rs:~99, ~319`.
- Modify: `crates/harnx-serve/src/ag_ui_local.rs:79-85` together with `crates/harnx-serve/src/snapshot_source.rs:~50` (`preflight`).
- Test: a serve test in `session_actor/tests/attach_scans.rs`, the existing scan-count test module.

**Interfaces:**
- **Rule:** a metadata validate is redundant when no entry was read from the log since the previous validate of the same cut in this attach. Remove those. Keep the validate after the last entry read before data goes out (`snapshot_source/write.rs:~99`, and each page close at `nats_session_log/observer.rs:~267`).
- **Remove these validates:**
  - `history.rs:284`;
  - the `mutation_pass` validate in `view.rs:77` when the pass read nothing;
  - the end-of-scan validate at `observer_replay.rs:99` when the last page close already validated;
  - the advance validate at `observer_replay.rs:319` when there is nothing to advance;
  - one of the two back-to-back validates in `ag_ui_local::preflight` / `SnapshotSource::preflight`.
- **Reuse the record already read:** `DurableObserver::capture_cut_through` re-reads the record that `LocalRead::capture` read 5 ms earlier (`observer.rs:123`). Pass that record in, through a `capture_cut_through_with(record, through)` or similar, so the capture doesn't read it again.
- **Run concurrently** (`tokio::join!`):
  - in `LocalRead::capture`, the lease sample (`load.rs:52`) with the record read and cut capture;
  - in `LocalRead::finish`, `repair_attention` and the second lease sample with `resolve_layout`.
  - Both are best-effort or advisory today; keep their error handling.

- [ ] **Step 1: Write the failing test** `an_idle_attach_reads_the_session_record_at_most_n_times` in `attach_scans.rs`. Count `$JS.API.STREAM.MSG.GET.KV_harnx_sessions` requests whose `last_by_subj` ends in `/meta` during a cold idle attach to a 1,200-entry session. Assert `<= 8` (37 in the #3573 build). Tasks 3–4 remove about 22; this task must reach the bound.
- [ ] **Step 2: Run it.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** the new test, `attach_scans`, `identity_lost_tests` and `cargo nextest run -p harnx-runtime -E 'test(/observer_replay::/) | test(/observer/)'`. Expected: PASS. Identity-loss tests must still pass unchanged. A test that needs a validate you removed means the rule above was applied wrongly: put that validate back and report it.
- [ ] **Step 5: Commit** `perf(serve): read the session record once per attach step`.

### Task 7: One pull in flight (experiment; kept only if it pays)

**Files:**
- Modify: `crates/harnx-runtime/src/nats_session_log/observer/forward/consumer.rs:93-125`.
- Modify: the `forward.rs` module docs.
- Test: `crates/harnx-runtime/src/nats_session_log/forward_read_tests.rs`.

**Interfaces:**
- **Behaviour:** once a pull ends `Delivered` and the read is not at the cut's bound, send the next pull before handing out the held batch. The client then holds at most two batches: 2 × `FORWARD_BATCH_BYTES`, or one larger entry plus one batch.
- **Cancellation:** keep the cancellation rule. A cancelled `next()` never leaves two pulls unanswered.
- **Ending:** a read that ends drops its in-flight pull with the consumer, as now.

- [ ] **Step 1: Write the failing test** `a_read_holds_at_most_two_batches`. Adapt the existing held-bytes test at `forward_read_tests.rs:~430-450` to assert `held + in-flight <= 2 * FORWARD_BATCH_BYTES`, and that a 2,000-entry read finishes with each pull sent before the previous batch was handed out (pull count unchanged, overlap observed through the tap timing or a test hook).
- [ ] **Step 2: Run it.** Expected: FAIL.
- [ ] **Step 3: Implement.** Update every doc that states the one-batch bound: `forward.rs`, `reader.rs`, `docs/development/observer-memory.md` and `docs/development/nats.md`.
- [ ] **Step 4: Run** the `forward_read` tests, and stress them 50 times:
  `cargo nextest run -p harnx-runtime -E 'test(/forward_read/)' --stress-count 50`, or the repo's stress option documented in `docs/development/verification.md`. Expected: PASS.
- [ ] **Step 5: Commit** `perf(runtime): keep one session log pull in flight`. The controller decides in Task 8 whether this commit stays.

### Task 8: Measure, decide on Task 7, record results

**Files:**
- Modify: `docs/development/attach-request-results.md`. Add an "After the speed round" section.
- Create: `.changeset/attach-speed-round.md` (`harnx: patch`).

- [ ] **Step 1: Build release binaries.** Use `CARGO_PROFILE_RELEASE_LTO=thin`, with `harnx-serve` and `harnx-worker` built into an isolated `CARGO_TARGET_DIR` as `docs/development/observer-memory.md` describes. The baseline is a local release build of #3573.
- [ ] **Step 2: Run paired cells for both builds** at `RUST_LOG=info`:
  - idle, width 512, turns 64, 256 and 400, at one-way delay 0 and 1 ms;
  - idle, turns 16, widths 64 KiB and 256 KiB, at 1 ms.
  Record `ready_ms`, `api_requests`, `by_type`, `initial_output_by_type`, peak heap and `content_sha256`.
- [ ] **Step 3: Check acceptance.**
  - `content_sha256` is equal in every pair.
  - t256 at 1 ms: `ready_ms <= 250`, and at most 30 non-pull requests before the snapshot.
  - Wide-entry heap is no worse than the baseline, except for Task 7's stated 2 MiB.
- [ ] **Step 4: Decide on Task 7.** Rerun the wide cells with Task 7's commit reverted. If it doesn't improve the wide-entry `ready_ms` by at least 10%, revert it with `git revert` and its doc changes. Record the numbers either way.
- [ ] **Step 5: Write the results section** and the changeset ("Web UI transcripts appear faster: serve reuses its NATS connection and skips repeated work when a session is opened").
- [ ] **Step 6: Run the full verification pipeline** (`docs/development/verification.md`), then commit `docs: record attach speed round measurements`.

## Decisions and learnings

Written from the conversation and its earlier summary, the execution ledger, the task reports, the branch's commits and diff, and the independent-review findings and fix reports.

### Decisions

- **Do a speed round before PR 2 (the compaction index).** The alternative was going straight to PR 2. The developer decided. PR 2 as designed saved only about 100 of about 500 ms, because the turn-state scan stays full-log; PR 2 waits for staging numbers.
- **Share one async-nats `Client` per named cluster in serve, with a small keyed cache instead of a pool library.** A connection pool and per-call connects were considered. The developer approved it after asking about the downsides (shared reconnect, head-of-line blocking on one socket, settings fixed at connect). The async-nats client is built to be cloned and shared. Workers, the CLI, the TUI and the managed local broker keep connecting per call.
- **Racing first connects share one attempt, which runs on its own task with a drop guard; failures are not cached.** The agent decided after review found that queued callers waited k×15 s behind a failed connect, and that an attempt every caller abandoned stalled with a stale deadline.
- **A cache hit on a reconnecting client waits for `Connected` within the 15 s recovery budget.** The agent decided after the independent review: without it a warm attach during a broker restart failed after the 5 s JetStream request timeout, where a fresh connect still had 15 s.
- **Skip attach recovery when nothing can be pending, with a predicate that mirrors recovery's three gates.** The agent ruled to accept 1–3 extra admission KV reads in the predicate over reimplementing recovery's terminal check, which could drift from recovery's rule.
- **Reuse the subscription's observer on an idle remote attach only when the cut matches exactly and the lease sample agrees.** The task review found that recovery can start a worker with no log append, so the lease is re-sampled; the independent review tightened reuse to equal identity, bound, retained entries and tail, a healthy source, and a lease sample equal to the held one, with preflight still run on an active reuse.
- **Count context tokens after the snapshot is sent, and check identity after that pass only when it ran.** The agent decided; raising the idle-attach record-read bound from 8 to 9 was accepted because the extra read follows the snapshot and costs no time to first paint.
- **Drop metadata checks that repeat one already made with no log read in between.** The rule: a check is redundant if no entry was read since the previous check of the same cut; the check after the last read before data goes out stays. The independent review restored three the first pass had dropped (lease sampling order in local capture and finish, a failed projection, and a new log generation adopted with zero pages scanned).
- **Revert the one-pull-in-flight experiment (Task 7).** The bar was a 10% gain in wide-entry `ready_ms`; it measured −0.5% and −7.0%.
- **Accept that a session deleted and recreated mid-attach may fail or show stale data until reload.** The developer decided earlier in #3534; appends stay fenced and no cached state may keep serving the old incarnation.
- **Leave out of this change:** a head-of-line spot-check under concurrent attaches on the one shared connection, sharing the managed local broker's client, PR 2, and the Web UI client fixes. The agent deferred them as follow-ups for the developer.

### Learnings

- After #3573 an idle attach on a 256-turn session spent most of its ~500 ms on about 60 serial fixed-cost requests (metadata record reads, KV bucket opens, lease `STREAM.INFO`s), not on reading the log. Removing those took `ready_ms` from 495 to about 140 ms and the requests before the snapshot from 136 to 34, with identical transcript content.
- Raising the pull batch from 64 to 512 entries cut pulls without raising peak memory, because the 1 MiB byte cap still bounds each batch.
- Overlapping one pull with processing barely helped once batches were 512 entries: under 10% on wide-entry sessions at 1 ms one-way delay, not worth the second batch of memory.
- An unspawned `Shared` future is driven only by whoever awaits it, so cancelled waiters can strand it; a drop guard created inside the spawned future misses a task dropped before its first poll. Create the guard before spawning, and keep the spawn outside the cache lock, or dropping the guard inside the lock deadlocks.
- async-nats doesn't retry a request on a disconnected client; it waits for the request timeout (5 s for JetStream), so a shared client needs its own wait for reconnection.
- The read-ahead may answer a point read from the batch it already holds only after a first long gap; doing it on the first gap makes the pass discard and re-fetch the entries it skipped.
- In-place rotated TLS files need a serve restart: the shared client built its TLS config once.
