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
layouts (`cohort_window_admitting` for cohort pages), so descriptor and payload
bounds above are unchanged. Every cut re-reads the metadata record before and
after it reads the log; a different incarnation, a closed or moved location,
or a switch between layouts fails as `ObserverIdentityLost`, and a cohort
entry carrying another incarnation's message ID fails the read. The identity
checks on advisory intake and on the `/events` ticker read only the record,
never a cohort tail, so an `/events` subscription reads a cohort session's
newest entry once, when it attaches.

The paired measurements below were taken on legacy-layout sessions before the
cohort layout landed. Cohort sessions haven't been measured separately.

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

`--require-resources` fails if migrated read diagnostics are absent (wake instead
asserts zero transcript GETs). It checks configured window/cache/FIFO/writer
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
