# Attach request results

JetStream API requests and time to the first snapshot when a Web UI client
attaches to a cohort session, measured with `scripts/observer-memory/measure.py`
(`--mode idle --width 512`; see
[observer memory](observer-memory.md#reproduce-paired-measurements)). Each seeded
turn ends with a turn end that carries token usage, as real turns do. The broker is
NATS 2.15.3 on loopback. A nonzero delay is applied in each direction of the server's and worker's NATS
connections, so the proxy round trip is about twice the delay plus loopback overhead.

## Before

Installed binaries (harnx 0.37.1), where attach reads each entry with separate
requests.

| Turns | Entries | One-way delay | Proxy RTT | `api_requests` | `by_type` | `ready_ms` |
| ---: | ---: | ---: | ---: | ---: | --- | ---: |
| 64 | 323 | 0 ms | n/a | 3,909 | `kv_meta_get` 2,345, `log_walk` 966, `log_point` 583, `other` 15 | 412 |
| 64 | 323 | 1 ms | 2.32 ms | 3,631 | `kv_meta_get` 2,123, `log_walk` 966, `log_point` 527, `other` 15 | 8,604 |
| 256 | 1,283 | 0 ms | n/a | 15,004 | `kv_meta_get` 8,918, `log_walk` 3,843, `log_point` 2,228, `other` 15 | 1,412 |
| 256 | 1,283 | 1 ms | 2.33 ms | 14,197 | `kv_meta_get` 8,273, `log_walk` 3,843, `log_point` 2,066, `other` 15 | 33,586 |

## After

Release builds with forward reads: one pull consumer per pass, which asked for
at most 64 entries and 1 MiB at a time in this build (512 entries since the
[speed round](#after-the-speed-round)). A pass that leaves out a few entries (a
transcript leaves out turn ends) reads through them instead of fetching the
next entry by number, and the remote follow no longer rescans the log: a
promptless remote attach reads only the entries appended after the cut the
session actor just read.

| Turns | Entries | One-way delay | Proxy RTT | `api_requests` | `by_type` | `ready_ms` |
| ---: | ---: | ---: | ---: | ---: | --- | ---: |
| 64 | 323 | 0 ms | n/a | 96 | `kv_meta_get` 38, `log_tail` 4, `log_point` 10, `consumer_create` 4, `consumer_next` 21, `other` 19 | 81 |
| 64 | 323 | 1 ms | 2.39 ms | 96 | `kv_meta_get` 38, `log_tail` 4, `log_point` 10, `consumer_create` 4, `consumer_next` 21, `other` 19 | 314 |
| 256 | 1,283 | 0 ms | n/a | 161 | `kv_meta_get` 40, `log_tail` 4, `log_point` 11, `consumer_create` 5, `consumer_next` 81, `other` 20 | 166 |
| 256 | 1,283 | 1 ms | 2.41 ms | 161 | `kv_meta_get` 40, `log_tail` 4, `log_point` 11, `consumer_create` 5, `consumer_next` 81, `other` 20 | 499 |

Other runs of the same build gave the same request counts and `ready_ms` of 82,
307–308, 165 and 499–516 on a quiet machine. `log_tail` is a cohort prefix's
newest entry, read to bound a cut; the Before rows and the 2,000-entry table
below were classified before it was split out of `log_point`. Five of the
requests, about 20 ms at 1 ms one-way delay, are attach-time activation
recovery capturing its own cut, as it did before forward reads, so it decides
from the log as it is then rather than from the actor's refresh. Requests fall
by 97–99% and `ready_ms` at 1 ms one-way delay
by 97–99%. An attach reads the log four times: the actor's scan, two passes
over the transcript (context tokens, then the snapshot), and a pass over the
turn ends that carry usage, for the usage controls. That last pass reads one
entry in five, so it reads the log through rather than fetching each turn end
by number, and it runs after the first snapshot is sent, so it adds pulls but
not `ready_ms`. Only the pulls grow with the log, one `consumer_next` per 64
entries per pass in this build (per 512 now). The scan reads in pages of up to
1,000 entries, and each page costs one more consumer, one more lookup by number
and two metadata record reads.

Pulls are not pipelined: a pass asks for the next batch only once it has
handed out the last one, which keeps the entries the client holds to one
batch of at most 1 MiB. So each pass in this build read about 64 entries per
round trip (512 now); at 1 ms one-way delay the 1,283-entry attach spent about
190 ms in pulls. The
rest is about 75 requests made one after another (record checks, cut captures,
stream and bucket lookups) and a few pauses of about 10 ms, with no request in
flight, around the actor's metadata bucket setup.

## About 2,000 entries

The spec's speed target: a 2,000-entry session appears in under 300 ms at a
2.4 ms round trip. Same harness and settings, 400 turns, 1 ms one-way delay.
The installed 0.37.1 needed `--retain-sec 15`: its usage controls took longer
than the default two seconds to finish after the snapshot, and the harness
failed the run for it.

| Build | Entries | Proxy RTT | `api_requests` | `by_type` | `ready_ms` |
| --- | ---: | ---: | ---: | --- | ---: |
| 0.37.1 | 2,003 | 2.36 ms | 22,123 | `kv_meta_get` 12,887, `log_walk` 6,000, `log_point` 3,221, `other` 15 | 52,119 |
| Forward reads | 2,003 | 2.35 ms | 198 | `kv_meta_get` 38, `log_point` 17, `consumer_create` 5, `consumer_next` 119, `other` 19 | 659 |

A second forward-read run gave 198 requests and 637 ms. The snapshot's
`content_sha256` is the same in both builds. The attach is about 80 times
faster but misses the 300 ms target by more than half: the passes before the
snapshot spend about 32 pull round trips each, one per 64 entries (the pull
size then; it is 512 now), on top of the fixed requests above.

## After the speed round

The speed round pulls 512 entries per batch instead of 64, shares one NATS
client per named cluster across serve (not the managed local broker), skips attach recovery's control session when
nothing is pending, reuses the subscription observer on an idle remote attach,
counts context tokens after sending the snapshot, and reads the session record
once per attach step.

The baseline is the forward-read build above (#3573). Both builds ran as
release builds with thin LTO, with the server at `RUST_LOG=info` rather than the
harness's `debug` (a local edit to `measure.py`), so the baseline numbers here
differ from the tables above. Each value is the median of three runs; the two
wide cells were run five times on the changed build. Requests are counted
through `RUN_FINISHED` (`initial_output_api_requests`). "Before the snapshot"
counts requests sent before the client received `MESSAGES_SNAPSHOT`, with the
non-pull requests (everything but `consumer_next`) in parentheses. Heap is the
`attach` phase's peak, in MiB. The snapshot's `content_sha256` is the same in
both builds in every run.

| Turns | Width | Entries | One-way delay | Proxy RTT | Requests | Before the snapshot | `ready_ms` | Heap peak |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 512 B | 323 | 0 ms | n/a | 96 → 38 | 86 (70) → 26 (24) | 77 → 22 | 3.22 → 2.80 |
| 64 | 512 B | 323 | 1 ms | 2.35 ms | 96 → 38 | 86 (70) → 26 (24) | 299 → 76 | 3.39 → 2.89 |
| 256 | 512 B | 1,283 | 0 ms | n/a | 161 → 50 | 136 (75) → 34 (28) | 137 → 61 | 4.53 → 4.54 |
| 256 | 512 B | 1,283 | 1 ms | 2.34 ms | 161 → 50 | 136 (75) → 34 (28) | 495 → 137 | 5.75 → 4.57 |
| 400 | 512 B | 2,003 | 0 ms | n/a | 213 → 58 | 176 (80) → 40 (32) | 186 → 94 | 5.22 → 5.27 |
| 400 | 512 B | 2,003 | 1 ms | 2.35 ms | 213 → 58 | 176 (80) → 40 (32) | 622 → 184 | 7.05 → 5.27 |
| 16 | 64 KiB | 83 | 1 ms | 2.33 ms | 90 → 49 | 82 (70) → 32–38 (28) | 421 → 218 | 5.27 → 5.10 |
| 16 | 256 KiB | 83 | 1 ms | 2.34 ms | 142 → 100 | 124–131 (75) → 61–67 (32) | 979 → 599 | 10.24 → 9.68 |

At 1,283 entries and 1 ms one-way delay, the requests before the snapshot were:

| Build | `kv_meta_get` | `log_tail` | `log_point` | `consumer_create` | `consumer_next` | `other` | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Before the round | 40 | 4 | 8 | 4 | 61 | 19 | 136 |
| After the round | 10 | 2 | 5 | 3 | 6 | 8 | 34 |

The 2,000-entry session now appears in 184 ms at a 2.35 ms round trip, inside
the 300 ms target. At 1,283 entries the 34 requests before the snapshot cost
about 80 ms of round trips at 2.4 ms each. Most of the remaining time is the
snapshot pass itself: its three pulls take about 18 ms each, as the server
builds the snapshot from each batch before asking for the next. The 256 KiB
cell still makes about 60 requests before the snapshot because a 1 MiB pull
holds only three or four of its entries.

### Pipelined pulls, tried and reverted

The round also tried keeping one pull in flight: send the next capped pull
before handing out the current batch, so the broker answers while the server
works through it, at the cost of holding up to two batches (2 MiB). It was
kept only if it cut wide-entry `ready_ms` by at least 10%. It didn't, so it was
reverted. Medians at 1 ms one-way delay:

| Cell | Runs | Without | With | Change | Heap peak without → with |
| --- | ---: | ---: | ---: | ---: | ---: |
| 16 turns, 64 KiB | 5 | 218 ms | 217 ms | −0.5% | 5.10 → 5.08 |
| 16 turns, 256 KiB | 5 | 599 ms | 557 ms | −7.0% | 9.68 → 9.75 |
| 256 turns, 512 B | 3 | 137 ms | 129 ms | −5.5% | 4.57 → 5.14 |
| 400 turns, 512 B | 3 | 184 ms | 170 ms | −7.7% | 5.27 → 5.95 |

Handing out a batch is quick next to a round trip, so overlapping the two
hides little; each pull still waits on the broker.
