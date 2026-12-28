# Durable sessions and transcript protocol

[Documentation](../README.md) · [Contributor guide](README.md)

Extend durable entries, metadata, and follow-mode readers safely.

### Session log entries and transcript protocol

Local broker failover keeps the authenticated endpoint stable and runs election
through `nats_local_server::LocalBroker` even while a frontend is idle. Create
production connections with `harnx_nats_common::connect::NatsEndpoint`; use the
operation-specific recovery helpers documented in
[Recovery contract and shared implementation](../nats/recovery.md#recovery-contract-and-shared-implementation). Retrying a handler whose side
effects are unknown is unsafe. Failover tests must retain existing clients and
in-flight work while removing the owner, rather than testing only fresh clients.

`SessionLogEntry` (`harnx-core/src/session.rs`) and `SessionEvent` (`harnx-core/src/event.rs`)
are different types with different change-cost:

- **`SessionLogEntry`** — durable transcript entries persisted to NATS. Adding a variant is a
  **transcript-protocol change**; canonical replay hard-rejects `Unknown`, so older workers
  cannot read transcripts with new variants. Deploy readers before writers. Precedents:
  `TurnEnd` (#1490), `Error` (#1545), `SubAgentStarted` (#1604).

- **`SessionEvent`** — advisory events emitted to live subscribers, not persisted. Adding an
  optional field (with `#[serde(default, skip_serializing_if)]`) is a safe additive change.
  Used when a live client needs data that isn't in the durable entry (e.g. `after_seq` field
  in `HandoffCommitted` added in #1803).

When extending handoff or session metadata, check which type carries the data. The durable
entry is the source of truth; the advisory event is a convenience for clients that haven't
reloaded the transcript.

Required match-site updates (3 compile-time exhaustive matches):
- `config/session.rs` — reconstruction into `Session.messages`
- `nats_session.rs` — `render_log_entry_to_sink` (usually a no-op arm with comment)
- `session_history.rs` — `entry_type` and `entry_searchable_text`

Wildcard matches elsewhere (`session_reconstruct.rs`, fence helpers, etc.) compile without
changes but should be audited for correctness. `message_role_for_assignment`
(`config/remote_session_ops.rs`) is one such site: omitting `ToolCalls` made
`renumber_remote_messages_for_window` wipe every reloaded tool message's `log_seq`,
silently disabling TUI transcript actions on tool rows (#2557).

Compaction appends the messages it keeps to the log again, after its marker
(`relog_entries` in `config/session.rs`). A kept tool round becomes a second
`ToolCalls` + `ToolResults` pair with the original call ids and the original
timestamp. Code that counts rounds or calls over raw entries has to skip a
`ToolCalls` whose call ids were all seen earlier, as `analyze_session` in
`script_usage/session.rs` does; counting the copies doubles the figures for
exactly the long sessions that get compacted.

Tool rounds are "open" only through `interactions::pending::open_rounds`
(`harnx-runtime/src/interactions/pending.rs`); any new derivation of open or
suspended rounds must share it rather than copy the round-boundary logic. A
private copy in `interaction_checkpoint/guard.rs` that skipped `Clear` let a
pre-Clear suspended round be redispatched after `.empty session` (#2744 review),
which also required `find_orphan_tool_calls` and
`nats_worker/agent_loop/handoff_recovery.rs` to honor `Clear` separately. The durable interaction and surface variants (`ToolCallCompleted`, `InteractionRequested`,
`SuspensionReady`, `InteractionResponse`, and `SurfaceAction`) follow the readers-before-writers
rule above. For `SessionLogEntry::SurfaceAction`, the writers are `harnx surface act`, the TUI surface
action modal, the `harnx-serve` `session/surface_action` RPC, and the worker control path.
Readers across the cluster must be upgraded before producers write any `SurfaceAction` entries.
Control clients must also upgrade before workers: older clients cannot parse the worker's
early `Pending` acknowledgement and fall back to idle execution after 40 seconds, risking a
duplicate tool run while the worker is still executing. Rollback below this release is one-way
once any `SurfaceAction` exists in a transcript, because older readers hard-reject unknown log
entry variants. Reader arms live in `config/session/replay.rs`, `session_history.rs`, and
`interaction_checkpoint/guard.rs`, and rollout order plus the `harnx_interaction_checkpoints`
store are documented in [Cluster rollout and rollback](../middleware/deployment.md#cluster-rollout-and-rollback).

Mid-tool entries (arriving between `ToolCalls` and `ToolResults`) must be queued in
`messages_queued_during_tool` during reconstruction so tool_use→tool_result adjacency is
preserved. See `SubAgentStarted` handling in `config/session.rs` for the pattern.

A `ToolCalls`+`ToolResults` pair replays into ONE `MessageRole::Tool` message whose `log_seq`
is the `ToolCalls` seq (`config/session/replay.rs::tool_results`); the `ToolResults` seq itself
produces no message. The live TUI path mirrors this: a `ToolCalls` entry holds a round's
assistant prose and calls, so an `AssistantText` backfill in `assign_live_log_seq`
(`harnx-tui/src/agent_events.rs`) keeps `pending_tool_seq` — prose and `ToolCall` items of
one round share a single `LogSeqAssigned` seq. Break either mapping and tool rounds get
`seq: None`, which silently disables TUI delete/edit/rewind on those rows.

Tool-round pairing across replay and legacy id-less body lookups
(`session_history/body.rs::Lookup`) shares `config/session/replay/ordering.rs`
(`Ordering` + `classify`) rather than duplicating round-boundary rules. Two
invariants apply when consuming `Ordering`:
- `RowKind::Clear` drops any pending round and emits `Action::Clear`, not
  `Action::Round`, so callers tracking an open round across `Action::Round` must
  reset on `Action::Clear` (`Lookup::pair` does this).
- `Ordering::new(ignore_system)` skips `MessageRole::System` only when
  `!session.agent_instructions.is_empty()` (`config/session/replay.rs`), keeping
  an open round alive across a system row (such as a runtime note); pass the
  active session's setting rather than defaulting to `false`.

Calls without a durable `ToolResults` entry replay as synthetic `{"error": ...}`
placeholders (`is_synthetic_tool_result` in `config/session/replay.rs`). They exist
only in reconstructed `Session.messages`, so `compaction/transcript.rs` omits
`call_id` on them even though `tool_status` renders them `status="completed"`
because they carry no `isError` field.

Session identity is `(agent, local_id)` within a cluster. Use `Session::storage_key()`,
`NatsSession::storage_key()`, or `SessionInitializer::session_key(local_id)` for all
broker storage, control, execution, and parent references. Internal protocol fields
named `session_id` carry this key; public metadata, tool results, hooks, and
confirmation requests retain the local ID.
See [Session identity](../nats/storage.md#session-identity). Do not pass a local ID to by-key APIs.

The storage key (SHA-256 of JSON `[agent, local_id]`) is distinct from the bare
local ID used in web routes. A web session URL `/agents/{agent}/sessions/{session}`
uses the bare `local_id` (percent-encoded), while storage keys go to KV buckets
under `sessions/{storage_key}/...`. The `web_session_url` property records the web
route, not the storage key. See `harnx_core::session_identity::session_key` for
derivation and `crates/harnx-runtime/src/nats_worker/web_session_url.rs` for an
example of the distinction.

Client/control code can append to another session's log via
`NatsSessionLog::new(jetstream, storage_key)`. Worker/tool output must instead go
through the session log backend while holding the lease, so the append is fenced
on the tail the turn last observed and a `Cancel` that landed meanwhile stops it.

Read and write a session's log only through `NatsSessionLog`; don't name a
`SESSION_<hash>` stream in new code. Where the log lives comes from the
session's metadata record (`nats_session_log/location.rs`): a record with the
`dev.harnx.session_log` extension is a cohort session, whose entries are
subjects under one prefix of a shared stream (see
[storage](../nats/storage.md#jetstream-resources)), and anything else is a
`SESSION_<hash>` stream. The numbers the API takes and returns are entry
numbers, counting from 1 within the session. They equal stream sequences only
for a `SESSION_<hash>` stream, so never pass one to a raw JetStream call.

A new session's layout is decided where its record is created, and nowhere
else. `SessionInitializer::for_agent` (and so `named` and `inline`) asks for
the cohort layout; the creation functions (`create_or_read_metadata` in
`nats_session/metadata.rs`, and the short-ID and invocation reservations in
`utils/session_name.rs`) resolve that request through
`SessionMetadataStore::creation_initializer`
(`nats_session_metadata/store/creation.rs`) before they write the record. Its
pure core, `creation_layout`, answers legacy when the connected server is older
than `COHORT_LOGS_MIN_SERVER` (2.15, checked by `cohort_logs_supported` in
`session_log_layout.rs`), and `creation_initializer` then logs one warning per
process. On a newer server `creation_layout` refuses an agent name that
`agent_label` can't turn into a stream name, with `cannot create a session for
agent '<name>': <reason>`. For a legacy session it refuses, with the same
error, a name that `SessionRef` can't carry. `create_or_read_metadata` also
refuses to create a record for an explicit session ID that `SessionRef` can't
carry. Earlier releases could write such records: they still open, but a prompt
to one fails.

Then the claim checks the storage key's own `SESSION_<hash>` stream
(`claim_layout`): a cohort request for a key whose stream exists becomes a
legacy session, and the caller's legacy probe decides whether the stream
blocks the claim: any stream for `create_or_read_session_metadata`, one that
holds entries for the opens. A short-ID reservation skips such an ID for
another. An invocation's reservation takes it as a legacy session instead,
so a replay of the same invocation finds its record there. Skipping it would
leave the ID without a record; the orphan-stream sweep, which removes
`SESSION_` streams that have no record, could then remove the stray stream,
and a replay would find the ID vacant and create a second session. A read of
a session that has no record yet creates that empty stream, so this is an
ordinary case, not corruption.
`with_log_layout(SessionLogLayout::Legacy)` exists for tests of the legacy
layout; production code other than this decision doesn't call it. An existing
record keeps the layout it names, whatever the initializer asks for.

A process that has not read a session's record takes it for a legacy session
and tries its `SESSION_<hash>` stream first, so a legacy log costs no metadata
request and keeps working while the metadata bucket is unavailable. Only when
that stream is missing is the record read, and only what was read is cached.
This rests on one invariant: **a cohort session never has a `SESSION_<hash>`
stream.** Nothing creates one before a fresh read of the record says the
session is legacy, and creation writes no cohort record for a storage key
whose own stream exists (see above). Those two checks alone leave a race: a
stream creator reads the record and finds none, a record creator finds no
stream and writes a cohort record, and then the stream is created. So each
side checks the other again after its own write, and for both checks to
miss, each second look would have to come before the other side's write,
which contradicts the order the race needs.

- The record creator, once its write of a cohort record succeeded, looks
  the own stream up again (`make_cohort_record_legacy_if_own_stream` in
  `utils/session_name.rs`, for named claims, short IDs and invocation
  reservations). When the stream exists, empty or not, it rewrites its
  record to legacy with a compare-and-set patch that removes the location
  only while the record still names the one it wrote: the rule the claim
  applies when it sees the stream before the write. The creator has not
  returned the session yet, but another process that knows the ID can read
  the record between its write and this rewrite (see the open cases below).
  It deletes no stream, and returns the record as the rewrite stored it. A
  failed lookup or patch is logged and leaves the cohort record as created.
- The stream creator reads the record once more after the create. If it now
  names a cohort location, it looks the stream up again and deletes it when
  it is empty, then fails with the same "read its record again" error as the
  read before the create. A stream that holds messages beside a cohort
  record may be a split log, unless the record creator has made the record
  legacy since, and is logged as an error and left. If that second read
  fails, it removes the stream the same way when it is empty and returns
  the read's error: a later call would find the stream and use it as legacy
  without reading the record.

Some cases stay open. In the first three a stream can remain beside a cohort
record, and a process with no cached answer reads it as the session's log.

- A stream creator on v0.37.0 makes no second read.
- A record write whose acknowledgement was lost gets no check: the record
  found afterwards may be another creator's, already in use, and making it
  legacy would orphan the entries in its cohort log. A replay that finds its
  own record does not repeat the check either.
- A stream creator that may not delete streams (the A2A backend role in the
  sample permission profile) logs the failure and leaves its stream in
  place. The stream stays beside the cohort record unless the record
  creator's lookup saw it and made the record legacy, in which case it is
  the session's log.
- A message appended to the stray stream in the one round trip between the
  stream creator's lookup and its delete is lost with the stream.
- A process that reads the record between its write and the record
  creator's rewrite, such as the stream creator retrying after its "read its
  record again" error, can write entry 1 under the cohort prefix
  (`prepare_first_entry` checks only that a fresh read names the location).
  Its later appends follow that entry from its cached location, while every
  other process reads the legacy record and the own stream. Those entries
  sit under a prefix no record names until the
  [cohort stream sweep](../nats/retention.md#cohort-stream-sweep) purges it.

`ensure_stream` (`nats_session_log/legacy_stream.rs`), the one function that
creates a session's own stream, reads the record again right before it
creates one, and tells a record that was deleted from one that never
existed: a purge leaves a deletion marker at the record's key, for an hour,
or for good in a bucket that doesn't allow per-message TTLs. While the marker
is the newest message there, the session is refused as deleted, whatever
its layout was, and no stream is created. A log with no record and no
marker, or no metadata bucket at all, is legacy and gets its stream. A
session created again writes a new record over the marker and gets its
stream as before.
Creating a stream costs a lookup and a record read before the create, and
another record read after it; finding one that exists costs the one lookup.
Both record reads retry a bucket open the broker can't answer for now, for
the recovery window, as an append's own record read does: a broker restart
must not fail a creation that used not to need the bucket.

The cache keeps each answer for the server it was read from, by the id of the
server the connection is on: a storage key names no cluster, and the TUI and
`harnx-serve` can hold connections to several clusters, where the same agent
and session ID are two sessions. Two clusters never share a server id, and
every connection to one server shares its answers. On a cluster of N servers a
session's answer is learned once per server, and a restarted server has a new
id, so its sessions start cold, as in a new process. A client whose first
connect has not completed has no server id yet, and neither reads nor writes
the cache. What this page says a process knows, it knows per server.

The record is read again where a stale answer would do harm: before writing
entry 1, before reporting a log as empty or its stream as missing, before a
fenced append that finds its prefix empty where it expected entries reports a
conflict, before refusing an append to a location marked closed, and before
answering a page whose walk ended short of the tail it had just read. A read
past the tail of a non-empty cohort log does not re-check, which keeps idle
polls at one broker request. That is only correct if a session's location is
replaced after its old prefix has been purged, so code that deletes or moves a
cohort session must purge first.

A cohort entry's message id starts with `<storage key>:<incarnation>:`. Each
incarnation of a session has a prefix of its own, ending in its incarnation, so
a session deleted and created again on the same day never reads an earlier
incarnation's entries as its own. The deletion cascade purges the prefix the
record names; entries it leaves under a prefix no record names (when it could
not read the location) are orphans, which the
[cohort stream sweep](../nats/retention.md#cohort-stream-sweep) purges once
they are idle. A process whose
cached location names an earlier incarnation keeps reading and appending there
until that prefix is purged, and then finds it empty. A fenced append that
finds its prefix empty where it expected entries, or another incarnation's
entry at the tail, reads the record again before reporting a conflict, and
retries at the location the record names if it has changed. A refused append
reads the entry it tried to write and returns it when the message id is its
own, so a retry after a lost ack finds its entry even after others have
followed it.

The orphan sweep and `harnx list orphan-streams` find a cohort stream's
prefixes by listing only entry-1 subjects, one per prefix, from the stream
leader (`nats_session_log/cohort/prefixes.rs`). That rests on another
invariant: **a prefix that holds entries holds entry 1.** Numbering starts at
1, an append is accepted only while the entry it follows is the newest under
the prefix, the cohort stream has no age, message-count, byte or per-subject
limit, rollup, per-message TTL, subject delete marker TTL or retention other
than limits that could remove an entry on its own, and a purge removes a whole
prefix. A change that numbers from 0, skips a number, deletes single entries,
purges part of a prefix or gives the stream such a setting would leave entries
the listing can't see: the sweep would never remove them, nor the stream that
holds them. The sweep and the inventory list a stream only while its settings
match the ones it is created with (`mapped_stream` in
`cohort_stream_orphans/mapping.rs`), and report a stream that the stream
leader says still holds messages but that lists no prefix.

A cohort log exists once its metadata record names an open location. Nothing
else marks it as started: no per-session stream is made and no entry is
written up front. A legacy log exists once its `SESSION_<hash>` stream does.
Code that creates a session and needs other handles to append to its log
straight away calls `ensure_log_async` on a handle with a replica count
(`new_with_replicas` or `with_replicas`). Handles from `NatsSessionLog::new`
have none and only open logs that exist; they cannot create either kind of
stream, though they may write a cohort session's entry 1 once its cohort stream
exists. `ensure_log_async` looks before it creates: the session's own stream
first, then a fresh read of the record. So a cohort session never gets a
`SESSION_<hash>` stream, and a closed location is refused. Once a deleted
cohort session's record is gone, the record reads as legacy: a process that
knew the session as cohort refuses it as deleted, and so does one that never
read its record, from the deletion marker, while the marker lasts (see
[deleting a cohort session](#deleting-a-cohort-session)). Don't bootstrap a
log with a read instead: a read with a replica count creates a missing legacy
stream, but never a cohort stream.

Read the tail with `tail_number_async`, which answers the newest entry's
number (0 for none) without reading the entry, and follow a log with
`follow_after`. Outside `nats_session_log`, don't open a consumer on a
session's log or read a stream's `last_sequence`: a cohort stream's sequence
counts every session's entries. Neither call creates a log. `follow_after`
reads a cohort session's record each time it opens, so it answers any closed
location as a deleted transcript. `tail_number_async` reads the record again
only when the cached location is closed or its prefix is empty, so it answers
a close as deleted only once this process has seen it or the prefix has been
purged. The event sink stamps advisories' `after_seq` from
`tail_number_async` and from the numbers the worker's appends return, so it is
an entry number in both layouts. A cohort follower starts after an entry that
must still exist (or at the start of the prefix for 0) and stays on that
prefix. It ends with an error at an entry numbered no higher than the last it
delivered; the caller decides where to follow from next (see
[NATS](nats.md#following-a-sessions-log)).

A required read (`load_events_latest_required_async`) of a cohort log fails
when the record names a closed location, when the record is gone, the session
has no stream of its own and this process knew it as cohort (see
[Deleting a cohort session](#deleting-a-cohort-session); a process that didn't
gets the stream-not-found error of a legacy session with no stream, and a
`SESSION_<hash>` stream that exists is read as the legacy log it is), when the
cohort stream is missing, and when the log changes under the read three times in a row (each
time it reads the record again and starts over where it now points). An open
location whose prefix holds no entries is an empty transcript when a second
read of the record still names it and its stream exists; a location the record
no longer names counts as a change. That is the price of having no started
mark: a prefix emptied behind the record's back, by an operator purge or by a
cohort stream lost and created again by another session, reads as a new, empty
log. A legacy stream's sequence counter shows that its entries were removed; a
cohort prefix has nothing like it. The opposite gap, a new session adopting
entries no record names, can't open: a new prefix holds nothing until the
session appends to it. So the creation claim
(`nats_session/metadata.rs::create_or_read_metadata`) doesn't look under the
prefix. It asks only whether the storage key's own `SESSION_<hash>` stream
exists, with `NatsSessionLog::own_stream_exists`, which makes one lookup and
never creates the stream; when it does, the session is created legacy, and
the caller's probe decides whether that stream blocks the claim (`Orphaned`).

The worker appends the durable `HandoffCommitted` entry **before** emitting the advisory
`SessionEvent::HandoffCommitted` (see `agent_loop.rs:979-1001`). This guarantees a live
handoff's sequence is strictly greater than any attach boundary captured before the commit,
enabling clients to gate navigation on `after_seq > attached_seq`.

The handoff tool result in parent `ToolResults` is prepared before dispatch: the runtime
reserves the child session ID during tool execution, and the result includes both the target
agent and child session ID in text (`"Handing off to <agent>; target session: <id>."`) and in
a structured `handoff: {agent, session_id}` marker without a user-only audience restriction.
Subsequent dispatch reuses the reserved ID, ensuring parent model context, session dumps, web,
and TUI interfaces link to the exact child session.

Worker appends go through `FencedSessionLogSink`, which carries the lease fence and
the expected tail. Stream-tail CAS is the authority: JetStream's finite dedup window
alone is not enough, so keep the same message ID and expected-last-sequence across a
retry and treat a conflict as a decision to re-read, never as a reason to append
again. A `Cancel` is an ordinary log entry any holder of the session can write,
including frontends that hold no lease. See [Interruption](../nats/interruption.md#interruption).

Fenced appends from one process to one session take turns through a per-session
queue in `nats_worker/backend.rs` (`wait_append_turn`). A tool round records each
call's result from its own task as the call finishes, and racing those siblings
for the tail exhausts the bounded CAS retry ("session log tail kept moving"). New
fenced write paths must go through the backend's fenced append methods so they join
the queue. Read the expected tail before queuing, never once the turn comes: a
`Cancel` that lands during the wait must reach `resolve_conflict` as an entry past
the expected tail. A lease can lapse during the wait, so a writer that confirms
ownership does it inside its turn (`append_event_fenced_with_revalidated_lease`).
A `Cancel` never queues: it competes through the tail CAS so it is not stuck
behind the results of the work it stops. The CAS retry remains the guard against
writers in other processes.

A lease record carries its holder's liveness identity: pid, a one-way hash of
the host identity (machine id, boot id and pid namespace on Linux) and, on Linux,
process start time. A worker that finds a session lease whose holder is provably
dead on this host reclaims it right away (CAS purge at the observed revision, then
a normal acquire) instead of deferring until the TTL expires — that is what
keeps a one-shot `prompt` retry on the same session fast after `--timeout-secs`
killed the previous worker. Proof means dead: the pid is gone, or exists but is
a different process or a zombie. Anything else — missing identity fields
(records from older binaries), a different host or pid namespace, a live pid,
EPERM, or any platform that can't record a strong host identity (macOS and
Windows never reclaim; Linux needs a readable boot id and pid namespace, and a
machine id alone never suffices) — keeps the TTL as the only reclaim path for
generic acquisitions (GC and k8s leader election). Worker activation has a
second path: a lease still present past three effective TTLs on the broker's
own clock (`STREAM.INFO` `ts` minus the entry's `created`, never the worker's
UTC; a present-but-unknown TTL or unusable time evidence disables it and parks
the holder) is reclaimed by the same revision CAS. See the age-recovery bullets
in [Latency contract](../nats/latency.md#latency-contract). Never reclaim a holder that
keeps renewing within its TTL, and never let a frontend wait on a lease (see
[Interrupt acceptance](runtime.md#interrupt-acceptance)).

Every write to a lease key must leave it expiring. A plain `delete` or
`delete_expect_revision` leaves a marker with no TTL that stays until the key
is written again, so releases, reclaims and forced deletions use
`purge_expect_revision_with_ttl` / `purge_with_ttl`. And never take a lease with
async-nats' `create_with_ttl`: over a delete or purge marker, which every
released or expired lease leaves, it retries with a plain `update` and drops
the TTL, so a holder that dies before its first renewal keeps the session
forever. `nats_lease/slot.rs` publishes the create itself, expecting the
marker's revision.

The follower watchdog reads those markers: one newer than the marker it saw
before the turn's activation means a worker took the lease and lost it unseen
(`nats_lease/trail.rs`). So write a marker only over a live lease. Deleting a
session is the one exception, because it leaves no turn to follow.

### Deleting a cohort session

The deletion cascade closes the location the record names, purges the entries
under its prefix, and purges the record last (see
[identity and storage](identity-and-storage.md#deleting-a-cohort-sessions-transcript)
for the order and what a failure at each step leaves). The cohort stream stays,
even after its last session is deleted, until the
[cohort stream sweep](../nats/retention.md#cohort-stream-sweep) finds it old
and empty.

An append that finds the location closed fails with `LogEndedError`
(`nats_session_log/ended.rs`), `LogEnded::Deleted`, whose text is
`The transcript of session '<key>' was deleted`, and doesn't retry it: waiting
won't bring the record back. An append from a cached open location reads the
record only when the prefix is empty where it expected entries, so it keeps
appending until the purge and fails at its next append after it. Entry 1 of a
session with no entries can still land after the purge when its append read
the record before the close, and appends from a cached open location then
follow it; once the record is gone, the sweep purges those entries when they
are idle.

Reads that load entries through a handle from `NatsSessionLog::new`, which
only opens logs, answer an empty log once the location is closed, as they do
for a missing legacy stream: `load_events_async`, `load_events_after_async`
and `replay_from_async`, `load_events_at_least_async`,
`load_events_latest_async`, `load_window_async` and `load_entry_async`. Every
other read fails with the same `LogEndedError`: those reads through a handle
with a replica count, `last_entry_async`, `tail_number_async` and
`follow_after` on any handle, the required read
(`load_events_latest_required_async`) and `ensure_log_async`. Once the record
is purged, these answers hold in a process that knew the session as cohort,
as long as the session has no `SESSION_<hash>` stream (see below). In a
process that didn't, a call through a handle with a replica count that would
create the session's own stream (an append, `ensure_log_async`, or a read
that loads entries) fails with the same `LogEndedError` while the record's
deletion marker lasts. `tail_number_async`, `follow_after` and the required
read, which never create a stream, fail there with stream-not-found, and
calls through a handle from `NatsSessionLog::new` answer as for a legacy
session with no stream. A read through a cached location reads the record again
only when the location is closed or its prefix empty (see above), so it sees
the deletion once this process has seen the close or the prefix has been
purged. An observer cut captured before the
deletion fails with `ObserverIdentityLost` once the location is closed, and
still does once the record is gone.

Once the record is purged, nothing in the broker says the session was cohort,
and a fresh read answers legacy. The location cache
(`nats_session_log/location.rs`) keeps that knowledge per server: an absent
answer that replaces a cohort location, or another absent answer that did,
remembers the session was cohort, and a later record of either layout clears
it. A read that saw the cohort location but lost to the absent answer, having
started before the deletion and finished after it, sets it too, since its
caller goes on to act on that location. `known_cohort` reads it without a
request and answers `Deleted` for such an absent answer and `Located` while
the cache names a cohort location.
`ensure_stream` (`nats_session_log/legacy_stream.rs`), the one path that
creates a session's own stream, checks it on every handle, and checks it again
after the record read it makes before creating the stream: another read in the
process may have cached a cohort answer meanwhile, and a read that finds no
record and no marker for a session the cache knew as cohort leaves `Deleted`
behind, though the read itself saw nothing. A known cohort session's own
stream is opened if it exists, because the session may have been created again
as legacy, and is never created. When it is missing, `Deleted` fails with
`LogEndedError`; `Located` means the caller's legacy answer raced a
re-creation of the session as cohort, and fails with a plain error, which an
append's layout retry answers by reading the record again. So an append
through a handle from `NatsSessionLog::new` answers the same as one through a
handle with a replica count, and reads that load entries through it answer an
empty log for a deleted session, as for a missing legacy stream.
`tail_number_async`, `follow_after` and the required read, which never create
a stream, check `Deleted` too when the session's own stream is missing and a
fresh read says legacy, so they keep answering `LogEndedError` after the first
call has left the absent answer in the cache, instead of a stream-not-found
error. For any other session a missing stream gives the error it always did,
after the same requests.

This covers only processes that read the record while it named a cohort
location. Any other process, one that never read it, a restarted one, one
reading from another server of the cluster, or one whose 16384-entry cache
evicted the key, takes the session for legacy, and only the record's deletion
marker keeps it from creating a `SESSION_<hash>` stream for it: `ensure_stream`
reads the record before it creates the stream, and refuses the session as
deleted while the marker is the newest message at the record's key (see the
invariant above). Where the bucket allows per-message TTLs, the marker expires
after an hour. After that, `ensure_stream`'s read finds no record and no
marker, so a process that did not see the record while it named a cohort
location creates the stream through a handle with a replica count. We know of
no caller that writes to a deleted session that late: the worker's activation
check reads the record before a turn, and the frontends open a session through
its record, so both find the session gone first. Nothing enforces that for
other callers. Such a stream has no record, and it is not always empty: an
append through such a handle lands in it and is reported stored. While it
exists, the ID is created again as a legacy session in that stream, since a
cohort claim for a key with a stream of its own becomes a legacy one
(`claim_layout` in `nats_session/metadata.rs`), unless the caller's probe
finds that the stream blocks the claim (see above). When
session retention (`cleanup_remote_sessions_days`) is set, the orphan-stream
sweep (`session_stream_gc.rs`) deletes it once it has gone unwritten for the
retention window; otherwise `harnx delete orphan-streams` does, and so does
running `harnx delete session` again, since the cascade always deletes the
session's own stream.

A worker's session watcher on a deleted cohort session does not end when the
session is deleted: the purge leaves the shared stream and the watcher's
consumer in place, so the consumer just goes quiet. The watcher ends only when
its follower errors for some other reason and the reopen finds the session
deleted. A watcher first opened after the deletion ends at that open, as long as
this process knew the session as cohort. The turn itself ends through lease
loss, and the watcher is stopped with it (see
[NATS](nats.md#following-a-sessions-log)).

### Adding per-session data

Don't add a typed field to `SessionMetadata`. It denies unknown fields, so
every older reader fails on the records that carry the field, and during a
rolling deploy older workers stop running those sessions. Use an extension
namespace, which older readers keep as opaque JSON. Descriptive values that
agents or frontends set, such as a branch or issue link, belong in session
properties (`dev.harnx.session_properties`): a row in `PROPERTY_DEFINITIONS`
(`nats_session_metadata/session_properties.rs`) brings its validation, its
line in `harnx_write_session_meta`'s description and whether sub-agent
sessions inherit it. Identity-bearing properties (`user_id`,
`user_principals`) are the opposite: `read_only: true` and written only by
trusted creation code through `SessionInitializer`, because access rules and
agent tailoring trust what they hold. Internal lifecycle state that must stay
unwritable by clients and agents—such as `_experiment`—uses a leading-underscore
key inside `dev.harnx.session_properties` outside `PROPERTY_DEFINITIONS` and
outside public custom-property name grammar, skipped by generic `inherited()` and
`custom_count()` and updated only at trusted creation or fenced activation
boundaries. See [Session properties](../nats/storage.md#session-properties).

`SessionInitializer` is never serialized, so it can carry in-memory-only
fields (`metadata_patch` in `nats_session_metadata/initializer.rs`, applied
by `SessionMetadata::new` before the first KV create) without touching the
wire schema. Creation-time settings must ride the initializer so they are in
the initial record; reserve-then-mutate leaves the session briefly durable
without its intended settings, and the first-write regression tests in
`nats_session_creation.rs` reject that shape. When a caller has creation-provenance
constraints (such as sub-agent parent inheritance), `NatsSession::new_with_resolved_options_initializer`
(`crates/harnx-runtime/src/nats_session.rs`) verifies the resolved `SessionMetadataClaim`—including
a winner recovered after a create error—before repairing activity or opening a
creation-capable transcript.

### Following a session from another process

A process other than the one that sends the prompts can follow a session and
pick up where it left off. It registers a listener, gets a notice when a worker
starts running the session, and reads the session with `SessionFollower`
(`harnx-runtime/src/session_follower.rs`). A notice is empty and only means
"look at this session", so a process can also send itself one with
`session_notices::publish`.

Upgrade the workers before you register listeners, because older ones send no
notices. Then register:

- For a new session, call `SessionInitializer::with_listener`, so the listener
  is in the first metadata record. It does nothing if the session already
  exists.
- For an existing session, call `add_session_listener` on the metadata store,
  then send a notice with `publish`. A run may already be going without one for
  you, and yours brings the session into the loop below, even if you crash
  next. Both calls are safe to repeat.

Pull the notices from `session_notices::consumer`. Give it and `publish` the
cluster's configured `replicas`, because whoever creates the stream first
decides how many copies it has. For each notice:

1. Read the session key with `session_notices::storage_key_of`, and take a lock
   on that session that expires if you crash, such as a lease. Renew it while you
   follow. If the session is already being followed, by another process or by
   yours, nak the notice with a delay and stop here. Don't ack it: if the one
   following crashes, this may be the only notice left.
2. Open a follower at the position saved for the session. The default position
   reads the whole log.
3. Call `next()` until it returns `FollowItem::Idle`. Save `position()` each
   time you have dealt with an entry. A `Live` item is a preview: replace it
   with the entry that follows. Meanwhile, send a progress ack every 10 seconds
   or so.
4. Save `position()`, ack the notice and release the lock.

Ack only after `Idle`, or once you know that the session is gone. A worker sends
one notice for each time it takes the session's lease, not one for each prompt.
It runs queued prompts under the same lease, and sometimes acts on an approval
under it too. So don't stop for good at the end of a reply or at a request for
approval. While nobody approves, the worker lets go and the follower returns
`Idle`. An approval an hour later starts a run with a notice of its own.

A notice that isn't acked comes back 30 seconds after its delivery or last
progress ack, for up to 7 days, so when in doubt leave it unacked. A newer
notice for the same session replaces it, and then only the newer one comes back.

When you can't get to `Idle`, do one of these, then release the lock:

- **You have to stop early**, for a time limit or a shutdown. Save the position,
  send a fresh notice with `publish`, then ack the old one. A nak isn't enough,
  because it does nothing once a newer notice has replaced the old one. If
  `publish` fails, leave the old notice unacked. Before a shutdown, stop pulling
  notices first, so that another process gets the fresh one.
- **`open` or `next()` fails with `LogEndedError`.** The session was deleted, or
  deleted and created again, and the saved position is useless. Look up its
  record with `SessionMetadataStore::get`. If there is none, ack the notice and
  forget the session. If there is one, it may not have your listener, so add it
  again, and start from the default position. If that fails too, the deletion may
  still be going on: leave the notice unacked.
- **They fail with another error.** That can be a deleted session too. A session
  with a stream of its own fails with stream-not-found once deleted, and so can
  any deleted session opened at the default position. Look up the record. If
  there is none, ack and forget. If there is one, or the lookup fails, leave the
  notice unacked. An existing session with no entries may have no log yet and
  fail like this. That is fine, because its first prompt sends a notice.

Limits to plan for:

- Notices are best effort. One can fail to be sent, and an activation that fails
  before its run starts sends none. Nor does a `Cancel` written to a session that
  no worker holds. So send yourself a notice for each of your sessions now and
  then.
- A handoff's new session has no listener.
- `next()` can wait without end, for example on a stuck consumer, so set a time
  limit. Keep it well under the 7 days after which a notice expires, but long
  enough for an idle check to finish, as `FollowItem::Idle` describes.
- A session with a stream of its own (`FollowedLog::Legacy`), deleted and
  created again with another, counts as the same log, so its entries up to the
  saved position are skipped. To notice, read the record's `created_at` before
  you open the follower and save it with the position. When it has changed, start
  from the default position.
- A listener can have about 1,000 unacked notices at once, NATS's default. Beyond
  that it gets no new ones until it acks some. Sessions being followed and
  notices waiting after a nak both count.

## Durable vs Advisory Event Contract

`SessionLogEntry` (`harnx-core/src/session.rs`) is durable and persisted to NATS JetStream.
`AgentEvent` (`harnx-core/src/event.rs`) is advisory and emitted to the lossy fan-out subject
`sessions.{id}.events`. The durable entry is authoritative; advisories are best-effort previews.

### Follow mode MUST emit durable entries only

`SessionEventStream::attach()` (`nats_event_sink.rs:386`) subscribes to advisories first, then
loads durable history. Live clients call `refresh_history()` on wake to poll for newly committed
entries — this is REQUIRED because some durable entries (e.g. `TurnEnd`) have NO advisory event.

When implementing `--follow` or live-tail rendering (CLI or TUI):

1. Replay `stream.history()` for initial output.
2. In the follow loop, `tokio::select!{ next() | timeout | ctrl_c() }`.
3. On wake, record `old_len = stream.history().len()`.
4. Call `stream.refresh_history().await` and emit `history()[old_len..]` as `SessionLogEntry`. On transient failure, log and continue polling — reads fail fast; the caller owns retry cadence (see `CompletionPoller` in `nats_session/completion.rs`).
5. NEVER serialize `AdvisoryEnvelope.event` directly — it's a preview, not durable state.

`--follow` is read-only observation; it does not interrupt or cancel the running session.

### Session Unread State

Session-level unread state tracks sessions requiring user attention. Key endpoints:

- **TUI**: In the session picker, press `'u'` or `'U'` to toggle unread on the selected session.
- **Web**: SSE `/v1/agents/{agent}/sessions/{session}/events` emits `event: read-updated` when read-state changes, triggering session list refresh.
- **JSON-RPC**: `session/mark_read` and `session/mark_unread` methods control state.

Implementation details in [Session unread state](../nats/unread.md#session-unread-state).

### HTTP observer reads

`harnx-serve` attach/follow uses `SessionObserver`, an immutable incarnation-bound
cut and payload-light `ReplayPlan`, not `SessionEventStream::history()`.
Subscription precedes discovery. Each page of a cut is read forward from one
consumer. For a cohort cut, a page whose read runs out before its bound, a
page that finds an entry number missing in its range, and a missing referenced
entry all fail with `ObserverIdentityLost::StreamChanged`. Before reporting
that, the observer rechecks the record, so a record identity change takes
precedence. The read catches a same-incarnation purge and rewrite only when it
meets the rewrite mid-way; a prefix purged and rewritten in full before the
read starts, or an entry replaced before it is refetched, looks like the
original. See `nats_session_log/observer/forward.rs`,
`nats_session_log/observer/cohort_log.rs` and `tests/it/nats_observer/cohort.rs`.

An attach reads the log from entry 1 once. A path that already holds a plan,
such as the actor's cached history, the subscription's plan in remote follow, a
pending prompt's admission plan, or recovery's pinned plan, builds its cut's plan
with `observer_replay::advanced`. It reads only the new entries and falls back to
a full scan on an identity change, a frontier that moved back, or a legacy stream
that lost records below the cached cut. `advanced` reseeds generated IDs, because
the Web UI merges `MESSAGES_SNAPSHOT` by ID and an advanced plan must name the
same rows as a cold load. A new attach path that calls `ReplayPlan::discover` or
`LocalObserver::load` instead pays a second full read; `replay_full_scan_count()`
in `session_actor/tests/attach_scans.rs` pins the count.

Bounded polling runs independently of HTTP output until a watched outcome wins;
discovery progress isn't delivery authority.
One ordered writer advances its delivered fence only after the whole output unit
and required companions. A separate cancellation fence can retire queued live
output while HTTP is stalled.

Remote completion stops ordinary intake and freezes its committed ordinal before
waiting on output. The physical covering terminal row fences unattributed live
advisories; it does **not** cap completion snapshot content. Successful poll
completion retains its full read cut, including later queued prompts and post-turn
rows already read. Errors and biased interrupts don't gain a hydration point.
Missed durable controls recover at existing attach/Finished-with-base hydration
points, or on reattach after a nonhydrated error. Historical text never becomes
ordinary live deltas.

A writer that decides from an observer cut (admission, interrupts, surface
actions, compaction requests) appends with `ObserverCut::try_append`, which
fails with `ObserverIdentityLost` once the log the cut pinned is no longer the
session's. For a cohort session it writes only to the log the cut pinned. For
a legacy session it refuses a stream that was deleted or created again, and
creates no stream for a session already deleted. Its checks and its publish
are separate requests, so a legacy session deleted, or deleted and created
again, between them still receives the entry; `try_append`'s identity check
after the append reports that as a refusal, so the writer does not act on it.
The refusal is any `ObserverIdentityLost` variant, so match on the type.
`NatsSessionLog`'s own appends go wherever the session's record points now, so
after the session is deleted and created again they would put a decision made
from the old log into the new one.

See [observer memory](observer-memory.md) for measured costs, queue ownership,
remaining count-bounded transport exposure and reproduction commands. The
materialized CLI/TUI recipe above and standalone history API contracts remain
unchanged.
