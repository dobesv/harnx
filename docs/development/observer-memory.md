# HTTP observer memory

Attach and follow stream the existing snapshot protocol without retaining a
second full transcript in each observer. A wake-up `/events` subscription
reads advisories and the session's metadata record. Attaching to a cohort
session reads its newest entry once, to bound the cut; the identity checks on
the subscription's ticker and on advisory intake read only the record, plus
one stream info request for a legacy session. Standalone
`session/get`, `session/history`, legacy history GET and attachment endpoints
remain on-demand materialized APIs outside this resource claim. Worker execution
Sessions, CLI and TUI loading are unchanged.

[Measured before/after results](observer-memory-results.md) cover 35 paired
production-route cells, with [all phase measurements](observer-memory-results.csv).

## Ownership and limits

An observer retains an incarnation-bound physical cut, raw/effective entry
descriptors, generated IDs, and control identities. These grow with history and
identity/control strings. Projection refetches payloads through a one-record
cache and emits one settled message/tool group at a time. Largest raw record or
edit, assembled tool round, long pending round, and aggregate approval state
remain payload floors. This is not constant memory.

Per-entry checks run in the stream: a cohort entry's incarnation and numbering,
and a legacy stream's identity. Metadata checks run when a cut is captured, around each
`read_window` page, and after each page of a replay scan (up to 1,000 entries),
not around each record. A session
deleted and recreated during one attach may fail that attach or show stale
content until reload. Appends stay fenced, and warm actors reload on an identity
change. A warm actor reads only the entries after its cached cut, and falls back
to a read from the start when it can't advance: an identity change, or a legacy
stream that holds fewer entries through the new cut than the advanced plan would
name, which happens when records below the cached cut were deleted. So a plan
naming a deleted record is never carried into the next attach.

A forward read adds the rest of one pull to the working set: at most
`FORWARD_BATCH_MESSAGES` (512) messages and `FORWARD_BATCH_BYTES` (1 MiB), or a
single larger entry, which comes in a pull of its own. The next pull goes out
only once the last one is handed out. `SourceReader::cached_record_count` and
`read_ahead_bytes`, and the `read_ahead_records` and `read_ahead_bytes` fields
of the `cache_records` diagnostic, report what the read-ahead holds.

The HTTP writer queues two 16 KiB chunks by default. Serializer buffer, one
blocked chunk, currently decoded group and transport buffers are separate costs.
One event-aware owner finishes the whole snapshot and required companions;
shutdown can't inject JSON inside an unfinished event. Failure after commitment
fails the body. Disconnect drops the producer and its pending reads, not worker
execution.

Remote application intake uses a 256-envelope / 256 KiB whole-envelope FIFO.
Credits include the writer-owned envelope through final delimiter delivery.
One larger envelope can proceed exclusively after earlier credits drain; intake
holds at most one pending envelope. Mapping owns at most one envelope's complete
mapped group, not a task per blocked send. Exhausted credits backpressure intake,
not a new drop/disconnect policy. Durable discovery S, delivered output D and
cancellation X remain separate. The terminal arbiter closes intake and freezes
its committed ordinal before waiting on the writer; its physical terminal T
fences live previews, not completion snapshot content.

Existing transport exposures remain: local broadcast has capacity 64 **events**,
not bytes; async-nats uses its unchanged default 65,536-message subscription
capacity. Count times broker max payload is an exposure bound before overhead,
not preallocated memory. Client overflow can drop previews and lose its own
SlowConsumer notification. The application FIFO doesn't fix worst-case NATS
backlog or promise lossless transient tokens during an indefinite HTTP stall.
Durable polling settles outcomes without those notifications; missed controls
recover only at existing hydration points. Suspected advisory loss and ordinary
polling don't create a new history replacement.

Prompted runs omit **initial** history replacement. Live compaction and actual
local broadcast lag remain existing replacement exceptions, even when prompted.
Historical messages never become ordinary live deltas.

## Log layouts

Observers work on both session log layouts (see
[sessions](sessions.md)). A legacy cut pins the `SESSION_<hash>` stream's
creation time and reads its physical sequences; its retained tail can be below
the upper bound when the stream has dropped early records. A cohort cut pins
the record's cohort location (stream, prefix, incarnation) and reads entry
numbers from `cohort::tail`, never the shared stream's `last_sequence`. Cohort
entries aren't removed one at a time, so a cohort cut's retained tail equals
its upper bound. Windows and point reads use the same page sizes in both
layouts (both page through `ObserverCut::read_forward`), so descriptor and
payload bounds above are unchanged. Metadata record checks bracket the cut's
capture and each `read_window` page. A replay scan's pages, read through
`ObserverCursor`, are checked only after each read, since the check before
would repeat the capture's or the previous page's. `SourceReader` refetches
make none. A different incarnation, a closed or moved location, or a switch
between layouts fails as `ObserverIdentityLost`, and a cohort entry carrying another
incarnation's message ID fails the read. The identity
checks on advisory intake and on the `/events` ticker read only the record,
never a cohort tail, so an `/events` subscription reads a cohort session's
newest entry once, when it attaches.

The paired measurements below were taken on legacy-layout sessions before the
cohort layout landed. The harness seeds whichever layout the server chose: it
reads the session record the server created and writes the log into the cohort
stream and subject prefix the record names, or, when the record names no cohort
location (as the pinned baseline's servers don't), into the session's own legacy
stream. Attach request counts on cohort sessions are in
[attach request results](attach-request-results.md).

## Forward reads against 0.37.1

Forward reads were checked against the installed harnx 0.37.1 with the current
harness on cohort sessions: one run per cell and binary, release builds, NATS
2.15.3, `--require-resources` on the forward-read side. Memory is MiB, server
only, for the `attach` phase (peaks) and the `attach-retained` window (heap
median). The last column is the changed build's `attach` heap peak in the
[#3251 results](observer-memory-results.csv), measured on legacy sessions.

| Cell | Snapshot `content_sha256` | Heap peak | RSS peak | Retained heap | #3251 heap peak |
| --- | --- | ---: | ---: | ---: | ---: |
| `idle-t16-w256k-normal-c1` | equal | 11.34 → 10.23 | 67.30 → 50.88 | 2.82 → 2.54 | 11.21 |
| `idle-t64-w256k-normal-c1` | equal | 12.32 → 10.55 | 75.85 → 64.00 | 3.26 → 3.03 | not measured |
| `remote-t16-w256k-stalled-c4` | equal, all four clients | 24.39 → 11.85 | 79.93 → 64.42 | 8.57 → 7.19 | 23.58 |
| `remote-compact-normal-c1` | equal, initial and post-compaction | 11.48 → 10.33 | 64.07 → 56.25 | 4.03 → 3.84 | 11.44 |

`remote-compact-normal-c1` seeds an edit, a rewind and a compaction, and its
second snapshot follows a compaction refresh. Its `compaction` phase heap peak
was 12.43 → 12.53 MiB, the only phase in these cells where the changed build
was higher; one run per side can't tell 0.1 MiB from noise. The resource log
showed the read-ahead holding at most 6 entries and 866,977 bytes in the
256 KiB cells and 63 entries and 51,735 bytes in the 512-byte ones, under the
64-entry and 1 MiB caps. Scan windows still hold up to 8 MiB plus one record
(`window_raw_bytes` 8,647,236 in both builds), as before.

## Reproduce paired measurements

Use Linux, Python 3, GCC, `taskset`, glibc and real JetStream. Harness starts a
fresh standalone server and broker per cell; local cells also start a separate
real worker against a gated OpenAI-compatible fixture. Only server PID is sampled.
Every HTTP connection stays attached during retained measurements. Four-client
cells use four independent HTTP subscriptions, not four reads of one body.

Build baseline and changed binaries with identical Rust/Cargo 1.100.1 and workspace
release settings, including thin LTO (not the workspace's default fat LTO):

```sh
export PROTOC=/usr/bin/protoc
export CARGO_PROFILE_RELEASE_LTO=thin
CARGO_TARGET_DIR=/absolute/isolated-target cargo build --release --locked --offline -j 4 \
  -p harnx-serve --bin harnx-serve -p harnx-worker --bin harnx-worker
gcc -shared -fPIC -O2 -pthread scripts/observer-memory/heap_sample.c -o /tmp/heap_sample.so
export NATS_SERVER_BIN=/absolute/nats-server HEAP_SAMPLE=/tmp/heap_sample.so CPUSET=0-7
scripts/observer-memory/run_matrix.sh /baseline/harnx-serve /baseline/harnx-worker /tmp/observer-before
OBSERVER_REQUIRE_RESOURCES=1 scripts/observer-memory/run_matrix.sh \
  /changed/harnx-serve /changed/harnx-worker /tmp/observer-after
python3 scripts/observer-memory/summarize.py /tmp/observer-before > /tmp/observer-before.csv
python3 scripts/observer-memory/summarize.py /tmp/observer-after > /tmp/observer-after.csv
python3 scripts/observer-memory/compare.py /tmp/observer-before /tmp/observer-after > /tmp/observer-paired.csv
```

`measure.py` taps every `$JS.API.>` request and reports per-phase `api_requests`
with a `by_type` split and `ready_ms` in `summary.json`. Reads of the session
log's stream are `log_walk` (next by subject), `log_point` (one entry, by subject
or sequence) and `log_tail` (a cohort prefix's newest entry, read once per attach
to bound its cut); `raw_get_requests` counts the first two. The other types are
`kv_meta_get` (the session record), `kv_session_get` (the session bucket's
other keys, such as admissions and prompt bindings), `kv_other_get` (any other
bucket),
`consumer_create`, `consumer_next` and `other`. An idle attach also reports
`initial_output_api_requests` and `initial_output_by_type`, counted through its
`RUN_FINISHED`, which can come after the `attach` phase ends. Two flags shape a
run: `--one-way-delay-ms FLOAT` (default 0) routes the server and worker through
a TCP proxy that delays each direction, and records the measured `$JS.API.INFO`
round trip as `proxy_rtt_ms`; `--max-api-requests INT` (default 0, off) fails the
run when an attach exceeds that many API requests, counted through the initial
output for an idle attach and over the `attach` phase otherwise.

Output directories must not exist. Pin exact broker binary/config on both sides.
Measurements for issue #3251 use NATS **2.15.3**, the version repository tests
also pin (`.tool-versions`). Pinned baseline revision is
`73636159895a846b8191306b7290b6fe22f3dee1`; preserved build/probe scripts and original
27 cases live at `/mnt/projects/3251-stream-snapshot-memory-baseline/` on the
measurement host. Maintained harness extends that procedure to 35 cases.

Fixtures include large text/tool payloads and legal edit/rewind/compaction,
normal and 8-second stalled readers with one/four clients, 16/64 turns,
and 64/256 KiB widths at equal descriptor count. Modes cover wake-up, remote,
real-worker local, reconnect/completion without terminal advisory, remote
compaction and real-worker local compaction. A positive-control raw read proves
the exact-stream JetStream GET tap before count reset. Local tap counts aggregate
server and worker requests; it cannot attribute reads to one process.

Raw per-case outputs include command/environment/config, snapshot assertions,
GET timestamps, server-only `/proc` RSS and glibc `mallinfo2` in-use proxy sampled
at about 10 ms, and per-phase peak/median/elapsed data. Heap proxy excludes some
allocator/mapping ownership; RSS includes allocator retention. Neither is an
exact object census or a fixed-RSS CI threshold. Post-disconnect and post-reap
windows are separate from still-attached retention. In local `refresh=none`
cells, the prompted starter stays attached at the model gate until cleanup;
`final-post-disconnect` and `final-post-reap` measure release of the measured
followers, not an idle server or complete actor reaping. Completion and worker
compaction cells settle the starter before those windows. A stalled AG-UI case
must show kernel Send-Q; wake and small compaction frames needn't fill TCP.

`--require-resources` fails if migrated read diagnostics, read-ahead fields
included, are absent (wake instead asserts no transcript reads: no `log_walk` or
`log_point` request and no consumer on the log, with `log_tail` allowed only
while attaching). It checks configured window/cache/read-ahead/FIFO/writer
bounds from real server logs. `decoded_*_bytes` are counting-serialization size
proxies, not allocator bytes. Descriptor estimates include vector capacity and
owned identity strings, not Arc headers, broker handles or allocator headers.
Output occupancy is sampled before sends; its byte figure is a conservative
configured capacity bound, not an exact instantaneous payload sum.

Real-worker local compaction historically emits an empty-prefix replacement
while the tagged durable Compress exists. Harness preserves and labels this
behavior; don't compare that empty output to a nonempty remote replacement as
throughput parity. Synthetic cap-6/tail-23 ordering has separate production-path
correctness tests.

## Read cost

Memory savings trade extra raw GETs for avoiding retained payload copies.
Descriptor discovery, preflight, projection, reasoning, attachment/control and
usage passes can revisit records. Timed raw reads remain the transport; no new
batching, disk index or persistent projection is implied. Report GET counts and
request-to-complete-snapshot times alongside memory, including the intentional
stall interval, rather than presenting this as a throughput optimization.
