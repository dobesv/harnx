# NATS implementation pitfalls

[Documentation](../README.md) · [Contributor guide](README.md)

Classify broker errors, read leaders, and update consumers or routing.

### Error classification through typed causes, not strings

When classifying broker/JetStream errors (such as size limits), use typed downcasts
against async-nats 0.51 error causes rather than string matching. String matching on
error messages creates false positives: permission-denied or connection errors may
contain words like "size" or "exceeded" without actually being size limits.

Pattern (`is_size_error` in `crates/harnx-toolset-server/src/reply_limits.rs`):
```rust
error.chain().any(|cause| {
    cause
        .downcast_ref::<jetstream::Error>()
        .is_some_and(|e| e.kind() == jetstream::ErrorCode::STREAM_MESSAGE_EXCEEDS_MAXIMUM)
        || cause
            .downcast_ref::<jetstream::context::PublishError>()
            .is_some_and(|e| {
                e.kind() == jetstream::context::PublishErrorKind::MaxPayloadExceeded
            })
        || cause
            .downcast_ref::<async_nats::PublishError>()
            .is_some_and(|e| {
                e.kind() == async_nats::client::PublishErrorKind::MaxPayloadExceeded
            })
})
```

Test coverage at `reply_limits.rs:tests::size_words_are_not_a_size_error` explicitly verifies
negative cases. Same pattern applies to any error-classification logic that needs to
distinguish genuine protocol conditions from incidental message content.

The downcast only works while the typed cause survives the layers that wrap it. An
append failure surfaced through a fresh `anyhow::bail!` or `map_err` without chaining the
original error leaves `is_size_error` nothing to downcast, so a permanent size rejection
silently re-enters the ten-delivery retry budget. Session-log appends must chain their
source error: `config/session_persistence/append_status.rs` keeps the first append cause
across a batch, and `require_authoritative_appends` adds operation context with
`.with_context`, never `bail!`. Regression coverage:
`tests/it/nats_worker/activation_size_failure.rs`.

async-nats 0.51's own wrappers sometimes destroy the typed cause before it reaches you.
`ObjectStore::put` stringifies its chunk and metadata publish errors (`PutError` carries
the message as its source, no inner `jetstream::Error` to downcast), so for a publish
failure the surviving fallback signal is the client's `connection_state() != Connected`.
`PutErrorKind::PurgeOldChunks` is the exception: it keeps a typed `PurgeError` source, and
it only fires after the new version's metadata has been acknowledged — treat it as a
committed version with a failed old-chunk cleanup, not as a publish failure (see
`committed_after_failed_cleanup` in `crates/harnx-blob-store/src/media.rs`).
Bucket-ensure round trips after connect surface the
inner error wrapped in an outer typed kind instead (`context::RequestError` with
`TimedOut`/`NoResponders`, or `GetStreamError`/`CreateStreamError`/`LastRawMessageError`
kinds such as JetStream `CLUSTER_NOT_AVAILABLE`/`STREAM_OFFLINE`). Classify on those
outer kinds, never on the message text: `is_nats_unavailable` in
`crates/harnx-serve/src/nats_access.rs` is the reference implementation, and
`nats_access_tests.rs` builds its fixtures from real error values (deserialized API
payloads wrapped in async-nats's own constructors, live no-responders chains) rather than
hand-built strings. Post-connect KV writes surface the same way: `kv::Store::create`
and `update` wrap a stalled or dying broker in typed `CreateError`/`UpdateError`/
`PublishError` kinds (plus the direct-get `NO_RESPONDERS` fallback, whose conversion drops
its source), so callers of `is_nats_unavailable` answer 503 for them while store answers
(`AlreadyExists`, `InvalidKey`, `WrongLastRevision`, `MaxPayloadExceeded`) stay non-outage.
A missing kind made a post-connect reservation outage answer HTTP 400 instead of the
retriable 503 (#2855). Besides `guard_error_status` and the claim path's `claim_read_error`,
the 503 mappers include `crates/harnx-serve/src/attachments/upload_store.rs` and the
`ag_ui_rpc.rs` attachment preflight (through `SourceCheck`'s `read_failure` in
`session_access.rs`). CID authorization deliberately does not map outages to 503: an
unavailable source reads as absent and gets the blob route's own 404
(`cid.rs::can_access_cid`).

### Expected-sequence refusals depend on the replica count

A publish that loses an expected-sequence check is not answered the same way on
every stream, and a single-server test shows only one of the answers:

- A stream-wide `Nats-Expected-Last-Sequence` is refused with JetStream error
  10071, which async-nats 0.53 types as `PublishErrorKind::WrongLastSequence`.
- A per-subject expectation with a wildcard filter
  (`Nats-Expected-Last-Subject-Sequence` plus
  `Nats-Expected-Last-Subject-Sequence-Subject: <prefix>.*`) is refused with
  10071 too, but a replicated stream answers some of the losers of a race with
  10164 ("wrong last sequence", no number). async-nats leaves that one as
  `PublishErrorKind::Other` with the code on its `jetstream::Error` source.
  `is_sequence_conflict` in
  `crates/harnx-runtime/src/nats_session_log/conflict.rs` accepts both; classify
  through it rather than matching the kind alone.
- A retried publish (same `Nats-Msg-Id`, same expectation) whose first copy was
  stored is refused with 10071 on a single-replica stream, which checks the
  expectation first, and acknowledged with `duplicate: true` and the original
  sequence on a three-replica stream, which dedupes first. A writer that must
  survive a lost ack therefore has to recognise its own entry by message id
  after a refusal, as the cohort append does.
- nats-server 2.11 accepts stale wildcard per-subject expectations often enough
  to be useless as a fence (14 to 16 of 20 runs in one measurement); 2.15
  enforces it.

`crates/harnx-runtime/tests/it/nats_cohort_contract.rs` pins each of these
against a real server, the replicated ones on a three-node cluster. Add to it
before relying on another publish answer.

### A lookup racing a stream's creation can go unanswered

On a cluster, once the meta leader has accepted a stream's creation, only the
stream's leader or its preferred replica answers a `STREAM.INFO` for it. Until
that replica has applied the assignment, a few milliseconds later, neither
exists, and a lookup arriving in that gap gets no answer at all, not "stream
not found". The client waits its full request timeout: a JetStream context
that sets none uses the connection's request timeout, 10 seconds by default.
`STREAM.CREATE` is always answered, for an equal create racing the first one
too.

`get_or_create_stream` looks the stream up before creating it, so several
processes creating the same new cohort stream through different servers hit
this often (3 of 9 in one measurement on nats-server 2.15). The cohort layer
(`RequestTimeouts` in `crates/harnx-runtime/src/stream_request_timeouts.rs`)
bounds the first lookup and create at 2 seconds and retries, doubling the
bound after each attempt that timed out, up to 8 seconds, all within the
15-second recovery window. The retry's lookup is answered because the stream
has a leader by then; the growing bound keeps a cluster that is slow to
answer, but does answer, from failing. A failure that comes back at once,
such as no responders while the cluster starts or fails over, leaves the
bound where it was, so a lookup dropped after it is still cut off at 2
seconds. Sending the create first would avoid the lookup, but the server
re-proposes the assignment to the meta group for every equal create, which
would make every session start a write to the meta log.

The session notice stream (`session_notices::ensure`) opens its stream with
the same `RequestTimeouts`.

Any other `STREAM.INFO` that races a stream's creation has the same gap and
waits the client's full timeout. Bound it the same way if it can run while
another process creates the stream.

### Refused requests go unanswered

On a restricted NATS account, a JetStream or KV request published without
permission gets no reply either, so a missing grant shows up as a client request
timeout instead of a fast permission error. Best-effort operations can even
succeed with extra latency while the missing grant goes unnoticed (see the
measured delays for `create_attachment` in
[Deployment](../deployment/tools.md#filesystem-and-shell-tools-use-sandbox-gateway)).
In tests against a restricted broker, watch `async_nats::Event::ServerError`
through `ConnectOptions::event_callback` to detect refused publishes directly
(`crates/harnx-blob-store/tests/it/nats_restricted_account.rs`,
`crates/harnx-a2a-server/tests/it/operations/permissions.rs`).

### Reading KV state that was just written

async-nats creates every KV bucket with `allow_direct`, so `kv::Store::get`
and `entry` are direct gets, which a follower answers from whatever it has
applied. A key written moments earlier, by this process or by the one that
handed it the work, has to be read through `harnx_nats_common::leader_reads`,
inside `leader_reads::retry_transient` so a leader election isn't a failure.
`SessionMetadataStore` reads every key that way. See
[Recovery contract and shared implementation](../nats/recovery.md#recovery-contract-and-shared-implementation).

### Following a session's log

Outside the crate, follow a session through `SessionFollower`
(`session_follower.rs`). It reopens a lost consumer and reports when the
session is idle. See
[Following a session from another process](sessions.md#following-a-session-from-another-process).
The rest of this section covers what it is built on.

Open a long-lived consumer on one session's log only through
`NatsSessionLog::follow_after` (`nats_session_log/follow.rs`), never by
stream name. It is an ordered push consumer. For a legacy session it sits on
the `SESSION_<hash>` stream, filtered to `sessions.<storage key>.log`, and an
entry's number is its stream sequence. For a cohort session it sits on the
shared cohort stream with the session's `<prefix>.*` filter, so it sees only
that session's entries; it starts just past the stream sequence of entry
`after`, looked up by subject, and numbers each message by the last token of
its subject. The cohort stream's sequences stay inside `follow.rs`. A cohort
follower opens where a fresh read of the session's record puts the log, not
where this process cached it, since a follower waits on its location for as
long as it runs and cache entries never expire. So it never attaches to a
location the session has left, and a closed location is a deleted transcript.
That costs a cohort follower one record read each time it opens; a legacy
follower reads no record.

A session created again gets a prefix of its own (see
[storage](../nats/storage.md#jetstream-resources)), so every subject under
the prefix a follower opened belongs to the incarnation it opened; it doesn't
check each message's id. It ends with an error at an entry numbered no higher
than the last one it delivered: the prefix was emptied behind the record's
back and written again, or the consumer replayed it, and the follower can't
tell which. async-nats recreates an ordered push consumer from the last stream
sequence it delivered, or from the start of the filter when it has delivered
nothing, whatever start it was configured with. The error is not typed, and
the caller decides where to follow from next.

A follower that is already open does not end when its cohort session is
deleted, or deleted and created again. The deletion purges the session's
prefix but leaves the shared stream, so the consumer stays alive; it just
delivers nothing more until it ends for another reason, such as a broker
hiccup or a missed heartbeat. A legacy session's follower does end, because
deleting its stream deletes the consumer.

An entry number means nothing in another log, so `follow_after` takes
`same_as`, the `FollowedLog` an earlier follower of the same cursor was on
(`Follower::log`): the session's own stream, or one cohort incarnation. With
it, the follower opens only that log. If the session was deleted it fails with
`LogEndedError` and `LogEnded::Deleted`; if it was deleted and created again,
in another incarnation or the other layout, with `LogEnded::CreatedAgain`.
When `same_as` is a cohort log, the record is read fresh whatever the cache
says, since a cache that lost the session would answer legacy and turn the
deletion into a stream-not-found error. A legacy session whose stream is
missing fails with stream-not-found, as it does without `same_as`. For an hour
after a deletion the deletion marker at the record's key could tell a deleted
session from one whose stream is not there yet, but a follower does not ask: it
creates nothing, and its callers classify stream-not-found. Without `same_as`,
the follower opens whatever log the session has now, and fails with
`LogEnded::Deleted` when the session is gone and this process knew it as a
cohort one. A process knows that per server, from reads through a connection
to the same server (see [sessions](sessions.md#deleting-a-cohort-session)).

The worker's session watcher (`nats_worker/session_watcher.rs`) opens a new
follower from its cursor 250 ms after any end, passing the log its first
follower was on. When its first open, or a reopen, fails with `LogEndedError`,
the watcher logs one info line and ends. So a deleted cohort session's watcher
ends at its first open or reopen after the deletion, not at the deletion itself;
until then it sees nothing more. A legacy session's watcher, or one in a process
that never knew the session as cohort, keeps retrying stream-not-found every 250
ms. Either way the turn ends through lease loss, since the cascade deletes the
session's lease, and the watcher is stopped with the turn's other tasks.

An ordered push consumer still needs a deliver subject of its own: one built
from `OrderedConfig::default()` has none, and the server refuses it for
carrying an idle heartbeat.

The rule above covers long-lived consumers. The other sanctioned path, for
bounded reads, is the shared reader in `nats_session_log/batch_consumer.rs`: a
short-lived ephemeral pull consumer, with no acknowledgements and one
in-memory replica. Three reads use it: `ObserverCut::read_forward`
(`nats_session_log/observer/forward.rs`), which reads a session's log forward
to a cut, and the two `NatsSessionLog` loads that read a range of entries,
the cohort walk (`cohort/prefix_walk.rs`) and the legacy range read
(`legacy_range.rs`). It is not an ordered consumer: async-nats sends an
ordered consumer's pulls with no byte limit and offers no way to set one, and
a lost ordered consumer is recreated where this read should fail.

The reader pulls one batch at a time, at most `FORWARD_BATCH_MESSAGES` (512)
messages and `FORWARD_BATCH_BYTES` (1 MiB), and asks for the next only once
it has handed out the last. So the client never holds more than one batch:
1 MiB, or one larger entry. Each pull doesn't wait (`no_wait`), so the broker
answers at once. NATS 2.15.3 answers a byte-capped pull in four ways:

- `409 Message Size Exceeds MaxBytes` once the next message doesn't fit what
  is left of the cap. That message stays for the next pull.
- The same `409`, with nothing delivered, when the next message alone is
  larger than the cap. Every capped pull is refused the same way, so the read
  then asks for that message alone with no byte cap.
- `409 Batch Completed` after a pull that delivered all it asked for. It can
  arrive after the read has moved on, so each pull is answered on its own
  inbox subject and a status for an earlier pull is ignored.
- `404 No Messages` when nothing more is there. In a forward read, before the
  cut's bound, that means entries went away after the consumer was opened: a
  legacy read steps over them as holes and ends at the bound, and a cohort
  read fails with `ObserverIdentityLost`, as for any purged prefix.

`503` (no responders) means the consumer is gone. A forward read fails then,
as it does when the broker doesn't answer within the read timeout; it never
recreates the consumer.

A pull in flight belongs to the read, not to the `next()` call that sent it,
so a cancelled `next()` leaves it for the next call to finish before another
pull goes out.

A forward read deletes its consumer in the background when it reaches the
cut, fails, or is dropped, so the last entry is handed out without waiting for
the delete. Every read names its consumer and holds the handle that deletes it
before asking the broker to create it, so one cancelled while it opens leaves
none behind either. The broker may handle that delete before the create it
followed, so a delete that fails for a consumer whose create was never
answered is tried again after 100 ms, 500 ms and 2 s. That needs a Tokio
runtime; a read dropped outside one leaves its consumer for the server to
remove after five minutes without a pull. The threshold is that long so a pass
held up by a slow client keeps its consumer.

The loads use the consumer only to go faster. The cohort walk opens one on
`<prefix>.*` from just after entry `first`, and the legacy range read an
unfiltered one on the session's own stream from the range's start, so it reads
every message the lookups by sequence would. When the consumer can't be opened,
fails mid-read, or has nothing more before the range's end, the load goes on
from where it got to with one leader read per entry: `next_by_subject` for a
cohort, by stream sequence for legacy, stepping over holes as before. If the
consumer is on a replica that hasn't applied the newest appends, or the broker
refuses the create, the load falls back and costs more requests, never
entries. `nats_session_log_replicated_load.rs` checks that loads through other
servers return every acknowledged entry; the refused-consumer tests cover the
fallback itself.

A load waits at most `LOAD_CONSUMER_TIMEOUT` (2 s) for the broker to create
its consumer, to answer each pull, and to delete the consumer, where a forward
read waits the full read timeout (10 s). Giving up on the consumer only means
reading by number, so a stuck server hosting the consumer, or a slow meta
leader, costs a load about two seconds rather than ten or twenty. A forward
read has no fallback and fails instead, so it keeps the longer bound.

A load waits for its consumer's delete (`Reading::finish`) on every path,
rather than leaving it to the background. A blocking load
(`SessionLog::load_events`) runs on a current-thread runtime that is dropped
as soon as the load returns, which would cancel a background delete and leave
the consumer for the five-minute threshold. A load cancelled while it waits,
or whose delete fails or times out, leaves the delete to the dropped reader,
as above. A blocking load whose create timed out is an accepted exception on a
degraded cluster. With no answer it can't tell whether the consumer exists,
so its dropped handle deletes and retries in the background, but only while
the load goes on reading by number: the load's runtime, and any retries left,
go when it returns. A create that lands after those attempts leaves its
consumer until the five-minute threshold removes it.

A load that can't open its consumer logs why at debug, except a create the
broker refuses with a JetStream error, such as its consumer limit. That
persists until someone acts, so it is logged as a warning, at most once a
minute per process.

A range of `READ_BY_NUMBER_MAX` (three) entries or fewer, which is what a
live-follow or interrupt poll mostly finds, is read by number instead: by the
cohort walk, the legacy range read, and `ObserverCut::read_window` for a
cohort window. Three lookups cost no more than a consumer's requests and
spare the cluster work of its create and delete: a legacy range's consumer
costs three (the create, a pull and the delete), and the cohort walk's a
fourth, the lookup of its first entry.

A worker activation reads its session's whole log from many separate call
sites before its first model request (21 on a plain turn). While a
`HeldLogView` from `hold_log_view` exists for a session, its cohort whole-log
reads (`load_events_async`, `load_events_latest_async` and
`load_events_at_least_async`) share one copy (`nats_session_log/held_view.rs`).
The worker takes a hold when it claims an activation, on admission or from
a parked busy waiter, and moves it into the session task, which keeps it
until it ends. Each read fetches the tail. When the log has grown, it
also checks that the copy's newest entry still has the same stream sequence,
then walks only the entries after it. Any other answer, such as another
server or location, or a tail that has moved without growing, reads the whole
log again. The newest-entry check is enough only because entries leave a
cohort prefix when the whole prefix is purged, so a copy is kept only from a
stream with `deny_delete` set, which costs one `STREAM.INFO` per full read. Legacy
logs, ranged reads and the required read don't use the view.

### Changing a JetStream consumer's configuration

`Stream::get_or_create_consumer` returns an existing consumer unchanged, so a
configuration change made there never reaches a cluster that already has the
consumer. Use `create_consumer`, which updates it, and pass every field: an
update replaces the whole configuration, and async-nats leaves zero values
out, so an omitted field falls back to the server default. `backoff` has three
effects the activation consumers depend on (`activation_transport.rs`): NATS
replaces `ack_wait` with the backoff entry for the delivery count, a progress
ack restarts the timer against the current delivery's entry, and a NAK asking
for `delay` on delivery k waits `delay - ack_wait + backoff[k-1]` — with this
consumer's `backoff[0] == ack_wait`, that is exactly `delay` on the steady
deliveries. A message that reaches `max_deliver` is never delivered again, even
after the limit is raised, and lowering the limit below a message's delivery
count drops it without the max-deliveries advisory. See [Delivery limits](../nats/activation.md#delivery-limits).

### Acks are fire-and-forget on their own connection

`Message::ack` and `ack_with` only queue a publish, and they queue it on the
connection the consumer's `jetstream::Context` came from. On a named cluster a
worker's `jetstream` and `client` are separate connections, so before the
process exits, flush `jetstream.client()`: flushing `client` let the SIGTERM
handoff NAK go unsent, and the next worker waited out the 30-second ack wait
(`flush_shutdown_disposition` in `daemon_runtime.rs`).

To see a NAK in a test, subscribe to
`$JS.EVENT.ADVISORY.CONSUMER.MSG_NAKED.<stream>.<consumer>` before the NAK.
Consumer info's `num_redelivered` won't show it reliably: it counts redelivered
messages not yet acknowledged, so it falls back when one is acked, and an
earlier message's ack can hide a later redelivery.

### `Client::drain()` only queues connection shutdown

In async-nats 0.53, `async_nats::Client::drain()` queues the drain command on
the background connection task and returns `Ok(())` before the socket closes (a
drained client never reconnects). When a test or caller needs the connection
closed before running its next NATS check — rather than racing a half-open
socket — poll `client.flush().await` until it returns `Err`
(`a_failed_lease_lookup_is_unavailable_not_a_missing_lease` in
`crates/harnx-review/tests/it/local_mode/tools.rs`).

### Opening KV buckets read-only and stream squatting

`jetstream.get_key_value(bucket)` wraps every `get_stream` failure — a broker
outage, permissions error, timeout, or `STREAM_NOT_FOUND` — in
`KeyValueErrorKind::GetBucket`. Never treat `GetBucket` alone as "bucket does
not exist": inspect the inner `GetStreamError` for `ErrorCode::STREAM_NOT_FOUND`
via `harnx_runtime::nats_admin::kv_bucket_missing`, or check
`get_stream("KV_<bucket>")` first (`open_registry_store` in
`crates/harnx-runtime/src/nats_tool_provider.rs`).

If a plain stream without KV settings (such as default
`max_messages_per_subject: -1`) squats at `KV_<bucket>`, `get_key_value` rejects
it with `KeyValueErrorKind::InvalidStoreName` rather than `GetBucket`. Tests can
create such a plain stream to trigger an unreadable-bucket error
deterministically without a mocking proxy
(`an_unreadable_session_metadata_bucket_is_unavailable_not_a_missing_session` in
`crates/harnx-review/tests/it/local_mode/tools.rs`).

### `kv::Store::status()` serves cached stream info

`kv::Store::status()` clones the stream's cached info, so a `max_message_size`
or other limit changed after the handle was opened stays invisible to it.
When a size-rejection retry must plan against the limit that actually rejected
the write, read the config fresh with `jetstream.get_stream(...).info()`.
`InvocationJournal::complete_bounded` hit this: its typed-size retry re-planned
an image offload against a stale ~1 MiB budget, and the real 8192-byte row cap
turned the single retry into a fatal completion
(`crates/harnx-toolset-server/src/invocation_journal/completion.rs`).
Reading a config just to modify and update it in one step is fine with
`status()`, which is why several test helpers still use it.

### NATS routing role is per-binary, not derived from env

`Config.nats_routing` (`NatsRouting::{Default,Cluster(name),FrontendLocal}`) controls
whether a process resolves the reserved `__local__` cluster locally or rejects it.
The role MUST be set per-binary at bootstrap, never inside shared `Config::init`/
`init_headless`:

- **Front-ends** (`harnx` CLI, `harnx-serve`): call `apply_frontend_nats_routing()`
  after `Config::init`, which reads `HARNX_NATS_SERVER` and sets the role to
  `Cluster(name)` when present, or `FrontendLocal` when unset. Under `FrontendLocal`,
  `resolve_nats_server(__local__)` resolves to the auto-managed, file-lock-elected
  local broker and ignores operator `HARNX_NATS_URL`/`HARNX_NATS_TOKEN`.
- **Workers/tool servers**: `init_headless` without the call, keeping
  `NatsRouting::Default` so their injected `HARNX_NATS_URL/TOKEN` handoff reaches
  `resolve_nats_server(__local__)`.

Deriving the role from `HARNX_NATS_SERVER` inside shared init would break
workers: a worker must read its parent's injected `HARNX_NATS_URL/TOKEN`
endpoint for `__local__`, but it can inherit an operator's `HARNX_NATS_SERVER`
from the container environment. Because the worker never calls
`apply_frontend_nats_routing()`, it stays `Default` regardless of that env var.
The seam is `resolve_nats_server()` at `nats_split.rs:234`:
`NatsRouting::Default` → reads env handoff; `NatsRouting::Cluster` → bails;
`NatsRouting::FrontendLocal` → resolves auto-managed local broker.

Workers must not use their own `HARNX_NATS_SERVER` as the Web UI's display
default when recording `web_session_url`: the UI may use a different default.
Qualify non-`__local__` agent names with their cluster. Never call
`apply_frontend_nats_routing()` in a worker process.

### harnx-serve shares one client per named cluster

`harnx-serve` calls `share_nats_clients()`
(`crates/harnx-runtime/src/config/shared_nats_clients.rs`), so every resolve of
a named cluster returns the same `async_nats::Client`. The cache is keyed by
the settings that shape the socket (url, token, user, password, TLS settings,
`ignore_discovered_servers`) and never evicts: the client reconnects without
limit. Two cases follow from that:

- `tls_cert`, `tls_key` and `tls_ca` files rotated in place keep the same key,
  and the client's TLS config was built once, so serve picks them up only
  after a restart.
- A config that names a different `url` or login for the cluster is a
  different key, so the next connect opens a new client. The old client stays
  open, reconnecting, until serve restarts.

Racing first connects share one attempt, which runs on its own task so a
caller that gives up doesn't stall it; a failed attempt is not cached. A hit on
a client that is reconnecting waits for it within the 15-second recovery
budget a fresh connect would have had. A cached client that never reconnects,
because the broker stays down or now refuses its credentials, is never
evicted either: until serve restarts, every attach that uses it waits the full
15 seconds and then fails, as a fresh connect to that broker would. The
managed local broker is not shared.
Workers, the CLI and the TUI still connect per call.

### Connect through `NatsEndpoint`

async-nats parses the credentials in a `nats://user:password@host` URL and never
sends them: it logs in only with what its connect options hold. A broker with
`no_auth_user` then accepts the connection as that user, so nothing fails until
a permission is missing. `NatsEndpoint::connect()` takes the credentials out of
the URL (`crates/harnx-nats-common/src/connect/login.rs`) and applies the TLS and
server-pool settings, so connect through it, or through
`Config::connect_nats_server`, and not with `async_nats::connect(url)`.

### `NatsEndpoint` `{:?}` formatting and env/connect errors carry secrets

`harnx_nats_common::connect::NatsEndpoint` derives `Debug` and stores `token`,
`password` and `url` (which may carry userinfo) in plain strings, so never log or
format an endpoint with `{:?}`. To name a broker, print
`connect::redacted_url(&url)`. `NatsEndpoint::from_env()` also preserves
`VarError::NotUnicode` as an error source holding raw environment bytes. When
printing startup or connection errors to stderr or logs, pre-validate Unicode
and replace connect failures with fixed variable-naming text (see
`crates/harnx-review/src/nats.rs::endpoint_from_env` and `connect`).
