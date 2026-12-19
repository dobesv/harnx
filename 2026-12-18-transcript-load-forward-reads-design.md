# Faster transcript loads: forward log reads and a compaction index

Issue: https://github.com/dobesv/harnx/issues/3534 (findings comment:
https://github.com/dobesv/harnx/issues/3534#issuecomment-7832798671)

## Intent

On the staging cluster, the Web UI can take more than 10 seconds to show a
session's transcript. Almost all of that time goes to `harnx-serve` reading the
session log from NATS: about 11 sequential JetStream requests per log entry, each
of which waits a full round trip to the broker. The goal is for a long staging
session to appear in well under a second. Attach cost should depend on the
visible transcript (the part after the last compaction), not on the session's
lifetime.

The user works almost entirely in the staging Web UI, not locally, so cutting
round trips is what matters. Raw CPU and local loopback speed matter much less.

## Background: what attach does today

The streaming snapshots from #3251 (`5fbec1ca0`) traded broker reads for memory.
The design is in the #3251 plan, and `docs/development/observer-memory.md` covers
the memory contract. For one idle attach, `harnx-serve` does the following:

1. It scans the whole log from entry 1 three times. Separate code paths each run
   `LocalObserver::load` → `ReplayPlan::scan`. Each scan reads one entry per
   request (`PrefixWalk::next_after_cursor`, `MSG.GET next_by_subj`, leader
   read). The scan keeps payload-free descriptors and resolves edits, rewinds
   and compactions.
2. It refetches each visible entry about twice: once to prepare the projection
   and once to write the snapshot. Each refetch is a single
   `MSG.GET last_by_subj` through a one-record cache (`SourceReader::read`).
3. It wraps every refetch in four reads of the session's metadata record:
   `SourceReader::read` validates before and after, and so does
   `ObserverCut::read_entry` inside it. Legacy `SESSION_<hash>` sessions add a
   `STREAM.INFO` to each of those validations.

Measured with installed `harnx-serve` 0.37.1, an isolated NATS 2.15.3 broker on
loopback, and idle cohort sessions:

| Log entries | JetStream requests | Time to snapshot |
|---:|---:|---:|
| 83 | 949 | 144 ms |
| 323 | 3,589 | 412 ms |
| 1,283 | 14,155 | 2,574 ms |

A read-method spike used a 2,000-entry session of about 3.4 MB, shaped like a
real log and sharing its cohort stream with an interleaved neighbour, behind a
proxy that adds about 2.4 ms of round-trip time:

| Read method | 2,000 entries | 10,000 entries (17.6 MB) |
|---|---:|---:|
| Ephemeral ordered consumer, forward, filtered to the session | 18 ms | 54 ms |
| Same, `headers_only` | 14 ms | 42 ms |
| Batched `DIRECT.GET` (256 per request) | 41 ms | 214 ms |
| Point reads, 16 in flight | 406 ms | 2,052 ms |
| Point reads, sequential (today) | 4,676 ms | — |
| `next_by_subj` walk, sequential (today) | 4,678 ms | — |

The spike script is at
`/tmp/claude-1000/s/045128115185/scratchpad/spike/read_bench.py`. Loopback hides
bandwidth limits, so staging will spend more time moving bytes than these numbers
show.

## Goals

- **One bulk forward read per pass.** Attach reads a session's entries through a
  forward bulk read, not one request per entry.
- **Start at the last compaction in effect (PR 2).** The snapshot is built from
  the last compaction still in effect, not from entry 1, guided by a per-session
  compaction index.
- **Shared index for browse-back (PR 2).** The "before compaction X" view and
  live compaction refreshes find their read range from the same index.
- **No per-entry metadata checks.** Keep only the identity checks that come free.
- **One scan per attach.** The code paths that each load an observer today share
  one read.
- **No client-visible change.** The snapshot keeps its messages, IDs, sidecars,
  compaction markers, controls, approvals and interactions, so `@ag-ui/client`
  and the Web UI need no changes.
- **Measured before and after.** The measurement harness works again against
  cohort sessions, and it reports request counts and timing at a simulated
  staging latency.

## Delivery: two PRs, one at a time

The user chose this split. The second PR starts from `main` after the first
merges.

**PR 1: forward reads everywhere.**
- Add the forward log reader, and switch every per-entry read in
  `ReplayPlan::scan`, `advance`, projection and `SourceReader` to it. That
  includes the plans serve's prompt admission and follow code build
  (`nats_session/observed/{admission,append,follow}.rs`), so prompt sends get
  faster too.
- Drop per-entry metadata checks.
- Share one scan per attach.
- Fix the measurement harness.
- Every plan still reads from entry 1, so nothing changes in what is computed:
  pending prompt, approvals, interrupted and stalled state, last turn, admission
  age, `materialize_entries`, and the snapshot.
- Expected effect: the staging wait drops from 10+ s to a few hundred
  milliseconds. The cost becomes bytes moved, not round trips.

**PR 2: compaction index and start-at-compaction for the snapshot.**
- Add the compaction index.
- Build the transcript messages, their sidecars and the compaction marker from
  the last compaction in effect.
- Use the index for browse-back and for compaction refresh.
- Everything that looks at turn state keeps reading the full log through PR 1's
  forward reader: pending prompt, approvals, interactions, interrupted and
  stalled state, last turn, admission age, serve's prompt admission and follow,
  and `materialize_entries`. A turn left pending across a mid-turn compaction
  therefore needs no special handling.
- Expected effect: the snapshot's own passes cost the visible transcript, not
  the session's lifetime. The full-log read that remains is one forward stream.
- Starting those turn-state derivations at the compaction too was option (b).
  The user decided against it for now; it's a possible later step.

## Non-goals

- **Web UI fixes.** These are the 250 ms first-attach timer, unmemoized contexts,
  the double render on coalesce keys, and sub-agent metrics attaches. They get a
  separate follow-up design and PR.
- **Headers-only scans** and the entry-type header writers would need. This is a
  later optimization; see Follow-ups.
- **New AG-UI events, progressive rendering, or changes to the snapshot wire
  shape.**
- **Worker, CLI and TUI log loading** (`NatsSessionLog::load_events_async`). It
  also walks cohort logs one entry per request and would benefit from the same
  forward reader, but it's a separate follow-up.
- **A long-lived consumer per attached viewer.** Live follow keeps today's
  mechanism (see Decisions).

## Anti-goals

These would make the work a failure even if it got faster:

- **Letting a deleted-and-recreated session damage anything that lasts.** This is
  rare, so a recreate *during* an attach may fail that attach or show stale
  content until the user reloads. What must hold: no append lands in the wrong
  log (appends stay fenced), and no cached state (a warm actor's observer, or
  PR 2's index) keeps serving the old incarnation or stops the new one from
  loading.
- **Trusting a stale or wrong index for the messages shown.** A missing, stale,
  foreign, corrupt or old-version index may make attach slower, but never changes
  which messages appear. Archive bounds are the one exception (see Compaction
  index).
- **Holding a whole session in memory.** Memory per attach must stay bounded the
  way #3251 required: descriptors plus about one record's payload. The full log,
  and even the full visible transcript, must not be held.
- **Generated message IDs changing between attaches** of the same cut. The client
  merges snapshots by ID.

## Constraints

- **Both log layouts.** Cohort sessions are entries `<prefix>.<n>` in a shared
  `SESSIONS_<date>_<label>` stream, numbered from 1 without gaps, with message
  IDs `<storage key>:<incarnation>:...`. Legacy sessions each have their own
  `SESSION_<hash>` stream, sequences only. `docs/development/sessions.md`
  describes both, and the forward reader must handle both.
- **Leader reads.** Reads are leader-served on purpose (stale-reads fix #2281).
  A JetStream consumer reads from the stream it's created on, so this is kept.
  Batched `DIRECT.GET` would read from replicas, which is one reason it's ruled
  out.
- **Durable log entries are a protocol.** This design adds no `SessionLogEntry`
  variant. The index is a new KV record that only readers write, so mixed
  versions are safe: older readers ignore it.
- **Identity contract.** #3251 required every read to be bracketed by
  metadata-record and broker identity checks. The user relaxed this: see
  Identity.
- **Generated IDs.** `descriptor::generated_id` hashes the seed (storage key,
  metadata `created_at`, log identity, the cut's upper bound), the entry's source
  coordinates and a slot. It doesn't depend on where a scan starts, so starting
  at a compaction keeps IDs stable. This must stay true.
- **Mutations can reach behind a compaction.** `EditEntries { from, to }` can
  replace any range, including a `Compress` entry (see
  `transcript_view/tests/edited_compactions.rs`). `Rewind { after_seq }` can land
  before a compaction and undo it. `Clear` resets the view. The last compaction
  "in effect" is whatever the existing mutation logic (`apply_log_mutation`,
  `default_view_boundary`) says after every mutation through the cut.
- **Kept messages are written again after `Compress`**
  (`transcript_view/kept_count.rs`). The visible transcript after a compaction
  needs no entries from before it, except possibly controls (see Open items).
- **Use the existing toolchain:** async-nats 0.53, NATS 2.15.3, the tokio/anyhow
  conventions, and the rustqual gate.

## Approaches considered

1. **Parallel point reads.** Keep `MSG.GET` per entry with about 16 in flight
   and a byte-bounded read-ahead. It needs no stream changes, but it's about 20×
   slower than a consumer in the spike and still costs one round trip per entry
   divided by the parallelism. Rejected.
2. **Batched `DIRECT.GET`.** One request returns up to a byte limit of entries.
   It's fast (2–4× a consumer), but async-nats 0.53 has no API for it, it needs
   `allow_direct` on every cohort stream, and it may read from replicas.
   Rejected.
3. **Forward ordered consumer plus a compaction index (chosen).** Native NATS
   forward streaming is the fastest method measured. The index turns "where does
   the visible transcript start" and "where does the archive before compaction X
   start" into lookups, so no backward scan is needed. NATS can't read backwards,
   and a backward scan would be one request per entry.

The user chose approach 3. They first proposed scanning backwards to find the
last compaction and the edits. The spike showed forward streaming is two orders
of magnitude faster than any per-entry method, which led to the index instead.

## Design

### Forward log reader (PR 1, harnx-runtime `nats_session_log`)

A new reader streams one session's entries in order over an inclusive range
`[from, to]` of entry numbers, or legacy stream sequences:

- **Consumer.** It uses one ephemeral ordered consumer on the session's stream,
  filtered to the session's subjects: `<prefix>.*` for cohort, the stream's own
  subject for legacy. It starts at `from` and stops after `to`.
  - For cohort, the reader finds the stream sequence of entry `from` with one
    `last_by_subj` read, then starts the consumer there.
  - The builder chooses pull or push with flow control. The memory bound below
    must hold either way.
- **Backpressure.** Entries are yielded as an async stream. The consumer
  delivers only as fast as the caller pulls: a byte-bounded pull batch, or push
  flow control with a small client buffer. A slow HTTP reader pauses the
  consumer; it doesn't fill memory.
- **Checks on every entry:**
  - Cohort: the message ID's incarnation (as `check_incarnation` does today), and
    that numbers run consecutively from `from`. A gap or a foreign entry fails
    the read with `ObserverIdentityLost`, after the record recheck
    `lost_entries` does today.
  - Legacy: sequences are increasing and the stream is the pinned one. A deleted
    stream ends the consumer, which fails the read.
- **Cleanup.** The consumer is deleted when the read finishes or is dropped, and
  it has a short inactivity threshold as a backstop.
- **Replaces per-entry reads on the attach path.** It replaces `PrefixWalk` and
  the per-entry `read_window` / `read_entry` loops used by `ReplayPlan::scan`,
  `advance` and projection. Point reads remain only for jumps to edit records
  (below).

### Compaction index (PR 2)

This is a per-session KV record: a new key in the `harnx_sessions` bucket beside
the session's `meta` and `activity` keys, for example `sessions/<key>/log_index`.
It holds:

- **Identity:** metadata `created_at` and the log identity (cohort location and
  incarnation, or legacy stream `created_at`). An index whose identity doesn't
  match the current cut is ignored and rebuilt.
- **`indexed_through`:** the highest entry number the index covers.
- **Boundary candidates:** the entry number of every raw `Compress` and `Clear`,
  with the archive bounds `record_archive` computes today (`ArchiveBounds`).
- **Mutations:** every `EditEntries` (entry number, `from`, `to`, replacement
  count) and `Rewind` (entry number, `after_seq`).

It grows by about three integers per compaction and two to four per mutation.
For a long session that's kilobytes, not megabytes.

**Maintenance:**
- **Readers keep it current.** On attach, a reader reads the index, then extends
  it by scanning `[indexed_through + 1, H]` forward. If it learned anything new,
  it writes the index back with a compare-and-set on the KV revision. On a
  conflict it re-reads, and if the other writer covered more, uses theirs. It
  never blocks the attach on the write.
- **Format version.** The record carries a format version, and readers ignore
  any other version and rebuild. A bug in how the index is written is fixed by
  bumping the version.
- **What the scan rechecks and what it trusts.** Candidate positions and
  mutations are rechecked: the start choice reads entry `C` and confirms it is a
  `Compress` or `Clear`, and the scan over `[C, H]` sees every later mutation. An
  index with the right identity and version is trusted for the archive bounds of
  compactions before `C`. No entry in `[C, H]` can confirm those bounds, because
  a `Compress` holds only its prompt. They affect only the compaction marker and
  the browse-back range, never the messages shown. (My call: a format version
  costs nothing. The alternative, recomputing bounds from the log on every
  attach, would bring back the whole-history read this design removes.)
- **Never assumed complete.** Every attach scans from the start point to the
  cut's upper bound anyway, so it sees any compaction or mutation written after
  `indexed_through`. A missing index means "scan from entry 1 and build it." That
  is one forward stream, tens of milliseconds even for 10,000 entries.

### Attach: building the snapshot from the compaction (PR 2)

Steps 4 and 5 apply to the plan the transcript messages, their sidecars and the
compaction marker are built from. Turn-state derivations use a full-log plan
(see Delivery).

1. **Capture the cut.** This works as today: metadata identity, log identity and
   upper bound `H`.
2. **Extend the index** to `H` as above.
3. **Choose the start.** Take the latest boundary candidate `C`. Check every
   mutation in `(C, H]`, using the index for the part up to `indexed_through` and
   the extension scan for the rest. If any mutation targets an entry at or
   before `C` (an edit whose `from <= C`, or a rewind whose `after_seq < C`), `C`
   may not be in effect, so move to the previous candidate and repeat. With no
   candidate left, start at entry 1. Edits and rewinds are rare, so this almost
   always picks the last compaction on the first try.
4. **Build descriptors.** Do a forward pass over `[C, H]`, producing the same
   payload-free descriptors, effective order, default-view boundary, compaction
   layout, context tokens, attention sequence and controls metadata that
   `ReplayPlan::scan` produces today. Before the scan reaches `C`, seed the
   archive bounds from the index; the scan used to record them on its way from
   entry 1. The resulting default-view boundary must equal what a full scan from
   entry 1 would compute. Tests must pin this.
5. **Write the snapshot.** Do a second forward pass over `[C, H]` in raw order,
   emitting groups in effective order. A replacement's content lives in its later
   `EditEntries` record, so when effective order needs one, do a point read of
   that edit record. Keep it cached while consecutive replacements come from the
   same edit, as `SourceReader` does with one record today. Skip raw entries the
   effective order dropped. Memory stays at descriptors plus about one record,
   as #3251 required.
6. **Sidecars.** Reasoning, attachments, tool-coalesce keys, controls and usage
   come from the same descriptors and passes. No extra full passes.

The two forward passes over `[C, H]` cost tens of milliseconds even at
staging-like latency. A one-pass variant that buffers payloads up to a byte cap
is possible but not needed; it's left out.

### Identity (PR 1)

The user's call: deleting and recreating a session mid-attach is too rare to
spend effort on. That attach may error or show invalid data, and a reload fixes
it. Keep only what is free or already there:

- **Cut capture** validates the metadata record and log identity, as today.
- **Paging** (`read_window`) keeps its existing check before and after each page
  of up to 1,000 entries.
- **Per entry, in the stream:**
  - Cohort: the incarnation in each entry's message ID, and consecutive
    numbering.
  - Legacy: the stream is opened once and checked against the pinned creation
    time.
- **`SourceReader`** makes no metadata checks per record and adds no closing
  check.

**What must still hold:**
- Appends stay fenced, so nothing lands in the wrong log.
- A warm actor reloads from scratch when its session's identity changes; it
  never advances the old plan.
- PR 2's index is ignored when its identity doesn't match.

### One scan per attach (PR 1)

An idle attach scans three times today. Before any optimization, trace the
three `window_records=` scans in the serve debug log to their callers. Likely
candidates are `SessionActor::load_history_snapshot` via `refresh_for_request`,
the guarded `Subscribe` path, and `follow_external_work` /
`ag_ui_local::build`. Then make them share one `ReplayPlan`, or one cut, per
attach. Acceptance: the harness shows one forward read per pass per attach.

### Live follow and compaction refresh

- **Live follow keeps today's mechanism:** advisories, the session actor's
  broadcast, and durable polling through `ReplayPlan::advance`. Only `advance`'s
  reads change, to the forward reader over `(previous H, new H]`.
- **Compaction refresh** (`LocalOutput::compaction`, `LocalEvent::Compaction`,
  remote follow hydration) uses the index and the forward reader instead of a
  full `LocalObserver::load` from entry 1.
- **No new detection of edits or rewinds during follow.** Local follow refreshes
  the snapshot only on `SessionEvent::CompactingCompleted` today. An
  `EditEntries` or `Rewind` appended by another writer (for example the TUI)
  while a Web UI tab follows shows up at the next attach or refresh, as now.
  Adding that detection is a follow-up. It would need no new AG-UI event:
  `@ag-ui/client` 1.0.5 applies a `MESSAGES_SNAPSHOT` by message ID, dropping
  missing IDs, replacing matching ones and appending new ones. (My call: the
  user's idea of sending edits as fresh snapshots describes how it would work,
  not something this work builds.)

### Browse-back (PR 2)

The "before compaction X" view (`session/history` and the archived-history
endpoints) looks up X and the previous boundary candidate in the index, then
reads that range with the forward reader. No backward scan.

### Measurement harness (PR 1, extended in PR 2)

Fix `scripts/observer-memory/measure.py` for the cohort layout. The patched copy
at `/tmp/claude-1000/s/045128115185/scratchpad/harness/measure.py` shows how:
- read the session's `sessions/<key>/meta` record
- create the cohort stream
- publish entries to `<prefix>.<n>` with `<key>:<incarnation>:...` message IDs
- tap `$JS.API.>` and break the count down by request type

Add the following, and record before/after numbers in
`docs/development/observer-memory-results.md`:
- a latency proxy (as in the spike), so a run reports time at a staging-like
  round trip
- a fixture with compactions and at least one edit and one rewind
- request-count assertions

## Acceptance

**PR 1:**
- **Request count.** An idle attach of N entries makes O(1) JetStream API
  requests plus one bulk read per pass. It must not make one request per entry,
  and it makes no per-entry metadata reads.
- **Speed.** With the harness at a 2.4 ms round trip, a 2,000-entry session
  appears in under 300 ms.
- **Unchanged snapshot.** The snapshot equals today's for the same cut,
  including edits, rewinds and compactions. After a delete-and-recreate, the
  next attach shows the new session. Prompt admission and turn-state results are unchanged.
- **Bounded memory.** Peak and retained memory are no worse than the #3251
  results at equal fixture sizes.

**PR 2:**
- **Request count.** For an idle cohort session of N entries with its last
  compaction at C, an attach makes O(1) JetStream API requests, plus one bulk
  read per pass over `[C, H]` and one point read per edit record used. It must
  not make one request per entry.
- **Speed.** The snapshot passes for a session whose last compaction leaves 200
  visible entries cost about the same as for a 200-entry session. The full-log
  read for turn state stays one forward stream.
- **Unchanged snapshot.** The snapshot content, IDs, sidecars and compaction
  markers equal today's for the same cut. The existing #3251 equality check in
  `compare.py`, plus new cases for edits, rewinds that undo a compaction, edits
  that replace a `Compress`, and a deleted-and-recreated session, all pass.
- **Bounded memory.** Peak and retained memory per attach are no worse than the
  #3251 results at equal fixture sizes.
- **Bad index.** A wrong, foreign, stale, old-version or missing index gives the
  same messages as no index.

## Decisions (and who made them)

- **Chosen by the user:**
  - Two PRs: forward reads everywhere first, then the index with start-at-C for
    the snapshot only (option a, over one plan starting at C for everything).
  - Forward reads plus a compaction index, over backward chunked scans or point
    reads, after seeing the spike.
  - Relaxing identity checks: a recreate mid-attach may fail or show stale
    data until reload, as long as nothing persistent is damaged.
  - Starting from the last compaction in effect.
- **My calls, with reasons:**
  - **Live follow stays on advisories plus polling, not a long-lived consumer per
    viewer.** Each open tab and each running sub-agent's metrics view would hold
    a broker consumer, and broker resource use is already a concern (#3250). The
    user proposed "watch for new items" with the same consumer. That's possible
    later, as one consumer per session actor, but it isn't needed for load time.
  - **Two forward passes, not a byte-capped single pass.** Each pass costs tens
    of milliseconds, and two passes keep #3251's memory contract.
  - **Readers maintain the index, not writers.** No writer or protocol change, it
    works for sessions that already exist, and correctness never depends on it.
  - **The index lives in the `harnx_sessions` KV bucket.** It's shared by all
    serve pods and survives pod restarts. Its identity fields stop a recreated
    session from using it.
  - **Web UI fixes go in a separate follow-up PR** (one PR at a time).

## Open items for the builder

- **Which plan feeds each sidecar (PR 2).** Approvals, interactions and
  surfaces come from the full-log plan. Decide per sidecar and per control
  event, keeping the snapshot equal to today's.
- **Unknown entries before C.** `has_raw_unknown` is set by an `Unknown` entry
  anywhere in today's full scan. Starting at C ignores unknown entries before
  it. Confirm with the attention-repair code that this is acceptable, which seems
  likely.
- **Legacy streams that dropped early records** (retained tail below the upper
  bound). Make sure index positions before the stream's first sequence are
  handled.
- **Consumer mechanics:** pull or push with flow control, buffer sizes, inactive
  threshold, and how the reader finds entry `from`'s stream sequence.
- **Index format:** exact key name and encoding, and how big a session's index
  may grow before it's capped. Past a cap, fall back to scanning.
- **Remote follow** (`ag_ui_remote_follow`): check its load and hydration paths
  pick up the shared scan and forward reader.

## Follow-ups (separate work)

- **Web UI load fixes:**
  - start the first attach immediately instead of after the 250 ms timer
  - memoize the `UsageContext` and `PendingContext` values and `ToolCallCard`
  - flush the snapshot after `history_tool_coalesce`
  - don't attach to sub-agents just for metrics
- **Headers-only index scans.** Writers add an entry-type header, and range
  headers for mutations, so building the index moves almost no payload bytes.
  Writers must deploy after readers.
- **Worker, CLI and TUI loading through the forward reader**
  (`load_events_async`, `entries_after`).
- **A shared live consumer per session actor**, if advisory-plus-polling follow
  proves to be a bottleneck.
