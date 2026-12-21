# Session log batched loads (PR 1 of #3591): design

## Intent

Workers, the CLI and the TUI load a session log one JetStream request per
entry, and a worker activation loads the whole log 21 times. On `main`
(357853ef3), a 1,283-entry session at a 2.5 ms round trip takes 72 s from
prompt to the first model request, with ~28,800 requests. Serve already reads
logs in batches through `ObserverCut::read_forward` (#3573). This PR gives
every other reader the same batching, underneath the existing loaders, so the
~130 call sites need no change.

## Goals

- Whole-log and long-range loads (`load_events*`, `cohort::latest`, windows
  through `cohort::walk`, legacy `read_range`) cost a few requests per 512
  entries or 1 MiB instead of one per entry.
- Same answers as today: same entries, same order, same `Walked`, `Latest`
  and `None` results, same detection of a prefix emptied and rewritten
  mid-walk, legacy holes still skipped.
- Measured: the t256 cell (1,283 entries, 1 ms one-way delay) drops from
  72 s to ~2 s or less, and from ~28,800 requests to a few hundred.

## Non-goals

- Reading the log once per activation (PR 2 of #3591), TUI changes, worker
  connection reuse.
- Legacy window scans (`fetch_scan_entry`): legacy sessions are no longer
  created, so they stay per-entry.
- Changing serve's forward reader behaviour.

## Anti-goals

- Missing or extra entries under a lagging replica, a rewrite, or a
  consumer failure. Batching is an optimisation: whenever it can't finish,
  the old per-entry reads finish the job.
- Consumers left on the broker after a read. That includes CLI loads, which
  run on a temporary runtime that is dropped as soon as the load returns.

## Approaches

1. **Batched consumer under the walk (chosen by the developer).** Swap the
   engine under `cohort::walk` and legacy `read_range` for the forward
   reader's consumer machinery, shared rather than copied.
2. Move callers onto `ObserverCut::read_forward`. Rejected: every call site
   would need observer and metadata plumbing.
3. Batched direct gets. Rejected: any replica answers them, which breaks the
   leader-read rule from #2281.

## Design

- **Shared consumer.** Move `observer/forward/consumer.rs` up to
  `nats_session_log/` so the observer forward read, the cohort walk and the
  legacy range read all use it. Behaviour is unchanged.
- **Cutoff.** A range of `READ_BY_NUMBER_MAX` (3) entries or fewer reads by
  number, as today. That is the value serve's `WINDOW_BY_NUMBER` already
  uses, and both share one constant. Incremental polls create no consumer.
  Every consumer create and delete is cluster work, which is another reason
  to keep polls off this path.
- **Cohort walk.** After the existing `find_entry(first)` lookup, open a
  consumer on `<prefix>.*` from just after that entry's stream sequence, or
  from sequence 1 when it is missing, as the per-entry walk already does.
  Feed every delivered message through the existing `WantedRange::admit`.
  When the consumer has nothing more, fails to open, or fails mid-read,
  continue with per-entry `next_by_subject` leader reads from the cursor.
  That covers a consumer on a replica that lags the leader-read tail.
- **Legacy range.** The same, filtered to the session's subject, from
  `start`. Each delivered stream sequence up to `last` is taken. Any
  shortfall or failure finishes per sequence from the cursor, which skips
  holes as today.
- **Consumer clean-up.** A walk that ends, whether it went through, stopped
  short or broke, waits for its consumer's delete, bounded by
  `READ_TIMEOUT`. The background delete on drop remains as the backstop for
  cancellation.
- **Stale comment.** The `read_all_from` doc comment says pull consumers
  "proved flaky". That was async-nats `fetch`; this reader uses no-wait pulls
  on its own inbox and falls back per entry on a short read. The comment
  gets updated.

## Verification

- Request-count bounds: a 500-entry whole-log load makes ≤ 20 API requests
  for both cohort and legacy logs, and a ≤ 3-entry load creates no consumer.
- A broker whose `CONSUMER.CREATE` is mapped to nothing still loads every
  entry through the per-entry fallback.
- A prefix purged and rewritten mid-walk still ends `Short`.
- On a three-node cluster, an R3 cohort log read from another server right
  after its appends returns every entry (read-your-writes).
- Re-measure the same harness cells as the baseline on #3591.

## Left to the builder

The exact type split inside `PrefixWalk`, test file placement, and how the
legacy range shares its fallback loop.
