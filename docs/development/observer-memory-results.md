# HTTP observer measurements: issue #3251

Paired production-route measurements completed 2026-12-05: **35/35 baseline and
35/35 changed cells**, 251 paired phases. `compare.py` passed procedural/seed
matching, deterministic remote/idle snapshot-content equality, zero changed
wake-up transcript GETs, per-cell resource assertions and descriptor/cache/group
scaling assertions. This is one serialized matrix per binary, not a statistical
benchmark or a fixed-RSS gate.

See [procedure and ownership limits](observer-memory.md) and
[all paired phase measurements](observer-memory-results.csv). CSV includes peak
and median server-only RSS/heap, GET counts and elapsed/ready times for every
normal/stalled, one/four-client, attach/reconnect/refresh/disconnect/reap cell.
Heap means glibc `mallinfo2` in-use proxy, not exact Rust object ownership.

## Build and run identity

- Baseline: `73636159895a846b8191306b7290b6fe22f3dee1`.
- Changed: uncommitted T5 work on T4 `008d648f0`; exact measured binaries identified below.
- Both: Rust/Cargo 1.100.1, workspace release profile with `CARGO_PROFILE_RELEASE_LTO=thin`,
  `cargo build --release --locked --offline -j 4 -p harnx-serve --bin harnx-serve -p harnx-worker --bin harnx-worker`.
- Both matrices: same NATS **2.15.3** binary/config, sampler, `RUST_LOG=debug`, fresh
  server/broker per cell, CPUs 0–7, direct loopback, 8-second stalled readers.
  Sessions used the legacy `SESSION_<hash>` layout; cohort sessions weren't measured.
- Raw evidence roots on measurement host:
  `/mnt/projects/3251-stream-snapshot-memory-t5-paired-before` and
  `/mnt/projects/3251-stream-snapshot-memory-t5-paired-after`.
  Each contains `commands.sh` and per-cell config, process logs, `summary.json`,
  raw GET timestamps, `/proc` samples and heap samples. Original pinned baseline
  build/probe files remain under `/mnt/projects/3251-stream-snapshot-memory-baseline/`.
- Earlier incomplete runs and the changed run with suppressed diagnostics are
  not included. No retry overlays were needed for these final matrices.

SHA-256:

| Artifact | Hash |
| --- | --- |
| Baseline server | `67f7f98130aa8704b9b01ef9c56b083ab3382b7d85e78cc23dd89be286205ea1` |
| Baseline worker | `b3ea110cd01d7f6f9ac7b0ea9be645fc5a9b725a27e8570fe537d157f55c0d08` |
| Changed server | `d0d93224bbeffed68ad598aefbb6668108f2a29240ac0e57a92ad34c3b0b345b` |
| Changed worker | `13d47f139002c488e17f9a7e154ff5bc14fe421a2697b9ecb428590ca0b9f9f5` |
| NATS 2.15.3 | `4a0f29c952c6618629a9873e7c0409179565c59e915306bb3a03a652be53da1e` |
| Heap sampler | `23baa2ea986626a028dc03beb7a9cae770ec987928216317313fa8befa43d0af` |

Regenerate the checked-in CSV from preserved evidence:

```sh
python3 scripts/observer-memory/compare.py \
  /mnt/projects/3251-stream-snapshot-memory-t5-paired-before \
  /mnt/projects/3251-stream-snapshot-memory-t5-paired-after \
  > docs/development/observer-memory-results.csv
```

## Still-attached followers

All values are **baseline → changed**. Memory is MiB. Fixture has 16 turns,
256 KiB payload width and 13.51 MiB seeded durable payload. Peak columns cover
`attach`; retained columns are medians during the following two-second window
with measured clients still attached. Ready time includes intentional stalls;
wake-up ready means metadata delivery, not a snapshot. GETs count the attach
phase. Local GETs include both server and separate worker requests.

| Mode / reader / clients | Peak RSS | Peak heap | Retained RSS | Retained heap | Ready ms | GETs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| wake / normal / 1 | 45.09 → 32.61 | 15.01 → 1.70 | 45.09 → 32.61 | 14.81 → 1.70 | 258 → 29 | 83 → 0 |
| wake / normal / 4 | 95.46 → 35.14 | 55.41 → 2.80 | 95.46 → 35.14 | 55.41 → 2.80 | 288 → 30 | 332 → 0 |
| wake / stalled / 1 | 46.41 → 32.65 | 14.85 → 1.71 | 46.38 → 32.65 | 14.80 → 1.70 | 8004 → 8004 | 83 → 0 |
| wake / stalled / 4 | 94.01 → 34.55 | 55.32 → 2.79 | 93.99 → 34.55 | 55.32 → 2.79 | 8001 → 8006 | 332 → 0 |
| remote / normal / 1 | 200.41 → 64.53 | 106.85 → 11.47 | 200.41 → 64.53 | 43.37 → 3.98 | 1086 → 1174 | 254 → 318 |
| remote / normal / 4 | 368.03 → 85.12 | 183.61 → 23.80 | 331.51 → 85.12 | 83.22 → 8.47 | 3230 → 2902 | 1016 → 1272 |
| remote / stalled / 1 | 139.92 → 64.70 | 106.33 → 10.84 | 139.92 → 64.70 | 43.29 → 4.07 | 8052 → 8322 | 254 → 318 |
| remote / stalled / 4 | 437.36 → 88.93 | 211.22 → 23.58 | 437.36 → 88.93 | 83.27 → 8.45 | 8153 → 8395 | 1016 → 1272 |
| local / normal / 1 | 326.62 → 70.25 | 160.29 → 12.90 | 350.37 → 70.25 | 92.89 → 5.12 | 1180 → 1272 | 263 → 309 |
| local / normal / 4 | 448.22 → 82.06 | 164.43 → 17.03 | 405.75 → 82.06 | 93.16 → 8.54 | 3347 → 2998 | 1045 → 1224 |
| local / stalled / 1 | 337.66 → 72.32 | 163.26 → 12.93 | 314.66 → 72.32 | 92.88 → 5.14 | 8045 → 8322 | 290 → 336 |
| local / stalled / 4 | 492.45 → 85.75 | 226.75 → 18.90 | 433.51 → 85.75 | 93.24 → 8.59 | 8254 → 8425 | 1062 → 1245 |

Peak RSS can be lower than a later retained median because these are separate
phase windows. RSS includes allocator retention and does not track live heap
closely. Both effects are visible in raw samples and the CSV.

## Larger histories and refreshes

Selected phases below; CSV contains all readers/client counts. Memory is MiB,
values baseline → changed. The 64-turn fixture has 324 remote descriptors and
53.09 MiB seeded durable payload, versus 84 descriptors and 13.51 MiB at 16 turns.

| Case | Phase | Peak RSS | Peak heap | Ready ms | GETs |
| --- | --- | ---: | ---: | ---: | ---: |
| remote / 64 turns / normal / 1 | attach | 491.77 → 76.93 | 381.57 → 12.22 | 7474 → 4288 | 974 → 1230 |
| local / 64 turns / normal / 1 | attach | 1094.38 → 81.37 | 838.44 → 14.45 | 5447 → 4692 | 996 → 1186 |
| remote / reconnect+complete / stalled / 4 | reconnect | 609.14 → 131.94 | 221.94 → 25.09 | 8179 → 8411 | 1016 → 1272 |
| remote / reconnect+complete / stalled / 4 | completion | 615.56 → 132.00 | 138.52 → 12.28 | 8142 → 8395 | 26 → 546 |
| local / reconnect+complete / stalled / 4 | reconnect | 570.98 → 89.39 | 207.34 → 18.25 | 8158 → 8397 | 1063 → 1246 |
| local / reconnect+complete / stalled / 4 | completion | 535.18 → 91.60 | 143.38 → 16.23 | 8004 → 8002 | 1241 → 1238 |
| remote / compaction / stalled / 4 | compaction | 405.45 → 116.71 | 172.77 → 42.18 | 8003 → 8001 | 264 → 1068 |
| local worker / compaction / stalled / 4 | compaction+settlement | 481.18 → 99.57 | 142.23 → 18.24 | 8001 → 8002 | 1016 → 1201 |

Remote completion intentionally suppresses terminal advisories to exercise poll
settlement. Its GET increase from 26 to 546 shows the cost of rebuilding from a
frozen cut instead of reusing retained full history. Remote compaction also
refetches more. These are memory results, not a throughput improvement claim.
Local worker compaction preserves the pre-existing empty-prefix replacement;
it is **not** output-equivalent to nonempty remote compaction.

## After measured followers disconnect

Median MiB, baseline → changed. Post-disconnect window is 0.75 seconds;
post-reap follows a six-second wait and a fresh heap sample. Local `refresh=none`
keeps the prompted starter attached at its model gate: those rows show follower
release, not complete actor reaping. Local completion has settled that starter.

| Case | Phase | RSS | Heap |
| --- | --- | ---: | ---: |
| remote / stalled / 4 | post-disconnect | 437.41 → 89.06 | 30.51 → 3.49 |
| remote / stalled / 4 | post-reap | 369.40 → 89.06 | 1.90 → 2.53 |
| local / stalled / 4 | post-disconnect | 434.14 → 85.76 | 93.05 → 5.59 |
| local / stalled / 4 | post-reap | 434.52 → 85.76 | 92.92 → 5.60 |
| local / completed / stalled / 4 | post-disconnect | 498.43 → 86.56 | 2.27 → 2.74 |
| local / completed / stalled / 4 | post-reap | 498.43 → 86.56 | 2.12 → 2.45 |
| remote / compacted / stalled / 4 | post-disconnect | 405.57 → 116.78 | 30.39 → 3.90 |
| remote / compacted / stalled / 4 | post-reap | 290.40 → 116.90 | 1.94 → 2.24 |

Changed post-reap heap is sometimes slightly higher despite much lower attached
heap. RSS stays high after freeing baseline objects. Neither measurement implies
constant memory or that every freed allocation immediately returns to the OS.

## Structural high-water evidence

Bytes below are descriptor estimates or counting-serialization proxies, not
allocator ownership. At equal descriptor count, increasing width from 64 to
256 KiB left remote metadata/projection/control identity bytes exactly
**73,217 / 37,789 / 5,400**, and local bytes **73,601 / 37,975 / 5,400**.
Largest decoded record/group increased with payload width, as expected.

| Remote fixture | Raw rows | Metadata bytes | Projection bytes | Control identity bytes | Largest decoded record bytes | Largest decoded group bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 16 turns / 64 KiB | 84 | 73,217 | 37,789 | 5,400 | 83,198 | 144,350 |
| 16 turns / 256 KiB | 84 | 73,217 | 37,789 | 5,400 | 332,232 | 576,886 |
| 64 turns / 256 KiB | 324 | 291,161 | 150,853 | 19,800 | 332,232 | 576,886 |

The corresponding local 64-turn row is 325 raw rows, 291,545 metadata bytes,
151,039 projection bytes and 19,800 control identity bytes, with the same
332,232-byte record and 576,886-byte group. The extra local row is the real
prompt admitted before attachment. Descriptors and control strings grow with
history; decoded group/cache size did not grow with the fourfold history.

Across all changed cells, observed maxima were:

- One cached record and one decoded group; 85 records in a raw read window.
  Maximum window raw bytes 8,646,670, below the 8 MiB target plus one broker
  record (fixture broker max payload 1 MiB).
- Writer chunk 16,384 bytes, two occupied output slots, configured queued-chunk
  bound 32,768 bytes. Serializer/blocked chunk and transport buffers are separate.
- Remote FIFO 502 bytes / one envelope in this HTTP matrix; no oversized envelope
  occurred. Byte-full FIFO, oversized-exclusive admission, cancellation and
  disconnect credit cleanup are covered by separate real-NATS production-path
  correctness tests, stressed 20 times. This matrix does not fill the remote FIFO.
- Local retained broadcast count two, largest observed local event payload proxy
  120 bytes. This is not a byte bound on the unchanged 64-event broadcast or the
  unchanged async-nats subscription queue.

`--require-resources` checked every changed non-wake cell; wake cells instead
asserted zero transcript GETs. `compare.py` independently requires those checks,
verifies paired procedural arguments, and fails if width becomes retained
metadata/control state or fourfold history becomes a transcript-sized group or
read cache. Debug diagnostics are included in measured server costs.
