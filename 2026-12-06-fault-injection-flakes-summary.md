# Fix the remaining fault-injection and SIGTERM handoff flakes: work summary

Written at delivery from the working session, the branch's commits and diff, and the stress-run logs; no plan was written before the work. It follows up #3283, which fixed the first eight flakes seen verifying #3266.

## Goal

While verifying #3266, five more tests failed intermittently: four in the A2A fault-injection suite, which CI never builds, and the worker SIGTERM end-to-end test. The developer asked for them to be fixed after #3283 merged. The rule from the original brief still applied: reproduce each failure under load before fixing it, and don't raise a timeout, add a retry or loosen an assertion without saying why the old value was wrong.

## What was done

- **Worker shutdown (product fix).** On a named NATS cluster a worker holds two connections: the JetStream context the activation consumer came from, which carries every ack and NAK, and a separate plain client. On SIGTERM the worker NAKs its in-flight activation so another worker can take it straight away, then flushed only the plain client. The process could exit with the NAK still buffered, and the next worker waited out the 30-second ack wait. `flush_shutdown_disposition` now flushes the JetStream connection, and the end-of-shutdown flush flushes both.
- **SIGTERM e2e test.** It asserted the handoff by comparing the consumer's `num_redelivered` before and after. It now waits for JetStream's `MSG_NAKED` advisory for the workers' consumer.
- **`cancel.rs`.** It now polls until the outbox marks the canceled task's final event published, rather than reading the context once after CancelTask returns.
- **HITL recovery tests (`a2ui`, `interaction`, `regressions`).** A new `shutdown_parked_owner` helper waits until replica A's publisher has detached from the parked invocation before shutting A down.
- **`mixed_version.rs`.** It polls GetTask until the task leaves WORKING, rather than asserting on the first read after the runtime completes.
- **`nats_middleware_handoff.rs`.** It gained the `user_surfaces` field that #3242 added to `ToolOutput`. The file compiles only with `--features fault-injection`, so the gap went unnoticed.
- **Docs.** `docs/development/nats.md` now says that acks are fire-and-forget on the consumer's own connection, and how to observe a NAK in a test. `docs/development/testing.md` notes that harnx-runtime's fault-injection tests need a manual Clippy run.

## Verification

- **SIGTERM e2e test, stressed under 24 busy loops on a shared, already-loaded machine.**
  - With the old `num_redelivered` assertion: 1 failure in 300.
  - With the advisory assertion but without the product fix: 53 failures in 300.
  - With both: 0 failures in 300.
  - A nats-server `-DV` protocol trace of a failing run showed the worker's connection closing with no `-NAK` ever published on the ack subject. The connection the worker did flush was a different one.
- **Fault-injection tests, 60 iterations under load.**
  - `cancel`, `a2ui`, the ownerless repair test and both interaction tests passed 60 of 60.
  - `mixed_version` background failed 16 of 60 before the change. Afterwards, foreground and background together passed 40 of 40, and a background-only run of 60 failed 4 times, all from a product race described below.
- **Full pipeline.**
  - Workspace build and Clippy (default, and with `fault-injection` for harnx-a2a-server and harnx-runtime) are clean, and so is `cargo fmt`.
  - `cargo nextest run --workspace` (what `cargo xtask affected` selected) passed 10,862 of 10,862.
  - The A2A `multi_replica` fault-injection suite passed 124 of 124.
  - `cargo xtask quality` reported 0 added or worse and 4 resolved; `check_changesets.py` passed.
- **Independent review.** Gemini (gemini-4-hydrogen) reviewed the product file through OCR and had no findings. OCR doesn't review test paths.

## Decisions

- **Fix the shutdown flush in the product rather than accept slow handoffs in the test.** The alternative was to wait out the ack wait in the test. The agent decided: the fix is two small flush changes, and a trace showed the NAK never left the process. The developer's brief allowed small, clearly right product fixes.
- **Assert the handoff with the `MSG_NAKED` advisory instead of `num_redelivered`.** The alternative was to keep the gauge comparison with a different baseline. The agent decided: the gauge falls when a redelivered message is acked, so an earlier scenario's ack could cancel this one's redelivery out. The advisory then exposed the product bug at a much higher rate.
- **Also flush the JetStream connection at the end of shutdown.** The agent decided this, beyond the NAK path: a plain ack is fire-and-forget on the same connection, so an activation completing during shutdown could lose its ack the same way.
- **Work around runner shutdown cancelling a parked invocation in the tests, without fixing it.** The agent decided: `Runner::shutdown` interrupts a turn its publisher still follows, even after the publisher has set `suspending` at the input-required boundary. Changing shutdown semantics isn't a small fix. Reported to the developer instead.
- **Leave the background-sweep race in `mixed_version` unfixed.** The agent decided: B's sweep can interrupt a resumed, unowned interaction-owned continuation, because those continuations never record a `last_decision`, so recovery treats them as owner lost ("interrupted by server restart"). The race is product behaviour unchanged since #2768. Reported rather than fixed.
- **Leave the parked-deadline tests' 3-second run timeout alone.** The agent decided: they failed twice in 60 under extreme load, before any of this branch's code runs, so the cause is load sensitivity, not a test race.
- **Fix the `nats_middleware_handoff` compile error on this branch.** The agent decided: it's a one-field fix in the uncompiled fault-injection code this branch is about.

## Learnings

- A NATS consumer's `num_redelivered` is a gauge, not a counter: it counts redelivered messages not yet acknowledged. Tests that compare it across an ack are unreliable.
- `Message::ack` and `ack_with` only queue a publish on the consumer's own connection, and returning `Ok` doesn't mean the server got it. Before exit, flush that connection specifically.
- On a named cluster, `nats_jetstream()` and `nats_client()` each open a connection of their own. A managed local broker shares one, which is why this rarely shows outside the e2e test.
- nats-server sends no NAK advisory when nobody subscribes, and it ignores a NAK silently once the message has left pending or the delivery sequence is out of range. A missing advisory therefore can't tell a lost NAK from an ignored one. A `-DV` protocol trace can.
- `scripts/nextest-sandbox` clears the environment apart from an allowlist. A debug switch for a test needs a `NEXTEST_` prefix to get through.
