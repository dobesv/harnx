# Fix the flaky and failing tests seen after #3266: work summary

Written at delivery from the conversation (including its summary of an earlier context window), the branch diff and the stress logs. No plan was written before the work.

## Goal

Eight tests failed intermittently, or always, while PR #3266 was verified. Four were Group A tests that are intermittent under load. Four were Group B tests in the A2A fault-injection suite on nats-server 2.15.3. The task was to find out why each failed, fix what could be fixed properly, and for Group B decide between a stale test and a regression from the code's history. A test was to be left alone if it couldn't be reproduced, and no timeout was to be raised without a reason.

## What was done

- **Python host wait deadline (product fix).** BashKit bounds each Python host call by the VM's remaining time, which is anchored after the run's own deadline. When that runs out, the call fails with `RuntimeError: Python external function exceeded max_duration`. The worker could finish before the run's biased `select!` polled its deadline timer, so a timed-out run was reported as an ordinary error. `Completed::deadline_hit` now treats a run that completes after its deadline with that stderr line as a timeout. A changeset was added.
- **SIGTERM handoff e2e (test).** The test had two races:
  - The worker clears readiness and exits about 2 ms after SIGTERM, so the 503 window is usually missed under load. A refused connection after arming now also ends the watch, and a unit test in `daemon.rs` covers clearing readiness.
  - The lease bucket keeps one message per key, so the replacement worker's Put can delete the release marker before the test fetches it by revision. The test now reads the lease subject with an ordered pull consumer, which delivers headers inline.
- **Steering (stale test).** The test paused A's next publication after the drain started. By then A had nothing to publish, so it was never parked. A noticed the removed lease, failed the turn and interrupted the prompt, which defeated the drain hold under test. A is now parked inside its publication of the root round, before the drain starts.
- **HITL request counts (stale test).** The approved `target_session_handoff` starts the handoff target agent, whose request can land at any time. The counts now include only the runner agent's requests, through `Llm::runner_requests`. #2918 had already fixed the same race in `unary/hitl.rs`.
- **Ownerless HITL foreground GET (stale test).** Shutting A down while its publisher still followed the parked invocation issued `Cancel invocation-stop:<id>`, so the resumed invocation failed. The test now waits for A to become unbusy before shutting it down.
- Daemon `completed_sessions_are_removed_from_active_map` (test): the fixture pulled the activation with async-nats `fetch()`, a no-wait pull that can return empty before the consumer sees a message the stream has just acknowledged. It now uses `batch()` with a 10 s expiry.
- Credentials `rmcp_adapter_discards_tokens_when_refresh_lease_expires` (test): its 100 ms lease TTL also had to cover acquisition, which takes four broker round trips, so the lease could expire before acquisition finished under load. The TTL is now 1 s, and the test sleeps past it.
- `.tool-versions` now pins nats-server 2.15.3, matching CI and the testing guide. Locally it pinned 2.11.6.
- The testing guide now notes that no CI job runs the fault-injection suite.

## Verification

- **Python host wait.** Before the fix: 1 failure in 11 iterations under load. After: 300/300 under load.
- **SIGTERM e2e.** Before the fix: 5 failures in 24 iterations, and 5 in 123 after a first attempt that froze the broker. After: 299/300 under load. The one failure was different: the worker consumer's `num_redelivered` never rose above its baseline within 60 s after the lease release. Its cause was not found because the worker's stderr is discarded, and the assertion was left unchanged.
- **Daemon and credentials tests.** Before the fixes: 1/300 and 2/300 under heavy load (none in about 180 earlier iterations at lighter load). After: 300/300 for both under load.
- **Steering tests.** Before the fix: 4 failures in 40 runs. After: 30/30 for all five, and again after the helper refactor.
- **HITL count tests.** Before the fix: 5 failures in 30. After: 100/100.
- **Ownerless HITL test.** Before the fix: 2 in 40 and 4 in 30. After: within the HITL 100/100 runs.
- **Full multi_replica suite, 3 runs under load.** Runs 1 and 3 had other, untouched tests fail (3 and 1); run 2 passed 124/124.
- **Pipeline:** build, fmt, clippy -D warnings (with and without `fault-injection`), quality gate (0 added) and the changeset check.

## Decisions

- **No retries added, and no timeout raised except the credentials lease TTL below.** Every fix targets the race it found. Decided by the agent, following the task's rules.
- **The credentials test's lease TTL was raised from 100 ms to 1 s.** The old value was wrong: the TTL must cover the acquisition's own broker round trips, not just the gap the test waits out. The cost is about 1 s of test time. Decided by the agent.
- **The new SIGTERM failure mode (1/300) was reported, not chased.** Its cause can't be determined without the worker's logs, and the task's rule is not to guess. Decided by the agent.
- **The Python fix matches BashKit's exact error line, and only after the run's deadline.** The alternative was treating any late completion as a timeout, which would mislabel real errors that happen to end late. Decided by the agent: a script can raise the same message, but only a run that outlived its deadline counts.
- **The SIGTERM test accepts "listener gone" as not ready, with a unit test for readiness.** Holding the 503 window open by freezing the broker was tried first. It failed because the worker's shutdown does not wait for the broker. Decided by the agent.
- **Steering and HITL failures were treated as stale tests, not regressions.** #2771 had broken compilation of the fault-injection suite, so the steering tests added in #2789 never ran in-tree. Decided by the agent from the code's history.
- **Two product behaviours were reported, not changed:** shutting down a runner whose publisher still follows a parked invocation cancels that invocation, and an owner that lost its lease but is still alive interrupts a steered drain. Both fixes were outside a small, clearly right change. Decided by the agent, following the task's scope rule.
- **Four other fault-injection flakes were not filed as issues.** Each failed once in three runs under load, in tests this branch doesn't touch. Decided by the developer.

## Learnings

- **Two BashKit time limits.** BashKit's per-call Python deadline is clamped to the VM's `ExecutionDeadline`, not to harnx's run deadline. A host call can therefore fail with its own error just after the run deadline, before harnx's timer branch is polled.
- **KV purge markers.** In a KV bucket with `history: 1`, the next Put removes a purge marker. Reading the marker by revision after a watch event is racy; an ordered pull consumer on the key's subject delivers the `KV-Operation` header inline.
- **Fault-injection Pause.** `Pause` on `Boundary::Publication` parks only a publication that actually happens. An owner with nothing to publish keeps running its ownership checks.
- **`fetch()` doesn't wait.** async-nats's `fetch()` is a no-wait pull. Right after a publish it can return empty, so a test that needs the message should use `batch()` with an expiry.
- **The fault-injection suite is not in CI.** Neither CI nor `cargo xtask affected` enables the `fault-injection` feature, so the suite can stop compiling or rot unnoticed. That happened between #2771 and this branch.
- **nats-server pin.** The local `.tool-versions` pin had drifted to 2.11.6, older than CI's 2.15.3, so `asdf which nats-server` ran tests on the wrong server.
