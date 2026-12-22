# One log view per worker activation (#3591, PR 3)

## Intent

A worker activation reads its session's whole log 21 times before the
first model request, from 21 independent call sites: the activation
preflight, the runtime's coverage check, the prompt-admission lookup, the
middleware, deadline and handoff recovery checks (several times each), the
session turn, the turn input and the agent loop. After #3596 each read is a
handful of batched requests plus decoding every entry; on a 256-turn
session (1,283 entries, 2.5 ms round trip) they cost about 0.9 s of the
~1.2 s before the model request. Make those reads share one copy of the log.

## Goals

- Every whole-log read of a cohort session made while the session's
  activation runs costs one tail read when the log hasn't changed, and a
  tail read, one entry check and a walk of the new entries when it has.
- No call site changes.
- The answer is always what a full read at the same tail would return.

## Non-goals

- Legacy (per-session stream) sessions: they keep the current path.
- Ranged reads (`load_events_after_async`), the required read used by fixed
  admission, serve, the CLI and the TUI.
- Cutting the number of call sites.

## Anti-goals

- A cache that outlives the activation or serves a deleted and recreated
  session's old log.

## Approaches

1. **Held view (chosen by the developer).** The activation holds a view of
   its session for its whole length; while one is held, the whole-log
   cohort reads in `NatsSessionLog` go through it. No call site changes;
   the view can't outlive its activation.
2. Pass a view object to every backend the activation builds. Clearer data
   flow, but about ten construction sites plus three direct log handles
   change, and a missed site silently keeps full reads.
3. Rework each consumer to reuse entries it was handed. Most invasive, and
   new call sites bring the reads back.

## Design

- A process-wide registry maps a session's storage key to a held view with
  a holder count. `hold_log_view(storage_key)` returns a guard; dropping the
  last guard removes the view and its copy.
- A view's copy is the location it was read from, the decoded entries, and
  the newest entry's number and stream sequence.
- A whole-log read of a cohort location (`load_events_async`,
  `load_events_latest_async`, `load_events_at_least_async`) with a view
  held reads the tail. Then:
  - same location and the same newest entry (number and stream sequence):
    the copy;
  - same location, a higher tail number, and the copy's newest entry still
    stored at the same stream sequence: walk the entries after it up to
    the tail and append them;
  - anything else (another location or incarnation, a lower or equal tail
    number at another sequence, the newest entry gone or rewritten, a walk
    that doesn't reach the tail): a full read that replaces the copy;
  - no tail: the copy is dropped and the read answers as before.
- Reads of one view are serialized by an async mutex; the copy is cloned
  out to each caller.
- The worker takes the hold when it claims an activation (on admission and
  from a parked busy waiter) and moves it into the spawned session task, so
  the view lasts until the session task ends. (Revised after review; see
  Decisions.)

## Left to the builder

- Module placement and names.
- Test shapes, as long as they pin: unchanged log costs one request;
  appended entries are picked up; a purged and rewritten prefix and a new
  incarnation both read the new content; the view is gone after the last
  hold drops.

## Decisions and learnings

Written from the conversation, the branch's commits and diff, the harness
measurements and the independent reviews.

### Decisions

- **Scope this PR to one shared log view per worker activation.** The
  alternatives were passing a view object to every backend, or reworking each
  consumer to reuse entries. The developer picked the held view, as
  recommended, because no call site changes and the view can't outlive its
  activation.
- **Key the registry by storage key, and check location, tail number and
  tail stream sequence on every read.** The agent decided this. A recreated
  session has a new incarnation, so it never matches an old copy.
- **Before walking new entries, check that the copy's newest entry still has
  the same stream sequence.** The agent decided this. It catches a prefix
  purged and written again past the copy, which a tail check alone misses.
  The tests show a mutation that skips the check fails.
- **Leave out legacy logs, ranged reads, the required read, serve and the
  TUI.** The agent decided this, to keep the change small. Those reads don't
  sit on the worker's path to the first model request.
- **Take the hold in `attempt_reserved_claim` and move it into the session
  task on `ClaimedActivation`.** At first the hold sat in `handle_activation`
  with a second hold in the session task. Both independent reviewers (GPT and
  Gemini) pointed out that a parked busy waiter's claim then had no view.
  Gemini suggested this shape, and the agent adopted it. It covers both claim
  paths with a single hold. Pulling the lease-acquired logging out into a
  helper kept the function under the length limit.
- **Record the server id in the copy.** GPT's review raised this, and the
  agent adopted it. The location cache already keys by server, and a copy read
  through one server isn't reused through another. GPT also raised a stream
  deleted and recreated with the same sequences. The agent rejected that: a
  full read can't tell such a rewrite apart either.
- **Keep a copy only from a stream with `deny_delete`.** GPT's review pointed
  out that hand-made and old development streams allow single-message
  deletes, which the newest-entry check can't see. The agent adopted the
  check, which costs one `STREAM.INFO` per full read. A mutation test shows it
  is needed.
- **Free a dropped copy outside the registry lock.** GPT's review raised
  this, and the agent adopted it.
- **Give each caller its own clone of the copy rather than an `Arc`.** The
  agent decided this. The callers take owned `Vec`s, so no call site has to
  change, and a clone costs far less than decoding.

### Learnings

- An async backtrace shows only the leaf future and the task root, not who
  awaited the read. To find the 21 call sites, we temporarily replaced each
  load function with a `#[track_caller]` sync wrapper that logs
  `Location::caller()` and returns the original future.
- Measured from prompt to first model request at 2.5 ms RTT, with runs
  interleaved: 256 turns went from 1,295 ms to 596 ms, and 64 turns from
  739 ms to 433 ms. Requests at 256 turns fell from 579 to 448. Consumer
  creates fell from 32 to 12; where the remaining 12 come from wasn't
  traced.
- One full-suite run failed
  `unary::hitl::unary_hitl_unrecognized_text_and_data_have_no_durable_or_model_effect`.
  It passed on the re-run and 40 times in a row under stress, so the cause
  wasn't found.
