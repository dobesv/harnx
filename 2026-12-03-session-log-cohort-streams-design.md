# Session logs in cohort streams

Design for [#3250](https://github.com/dobesv/harnx/issues/3250). Status: draft for review, 2026-12-03.

## Why

Every session has its own JetStream stream, `SESSION_<sha256(storage key)>`. Staging holds about
15,000 of them at R3, and each replicated stream is its own Raft group whether or not anything is
being written to it. Measured on 2026-12-03:

- 11,400 streams on each of the three original NATS servers, 5,800 on the two newer ones.
- 5.2–7.5 GiB resident and 1.3–2.6 cores per loaded server, with about 55 consumers in the whole
  cluster. The cost is the streams.
- The streams are small: about 200 messages and 1.6 MB each. The cluster writes about 2 session-log
  messages a second.
- The 14-day session GC holds the count steady at roughly 1,000 new sessions a day.

The staging manifests already work around the count: `minReadySeconds: 300`, a 60 s route write
deadline so a restarted server can catch up, and a scale-down block because a node move makes
thousands of streams elect leaders and stalls harnx for minutes.

## Goals

- Cut the number of session-log streams by more than an order of magnitude at the current session
  volume. The target is hundreds, not thousands.
- Every session stays at the cluster's configured replica count, idle or not, so a single NATS
  server restart or crash never makes a session unavailable.
- A fault in one stream affects a small, nameable set of sessions (about 1–2% at worst).
- Code above `NatsSessionLog` keeps seeing what it sees today: entry numbers that start at 1 and
  increase by 1 within a session.

## Non-goals

- Cold storage outside NATS (S3 and the like), or longer retention.
- Changing the KV buckets, the attachment store, the invocation journal or the activation streams.
- Converting existing sessions. They stay on their old streams until they expire.
- Faster transcript reads. A read may cost the same number of round trips as today.

## Anti-goals

- No session may read or write another session's entries, including through a by-number read such
  as the history tool's continuation selector.
- No lower replica count for idle sessions.
- No silent split, where two supported binaries write the same session to different places.

## Constraints found in the code

- Nearly all access goes through `NatsSessionLog` (`crates/harnx-runtime/src/nats_session_log.rs`,
  about 80 constructor call sites). Nine other places touch the stream directly; they are listed
  under "Code that changes".
- Several places assume entry numbers are contiguous within a session:
  `nats_session/fixed_admission/ticket.rs` (the prompt must be at `predecessor + 1`),
  `async_session/observation/snapshot.rs` (any jump is a gap), `observation/output.rs` (the last 32
  rows are the last 32 numbers), `transcript_view/kept_count.rs`, and `Session::next_seq()`. About
  116 test assertions use literal entry numbers. This rules out exposing raw stream sequences from a
  shared stream.
- "The stream exists" stands in for "the session has a log" in the creation claim
  (`nats_session/metadata.rs::transcript_exists`), in open-existing-only appends (`Cancel`,
  `CompactRequest`, fixed admission) and in the deletion cascade, which deletes the stream first so
  nothing can append meanwhile.
- The dedup window is per stream today, so several `Nats-Msg-Id` values are only unique within one
  session: the client-supplied A2A `messageId`, `prompt-stop:{seq}`, `invocation-stop:{id}`, the
  timing notice ids and others.
- `sessions.<key>.events` and `sessions.<key>.control` are core NATS subjects in the same
  namespace as today's log subject `sessions.<key>.log`.
- `SessionMetadata` denies unknown fields, so an older binary fails to read any record that
  carries a new typed field.
- The NATS server used locally and in tests is 2.11.6; staging runs 2.15. async-nats is 0.53.

## Approaches considered

1. **Cohort streams by agent and creation date (chosen).** One stream per agent per UTC day. With
   30–50 agents active a day and 14-day retention that is about 560 streams, each server hosting
   about 340. The busiest agent produces about 20% of output tokens, so the largest stream holds an
   estimated 200 sessions. When a day's sessions have all expired the stream is deleted whole, old
   days go quiet, and `nats stream ls` reads as a per-agent, per-day storage report. The cost is a
   lookup, because the creation date isn't derivable from the session key.
2. **Fixed hash shards.** 16 or 256 streams keyed by the first hex characters of the storage key.
   No lookup, but the streams live forever, every session delete is an interior purge, and a
   stream's contents mean nothing to an operator. Changing the count later needs a migration.
3. **Archive idle sessions.** Keep one stream per session while it is active, and freeze idle ones
   into an object. Inside NATS the archive is itself one shared stream holding most of the data, so
   it combines sessions anyway, and it adds a freeze/thaw state machine that races with appends
   that hold no lease.
4. **Drop idle streams to R1.** Removes the Raft group with no data movement, but an idle session
   is unavailable while its one server restarts and can't be resumed until it returns. Rejected
   against the second goal.

Within the chosen approach, three ways to number entries were considered:

- **One subject per entry (chosen).** The entry number is the last subject token. An entry is
  addressable by number in one request and the tail is one request.
- **One subject per session, raw stream sequences as entry numbers.** Rejected: the numbers become
  sparse, which breaks the contiguity assumptions above, and a by-number read could return another
  session's message unless every reader checks the subject.
- **One subject per session, entry number in a header.** Keeps subject counts low but needs a
  position cache to find entry `n`. This is the fallback if per-entry subjects cost too much memory
  (see "Unverified").

## Design

### Layout

| Thing | Value |
| --- | --- |
| Stream name | `SESSIONS_<yyyymmdd>_<label>`, for example `SESSIONS_20261203_pantheon__atlas` |
| Stream subjects | `slog.<yyyymmdd>.<label>.*.*` |
| Entry subject | `slog.<yyyymmdd>.<label>.<storage key>.<n>`, `n` counting from 1 |
| Stream config | Limits retention, file storage, 120 s duplicate window, the cluster's `replicas`, no `max_age`, description naming the agent and date |

`<yyyymmdd>` is the UTC date of the session's `created_at`. `<label>` is the agent name lowercased
with `/` replaced by `__`. Agent names must match `[A-Za-z0-9_/-]+` (the rule already in
`cid_url.rs::validate_agent_name`) and fit a length limit; the function that builds the stream name
rejects anything else, so a bad name fails at session creation with a clear error.

Sessions with no agent name use the label `inline`. They are a supported path today, not only an
internal one: `SessionInitializer::from_config` and `named_from_config` produce an inline session
whenever the CLI, TUI or serve starts a NATS session without a named agent, and
`tool_reservation_client.rs` creates one for `harnx call tool` and `harnx-mcp-server`. Making them
an error is a separate change.

The label doesn't have to be unique per agent. Two agents whose labels collide (`Alpha` and `alpha`,
or `a/_b` and `a_/b`) share a stream, which is harmless: the storage key in the subject keeps their
sessions apart, and nothing decodes the label. Lowercasing exists because JetStream uses the stream
name as a directory name and macOS filesystems fold case.

The `slog.` prefix is new so that no stream subject overlaps the core subjects under `sessions.`.

### Where a session's log lives

The session's canonical metadata record (`sessions/<storage key>/meta` in the `harnx_sessions` KV
bucket, which already holds every session's identity and settings) records the log location in a
new reserved extension, `dev.harnx.session_log`: the stream name, the subject prefix up to and
including the storage key, and the incarnation token. `SessionMetadata::new` sets it from the agent
name and `created_at` when the creation switch is on (see Rollout). A record without the extension
is a legacy session on `SESSION_<hash>`.

The namespace joins the reserved list in `validate_mutable_namespace`, so the generic extension
APIs can't replace or delete it, and it gets its own typed accessor like
`dev.harnx.session_properties`.

An extension, not a typed field: `SessionMetadataStore::list()` fails on the first record it can't
decode, so a typed field would break session listing and retention GC in any older binary on the
same broker. The staged rollout below is what keeps an older binary from mistaking a cohort session
for an empty legacy one.

`NatsSessionLog` resolves the location itself, so its call sites don't change:

- It reads `sessions/<key>/meta` from the KV leader on first use and caches the location per
  process.
- Before it reports a cohort log as empty, or writes entry 1, it reads the metadata again. A
  session that was deleted and created again on a later date has a new location, and a stale cached
  one must not be written to.
- No metadata record, or a record without the extension: use the legacy stream, exactly as today.

### Appending

To append after entry `n`, publish to `<prefix>.<n+1>` with:

- `Nats-Expected-Last-Subject-Sequence`: the stream sequence of entry `n`, or 0 when the log is
  empty.
- `Nats-Expected-Last-Subject-Sequence-Subject`: `<prefix>.*`.
- `Nats-Msg-Id`: `<storage key>:<incarnation>:<the caller's id>`. The incarnation is a random token
  minted with the log location and stored beside it.

The server accepts the publish only if the newest message under `<prefix>.*` is still entry `n`.
That is the same guarantee today's stream-wide `Nats-Expected-Last-Sequence` gives, scoped to one
session: it rejects an append when another writer got there first, and when the log was purged.
A rejection maps to the existing `FencedAppend::Conflict`, with the entries after `n`.

Details:

- The writer needs the stream sequence of entry `n`. It has it from the tail read or the previous
  publish ack; otherwise one tail read fetches it. If the tail turns out to be past `n`, that is a
  conflict. If it is before `n`, that is a conflict with no entries, as today.
- Appends with no expected tail read the tail, publish against it, and retry on conflict. They can
  no longer be blind publishes, because the entry number has to be chosen.
- When the server answers a publish as a duplicate, its ack carries the original message's stream
  sequence. Read that message and take the entry number from its subject.
- Prefixing every `Nats-Msg-Id` with the storage key, in `NatsSessionLog`, fixes all the ids that
  are only unique within a session.
- A session deleted and created again on the same UTC day gets the same stream and prefix, and the
  stream's 120 s duplicate window outlives the deletion. The incarnation token keeps a deterministic
  id such as `prompt-stop:{seq}` from being answered as a duplicate of the deleted session's
  message. The prefix itself is reused: it is empty after the purge.
- `backend.rs` keeps its per-session append queue and retry bound. The expected tail it seeds from
  `NatsEventSink` must be the session's tail, not the stream's `last_sequence`.

### Reading

| Read | How |
| --- | --- |
| Tail | `STREAM.MSG.GET` with `last_by_subj: <prefix>.*`; the entry number is the last subject token |
| Entry `n` | `STREAM.MSG.GET` with `last_by_subj: <prefix>.<n>` |
| All entries, or entries after `n` | Find the stream sequence to start from (1, or entry `n+1`'s), then walk with `next_by_subj: <prefix>.*` |
| Follow (`session_watcher.rs`) | Ordered consumer with `filter_subject: <prefix>.*`, starting after the cursor entry's stream sequence |
| Advisory `after_seq` (`nats_event_sink.rs`) | The session's tail entry number |

All of these are leader reads, as today. Every read takes the entry number from the subject and
never returns a message whose subject is outside `<prefix>.`.

The legacy layout keeps today's code: stream sequence is the entry number.

### Creating and deleting

- **Stream creation.** A creation-capable handle gets or creates the stream named in the metadata.
  The config is derived from the name, so any process can recreate a missing stream.
- **Empty log.** A cohort session with metadata and no entries is a valid state (a reserved session
  that hasn't had its first prompt). The explicit empty-stream bootstraps in
  `nats_session.rs::open_explicit_transcript`, `tool_reservation_client.rs`, `operator_tools/cli.rs`
  and `harnx-a2a-server/src/runner/admission.rs` reduce to ensuring the stream exists.
- **Creation claim.** The claim probe (`nats_session/metadata.rs`) checks for entries under the
  prefix the new session would get. Entries with no metadata still mean `Orphaned`.
- **Deleting a session.** The cascade keeps its order with two changes:
  1. First, mark the metadata's log location as closed with a compare-and-swap, and carry the new
     revision forward as the one the final purge is conditioned on. A closed location refuses
     appends, including first appends, and reads report the transcript as deleted. This replaces
     "delete the stream first so nothing can append", and it keeps fixed admission failing closed
     between the purge and the final metadata purge.
  2. Where the cascade deleted the stream, purge `<prefix>.*` instead. Never pass a `seq` with the
     filter: `docs/a2a-operations.md` records NATS 2.11.6 treating a filtered purge at `seq=1` as a
     full purge.
- **Deleting a stream.** The hourly GC deletes a `SESSIONS_` stream when its date is at least two
  days old, it holds no messages, and no metadata record references it. New locations are only
  ever minted for the current date, so no writer can target such a stream.

### GC, stats and CLI

- **Orphans.** In a cohort stream an orphan is a prefix with entries whose storage key has no
  metadata, or whose metadata names a different prefix. The hourly sweep and
  `harnx list orphan-streams` list prefixes per stream with a `STREAM.INFO` subjects filter and
  apply the existing guards (leases, unresolved A2A tasks, retention age from the tail entry's
  timestamp). The legacy `SESSION_` sweep stays until legacy streams are gone.
- **Stats.** NATS reports message counts per subject but not bytes. Per session, report the stream
  name, the entry count (the tail's number), and the last write (the tail's timestamp). Report bytes
  per stream. A single-session detail view may sum bytes by walking the log. The manual cleanup
  preview reports entries, not bytes, for cohort sessions.
- **Report shapes.** `SessionStreamSummary`, `SessionStreamTotals` and the orphan report need
  fields for the cohort layout. Their legacy fields stay while legacy streams exist.

### Rollout

Four releases, each deployed everywhere before the next:

1. **Understands both, creates legacy.** All the code in this design, with a creation switch that
   is off. Every binary can read, append to, delete, sweep and report cohort sessions, but none
   creates one outside tests. Because nothing creates cohort sessions yet, this release can be
   built and merged as several pull requests, one at a time.
2. **Creates cohort.** The switch turns on. New sessions use cohort streams; existing ones stay on
   `SESSION_<hash>` and expire through the retention GC. Rolling back to release 1 is safe, since
   it handles the cohort sessions that already exist.
3. **Stops reading legacy, sweeps it.** At least one retention window (14 days in staging) after
   release 2. Legacy log reading and writing is removed. A sweeper deletes the remaining
   `SESSION_` streams and their sessions' other state.
4. **No legacy knowledge.** The sweeper and the rest of the legacy code are removed.

Retention counts from a session's last activity, so a session that is still being used when
release 3 arrives is still on its legacy stream and release 3 deletes it. Release 3 should print
how many such sessions exist before it deletes them. Copying them into cohort streams instead is
possible (legacy sequences are already dense) but is not planned.

A binary older than release 1 sees a cohort session as empty and would write a legacy copy of its
log if it prompted it. Don't run one against a broker after release 2.

Other rollout work:

- The staging manifest comments about per-stream memory and catch-up, and the NATS permission
  sample (`sessions.*.log`), need updating. The first is in the k8s-manifests repo.
- The change needs a changeset and updates to `docs/nats/{storage,retention,failover,recovery,latency}.md`,
  `docs/development/{sessions,identity-and-storage}.md`, `docs/a2a-operations.md`,
  `docs/cli/storage.md`, `crates/harnx-worker/README.md` and `crates/harnx-serve/docs/identity.md`.

## Code that changes

Beyond `nats_session_log.rs` and `nats_session_log/window.rs`:

| File | What it assumes today |
| --- | --- |
| `nats_session_metadata/model.rs`, `initializer.rs` | No log location on the record |
| `nats_event_sink.rs` (`create`, `LiveSeq`) | Stream `last_sequence` is the session tail |
| `nats_worker/session_watcher.rs` | The consumer is on the session's own stream |
| `nats_session/metadata.rs` | A stream existing means a transcript exists |
| `nats_admin.rs` (`delete_session_stream`, `delete_session_state`) | Deleting the stream deletes the log and fences writers |
| `session_stream_orphans.rs`, `session_stream_gc.rs`, `harnx/src/orphan_streams_cmd.rs` | One `SESSION_` stream per session; stream age is session age |
| `session_stats/{snapshot,aggregate,detail,report}.rs`, `harnx/src/session_stats_render.rs` | Stream bytes, messages and sequence range are the session's |
| `manual_session_cleanup/candidate.rs`, `report.rs` | Stream bytes are the session's size |
| `nats_session_log.rs::load_events_latest_required_async` and its fixed-admission callers | An empty stream with an advanced sequence means the log was removed |
| `config/remote_session_ops.rs::is_stream_advanced_error` | Classifies conflicts by error text; should use the typed `is_sequence_conflict` |

Eight test files create `SESSION_` streams directly (13 calls), and about 33 reference the stream
or subject helpers.

## Unverified

None of this has been tested. A spike script exists at
`/tmp/claude-1000/s/437083021375/scratchpad/spike/spike.sh` (written for an earlier subject layout;
not run). The first implementation step settles these as throwaway tests on the repo's NATS test
harness, against NATS 2.11.6 and 2.15. A local synthetic run is enough to decide; staging confirms
after rollout.

1. `Nats-Expected-Last-Subject-Sequence-Subject` with a wildcard: that it checks the newest message
   under the filter, accepts 0 for an empty filter, rejects after a purge, which error code it
   returns (10071 or 10164) and how async-nats 0.53 maps it.
   - Works on both versions: proceed.
   - Works on 2.15 only: raise the minimum NATS version for local use and CI, and say so in the
     changeset.
   - Doesn't work as described on 2.15: use the fallback layout (one subject per session, entry
     number in a header).
2. Whether the server checks `Nats-Msg-Id` duplicates before the expected-sequence headers. The
   lost-ack retry relies on the same order it relies on today. If the order differs for the
   per-subject check, handle a conflict on retry by looking for the caller's own entry, as
   `prompt_append.rs` already does.
3. Memory and restart time on a three-node 2.15 cluster holding 500 R3 streams, 15,000 sessions and
   2.5 million entries. Small payloads are fine; the question is the subject count.
   - Pass: under 2 GiB resident per server once settled (today's servers hold 5.2–7.5 GiB), and one
     restarted server healthy again within 60 seconds.
   - Fail: use the fallback layout.
   The invocation journal already keeps a subject per tool call in one stream, which suggests the
   subject count is tolerable, but it hasn't been measured.
4. How NATS handles a damaged block in one replica of a shared stream, and how quickly a filtered
   purge returns disk space. These inform the operations docs. If a damaged block makes the whole
   stream unreadable with two healthy replicas left, stop and bring it back for a decision.

## Amendment (2026-12-07): a prefix per incarnation

Decided while planning deletion, before any cohort session existed outside tests. It replaces the
rows and sentences named below; the rest of the design stands.

**Layout.** The incarnation token becomes the last token of the prefix:

| Thing | Value |
| --- | --- |
| Stream subjects | `slog.<yyyymmdd>.<label>.*.*.*` |
| Entry subject | `slog.<yyyymmdd>.<label>.<storage key>.<incarnation>.<n>`, `n` counting from 1 |

The stream name, its config, the fence (`<prefix>.*`), the entry number (the last subject token)
and the message id (`<storage key>:<incarnation>:<the caller's id>`) are unchanged. The metadata's
log location stores the prefix up to and including the incarnation, and a stored location whose
prefix does not end in its own incarnation is refused.

**Why.** With a prefix shared by every incarnation of a session created on one day, a process that
still held the old incarnation's cursor, cached location or half-finished first append could act
on the new incarnation's log after a deletion and re-creation:

- A writer that read the record just before the deletion publishes entry 1, fenced only on "the
  prefix is empty", after the purge. The entry either blocks the session's re-creation for the day
  or becomes the new log's first entry, and nothing detects it afterwards.
- A follower that reopens from an entry number resumes inside the new log once it is long enough.
- History pages, tail numbers and reads served through a stale cached location answer from the
  new log.

Defending each path (re-checking the record after the first publish, per-entry incarnation checks
in every reader, an identity carried with every cursor) was considered and rejected: the defences
interact, and two reviewers had already found one such interaction. A tombstone at `<prefix>.0`
was also considered; every reader would have to learn that entry 0 means empty. With the
incarnation in the prefix those states cannot be represented: a stale first append, an open
follower and a read through a cached location act on the dead incarnation's prefix and nowhere
else.

One path still crosses over, as it did before and as it does for a legacy session: a stale
writer that expected entries finds its purged prefix empty, reads the record again and is
re-pointed to the location it names. Its append is stored there when the new log's tail has the
number it expected. Only the lease keeps a dead incarnation's worker from writing.

**Cost.** 33 bytes per subject, about 80 MB of subject index across the cluster at 2.5 million
entries. A stale first append can still land in a dead prefix and be reported as stored; it is
garbage there, for the orphan sweep to remove.

**Sentences this replaces.**

- "Appending", the bullet beginning "A session deleted and created again on the same UTC day gets
  the same stream and prefix": it gets the same stream and a new prefix. The incarnation in the
  message id still keeps a deterministic id from being answered as a duplicate of the deleted
  session's message inside the 120 s window.
- "Creating and deleting", **Creation claim**: the claim no longer checks for entries under the
  prefix the new session would get, because that prefix is new by construction. It refuses a
  cohort session only while the key's own `SESSION_<hash>` stream exists. Entries left under a
  dead incarnation's prefix are orphans, and do not block the session's re-creation.
- "GC, stats and CLI", **Orphans**: unchanged in wording, and now the normal fate of a dead
  incarnation's stray entries: a prefix whose metadata names a different prefix.

A location may still be replaced only after its old prefix is purged: a process whose cached
location names an unpurged dead incarnation keeps reading and appending there, while a process
that reads the record fresh goes to the new one. The amendment keeps the two apart while the dead
prefix holds entries; deletion guarantees the purge that ends the split.

## Amendment (2026-12-07): deleting a cohort session

Decided while building deletion, with creation still off outside tests. It adds to "Creating and
deleting", **Deleting a session**, and to "GC, stats and CLI"; the rest of the design stands.

1. **The close is retried only while the record names the same location.** The cascade reads the
   record from the leader, takes the A2A fence, then closes the location with a compare-and-swap
   on the revision it read; never before the fence, because a deletion the fence refuses must
   leave the session usable. On a revision conflict it reads the record again and retries while
   the record still names the same stream, prefix and incarnation, at most 3 conflicts, then fails
   the deletion with the record in place (open). A record that names another location, or none,
   belongs to a session deleted or created again meanwhile: the cascade leaves it alone, still
   purges the prefix it first read, and the final purge reports `RevisionChanged`. After a
   successful close the final purge is conditioned on the close's revision, so a record changed
   after the close survives, closed, and a second run finishes the deletion. Never retrying was
   rejected: an open record over a purged prefix reads as an empty live session, which fixed
   admission would admit a first message into.
2. **A location that cannot be read does not block deletion.** The cascade logs a warning, skips
   the close and the prefix purge, and deletes the rest, the record included. Entries under that
   prefix stay for the orphan sweep.
3. **"This session was cohort" is remembered per process,** in the location cache. Once the record
   is purged a fresh read answers legacy. An absent answer that replaces a cohort location keeps a
   bit saying the session was cohort; a later record of either layout clears it. While it is set,
   or while the cache names a cohort location, a creating handle opens the session's own stream
   and never creates it. A process that never saw the record (a restart, an eviction from the
   4096-entry cache) still takes the key for legacy and can create an empty `SESSION_<hash>`
   stream; the existing orphan-stream sweep removes it. A broker tombstone was rejected for now:
   it needs its own retention, and the creation switch can instead refuse to create a log for a
   key with no record.
4. **The watcher ends when its log does.** A follower reports the log it is on, and the watcher
   reopens only on that log. A reopen that finds the session deleted, or created again in another
   incarnation or layout, ends the watcher instead of retrying or resuming inside the new log. The
   turn still ends through lease loss. A legacy session's watcher is unchanged.
5. **Removing empty cohort streams moves to the pull request with the orphan-prefix sweep,** stats
   and the CLI. It shares their enumeration of cohort streams and records, and without the sweep
   one stray entry would keep a stream forever. Until then a cohort stream stays after its last
   session is deleted.
6. **Small ones.** `SessionDeleteResult::stream_deleted` keeps its name and is also true when the
   prefix purge removed at least one entry; the CLI's `stream_deleted=` line is unchanged. The
   cascade always tries to delete the session's own `SESSION_<hash>` stream, cohort or not, so it
   also removes one a process without the record created. The append path's and the observer's
   check for a tail entry of another incarnation stay. The event sink's stamp keeps a deleted
   incarnation's higher number when the parent session is created again.

**Where the code differs from the plan.**

- The location cache answers two states, not one bit (`known_cohort` returns `Deleted` or
  `Located`). `Deleted` is the absent answer that followed a cohort one, and fails as a deleted
  transcript. `Located` is a cached cohort location while the caller holds a legacy answer: it
  raced the session being created again as cohort, and fails with a plain, retryable error so an
  append's layout retry reads the record again. The plan only had the first; the second closes a
  race where a stale legacy answer could still create `SESSION_<hash>`.
- A reopen whose previous log was cohort reads the record fresh rather than trusting the cache,
  which may have lost the session and would answer legacy, turning a deletion into an endless
  stream-not-found retry. It costs one record read per failed reopen.
- The watcher of a deleted cohort session does not end at the deletion. The purge leaves the
  shared stream and the watcher's consumer alive; it delivers nothing more and the watcher ends
  only at its next reopen, which needs the follower to error for another reason. A deleted legacy
  stream still answers stream-not-found and its watcher keeps retrying.
- A deletion that fails at the close (after the fence) has already purged the A2A context; the
  scoped A2A lease is released when the dropped fence's release runs, or else expires, as for a
  failure at any later step.
- The close does not stop every writer. An append from a cached open location reads the record only
  when the prefix is empty where it expected entries, so it keeps appending until the prefix purge,
  and its next append fails as deleted. Entry 1 of a session with no entries, appended by a writer
  that read the record before the close, can land after the purge, and appends from a cached open
  location then follow it. That is the stale first append the per-incarnation amendment already
  accepts; nothing removes it until the orphan-prefix sweep exists.
- Not every read fails on a closed location. Entry-loading reads (`load_events*`, windows, single
  entries) through an open-only handle answer an empty log, as for a missing legacy stream. Tail
  reads, `follow_after`, required reads, `ensure_log_async` and every read through a creating
  handle fail as deleted.
- Once this process has seen the deletion, tail reads and a follower opened without `same_as`
  keep answering "deleted" rather than stream-not-found, so a watcher whose first open comes after
  the deletion ends. A cohort read that loses to a newer absent answer still marks the session as
  having been cohort.
- A location stored as a JSON array is unreadable for every reader and for the deletion. `mint`
  never writes one.

**Refinements of decision 1 (2026-12-07, after the whole-branch and independent reviews).**

- The manual expired-session cleanup (`begin_guarded`) does not retry the close. It chose the
  session by the revision it listed, and a record written since may be a session that became
  active again; closing it at the newer revision would delete an active session. Its first
  conflict fails the cascade entry, after the A2A fence and before anything else, and the pass
  charges an attempt and picks the session up again later. `harnx delete session` and the GC
  passes keep the retry.
- A deletion whose close finds a live record naming another location, none, or one that can't
  be read is superseded: the session was deleted and created again, and the deletion that let it
  be created again already removed the old incarnation's state. The superseded cascade purges
  only the prefix it first read, releases the A2A fence without finishing it, skips the
  session's own stream, the lease, journal, metadata keys, checkpoints, plans, media and A2A rows
  (all keyed by session ID, so the new session's now), and reports `RevisionChanged`, with
  `stream_deleted` true only if the purge removed entries. A record found gone is not
  superseded: the cascade goes on, as every step is safe to repeat. The guarded path never
  reaches this branch, as it fails on the first conflict.

## Amendment (2026-12-09): the cohort stream sweep

Decided while building the orphan-prefix sweep and removing empty cohort streams, with creation
still off outside tests. It adds to "GC, stats and CLI"; the rest of the design stands. The
maintained rules are in `docs/nats/retention.md`, "Cohort Stream Sweep".

1. **Two pull requests, not one.** The sweep, stream removal and the CLI come first; stats, the
   manual cleanup preview and the permission sample follow.
2. **Prefixes are listed by their entry 1,** one subject per session instead of one per entry,
   through `harnx_nats_common::leader_reads::subjects`, so a lagging replica's list is never taken
   as the answer. It relies on a prefix with entries always holding entry 1.
3. **A superseded prefix is purged without the lease and A2A guards,** which describe the live
   session. It still waits out the retention window.
4. **A key with no record gets the whole session cascade,** as a legacy orphan stream does, and
   only when every log found for the key, its own `SESSION_` stream and every prefix the pass
   listed, is idle. The cascade runs first and the prefixes are purged after it.
5. **A closed location that a live record names is not an orphan.** The session's own deletion
   finishes it.
6. **Prefix purges and stream deletes each have their own batch limit,** equal to the legacy
   pass's. A key's prefixes are purged together, even past the limit.
7. **A cohort stream is deleted when its date is at least two days before the pass's UTC date,** no
   live record names it, open or closed, and a fresh `STREAM.INFO` shows no messages. A location is
   minted when its record is created, so every record that will name such a stream is more than a
   day old by then. Removal runs after the same pass's purges, so a stream the pass emptied goes at
   once.
8. **`list orphan-streams` and `delete orphan-streams` make the same requests and print the same
   output on a cluster without `SESSIONS_` streams.** The one changeset is for the `SESSION_`
   sweep, which now refuses a stream info that names no leader.

**Where the code differs from the plan.**

- `harnx delete orphan-streams` calls a new `cleanup_orphan_sessions`, which runs the legacy
  `SESSION_` pass and then the cohort pass. `cleanup_orphan_session_streams` is unchanged.
- For a key with no record, the guards run in the order: recency of the key's other logs, lease
  and A2A, then the record, read from the leader a second time immediately before the cascade. The
  session is kept if a record has appeared. The gap left is between that read and the cascade's
  own.
- A `SESSIONS_` stream whose name or subjects are not a cohort's is counted as unmapped, logged and
  skipped, and so is one whose limits could remove single entries, since the entry-1 listing is
  only sound while entries leave a prefix together. A stream whose prefix listing fails counts an
  error, is neither swept nor removed, and makes the pass defer every no-record cascade, because
  the key's other logs can't be shown idle. Subjects that do not parse are counted as unmapped and
  never purged.
- A stream info that names no leader never decides a delete, in the cohort pass or the `SESSION_`
  sweep: during an election any replica answers `STREAM.INFO` from its own store.
- Stream removal reads all session records once per pass. A failed record listing, or a record
  whose location can't be read, counts one error and stops stream removal for that pass. Streams
  left over by the batch limit are not counted.
- One stream listing per pass feeds both sweeps, so a cluster with no `SESSIONS_` stream makes the
  requests it made before. The cohort pass cannot fail once the `SESSION_` pass has run: each of
  its failures is a counter in the report.
- `list orphan-streams` marks each zero-message cohort stream `empty`, `empty, eligible for
  removal` or `empty, kept: a session record names it`. `delete orphan-streams` prints a cohort
  line, with `streams_deleted=`, only when the cluster has a `SESSIONS_` stream.

## Amendment (2026-12-09): stats, the cleanup preview and review fixes to the sweep

The second pull request for "GC, stats and CLI", with creation still off outside tests. It adds to
that section's **Stats** and **Report shapes** rules; the rest of the design stands.

1. **Aggregate stats never spend a request per session or per cohort stream.** The cluster and
   agent views of `harnx info sessions` get cohort numbers from the stream listing and the record
   snapshot they already read: cohort stream count, bytes and messages, and how many records name
   a cohort location. They do not list prefixes, so they do not count orphan prefixes; that is
   `harnx list orphan-streams`.
2. **A cohort stream is attributed to an agent by its label.** The agent view lists the agent's
   cohort streams, one line per stream, with how many of the agent's records name each. Two agent
   names with the same label share streams, and each one's totals include them.
3. **A cohort session has no size of its own in the aggregate views.** NATS does not report bytes
   per subject, and an entry count needs one read per session. Cohort sessions are left out of the
   agent view's largest-sessions list, and are not counted as metadata-only.
4. **The session view reports the log's entry count and last write** from the tail entry, and the
   size of the shared stream, labelled as shared. It does not walk the log to sum bytes.
5. **The manual cleanup reports entries, not bytes, for a cohort session:** the tail's number,
   read before the cascade.
6. **Legacy fields keep their names and meaning.** Cohort numbers are new fields. Text output for
   a cluster with no `SESSIONS_` stream and no cohort record is unchanged. The cluster view's agents
   heading names cohort streams only when an agent has some.
7. **The permission sample allows `slog.>`** for the roles that append to session logs.

Fixes to the sweep, found in review of the previous pull request and of this one:

8. **The orphan cascade refuses a key that has a record.** Both orphan sweeps start the cascade
   through an entry that reads the record from the leader itself and stops, changing nothing, when
   it finds a live one. This replaces the sweep's own second record read. It changes the
   `SESSION_` sweep too, so it has a changeset.
9. **A subject listing that changed while it was paged is listed again,** up to three times, then
   fails. Each page after the first starts one subject before the offset and must begin at the
   last subject already listed, so a shift in either direction is seen, as is a page total that
   changes. A failed listing already keeps the stream out of the sweep and defers no-record
   cascades.
10. **A cohort stream must also keep the retention policy, rollup and per-message TTL settings it
    is created with** to be swept. One that has a cohort's name and subjects but other settings
    marks the pass's listing incomplete, since its prefixes are not listed.
11. **A stream that holds messages but lists no session log is reported** by
    `list orphan-streams` and counted as unmapped by the sweep, once a fresh, leader-answered
    stream info confirms it still holds messages. It marks the pass's listing incomplete, as a
    stream with changed settings does: its entries are not listed. Subjects under a listed prefix
    are not checked one by one: that is one subject per entry.
12. **Prefixes kept because the listing was incomplete are counted apart from prefixes left by the
    batch limit,** and `delete orphan-streams` prints a note for each cause.
13. **Anything in a `SESSIONS_` stream that could be a session log the pass did not list marks
    the listing incomplete.** Besides 10 and 11, that is a stream that is not a cohort's by name
    or subjects but has a subject reaching the session logs' (first token `slog`, `*` or `>`),
    and a first-entry subject whose storage key or incarnation is not shaped like a minted one. A
    `SESSIONS_` stream whose subjects are all elsewhere keeps nothing back.
14. **The session view reports no cohort log when the record's location can't be read,** and logs
    it, as the cluster and agent views count no cohort stream for such a session.

## Amendment (2026-12-10): observer-backed writers and the `/events` ticker

Fixes for issues #3359 and #3360, with creation still off outside tests. Approved by Dobes after a
review of the design by a second agent, whose findings are folded in.

**Why.** An observer cut pins one incarnation of a session and one log generation. The writers
that decide from a cut validated it and then appended through `NatsSessionLog`, which asks the
record where the log is now. A session deleted and created again between the two requests got
the old owner's row when its entry count matched. And an idle `/events` client captured a cut
every five seconds, which for a cohort session reads the whole newest entry.

**Approaches for the writers.**

- *Refuse `Appended::Moved`* (the issue's suggestion). Not enough: the append's first lookup can
  itself name the new location, in a process whose location cache is cold (the lookup answers
  legacy, finds no stream, reads the record fresh) or already names the new location. Neither
  produces `Moved`.
- *Check the incarnation after the publish.* Too late: the row is in the other session.
- *Append at the location the cut pinned* (chosen). The subject is built from the pinned prefix,
  so nothing can land in a session created again.

**Decisions.**

1. **`ObserverCut::try_append` appends to the log the cut pinned and nowhere else.** It takes the
   writer's `NatsSessionLog` (which decides whether a missing stream may be created), an explicit
   expected tail (`None` appends unfenced) and the message ID, and answers the entry number, a
   tail conflict, or `ObserverIdentityLost::StreamChanged`.
2. **Cohort pin:** append at the pinned stream, prefix and incarnation. Any answer that the
   session's log is now elsewhere is `StreamChanged`.
3. **Legacy pin:** a cut that pinned a stream appends only while that stream exists with the
   creation time the cut pinned, and never creates a missing one. A cut that pinned no stream yet
   first checks the record through its own observer, which refuses a missing record, another
   incarnation and a cohort location, and then appends to the session's own stream, creating it
   when the handle may. Preparing the stream is retried for as long as the unpinned append
   retried it, and an identity loss ends the retry at once.
4. **Every append an observer-backed writer makes goes through the cut:** the prompt append, both
   interrupt paths, the compaction request, the surface action when it has a cut, and admission
   recovery's compaction request, which was unfenced. A surface action from the TUI or CLI has no
   cut and appends as before.
5. **`try_append` checks the cut's identity again after it stores an entry.** An identity loss is
   reported as a refusal, so no writer announces or acts on an entry that landed in a log that
   stopped being the session's. Any other failure of that check is logged and the entry stands,
   so a broker blip cannot leave a stored cancel unannounced. Writers make no check of their own
   after the append. (First approved as a check in the two interrupt writers only; three reviews
   of the built branch found per-writer checks both incomplete and able to lose an announce.)
6. **The `/events` ticker refreshes identity only** (`SessionObserver::refresh_identity`), which
   reads the record and, for a legacy session, one stream info. It still adopts a stream that
   appears later and still rejects a stream created again, a closed or moved location and a
   changed session.

**Not closed.** A legacy session deleted, or deleted and created again as legacy, between the
append's checks and its publish still receives the entry, since legacy has no incarnation to pin;
a cut that saw no stream can then create one for a session deleted in that instant. The check
after the append reports a refusal in each case. An entry can still land under the old,
purged cohort prefix in two narrow timings, where the orphan sweep removes it. Writers that are
not observer-backed keep following a session created again, which is tested behaviour for them.
Admission writes to the metadata bucket are keyed by storage key only (not verified).

## Amendment (2026-12-10): the creation switch and what must come before it

Written after reading the code for each item in "Before release 2 turns creation on" below. That
list was collected as review findings; this section says what is built for each, and what is
accepted instead.

### No switch: the release decides

Dobes decided on 2026-12-10 that there is no configuration key. A binary creates the layout its
release creates. Changing an environment variable and deploying a new version cost him about the
same, so a key would add a second thing to roll out and nothing else. This replaces "a creation
switch that is off" in Rollout, and "the form of the creation switch" in Left to the builder.

1. **Hardening**, the last pull request of release 1. Four changes to the log layer that every
   process needs before any cohort session exists. Release 1 is then complete: it reads, appends
   to, deletes, sweeps and reports both layouts, creates legacy, and keeps working beside release 2
   processes until it is restarted.
2. **Release 2**, one pull request, merged only after release 1 runs everywhere: new sessions are
   cohort. It holds the creator's own checks below, the permission sample and the operator notes.
   Rolling back is deploying release 1 again.

### Hardening

**A deleted session gets no stream of its own.** `resolve` answers legacy both for a record without
the extension and for no record, so a process that never saw a deleted cohort session's record
creates a `SESSION_<hash>` for it. The read already tells the two apart: a purged record leaves a
marker in the bucket for an hour (permanently where the bucket has no per-message TTLs), and
`Observation::message` is `Some` for it. `ensure_stream`, the one function that creates a session's
own stream, reads the record fresh when the stream is missing and refuses when the newest message at
the record's key is a deletion marker, with the error a known-deleted cohort session already gets.

- A session created again writes a new record over the marker, and its stream is created as before.
- Legacy sessions gain the same protection: a write to a session deleted in the last hour no longer
  leaves a stray stream for the orphan sweep.
- Rejected: refusing whenever there is no record. `location.rs` promises that a legacy log works
  without the metadata bucket, and tests of the log alone rely on it.
- Not covered: a process that first touches the session more than an hour after its deletion,
  without reading its record. The worker's activation check reads the record, and every frontend
  opens a session through its record, so nothing known does this.
- `prepare_first_stream` (the observer append's first-stream path) keeps its own record check and
  now also gets this one before the create.
- Cost, measured in review: creating a legacy stream is now three lookups and two record reads
  (the lookup, the record read, then `get_or_create_stream`'s own lookup and create). Kept: the
  lookup before the create avoids a configuration-mismatch error on a stream another process just
  made, and a stream is created once per legacy session.
- After the read, the creating path asks the process's cache once more. It makes no request, and
  it catches a newer cohort record another task cached during the read, and a read that finds
  nothing for a session the cache knew as cohort.

**The location cache is keyed by server.** It is keyed by storage key alone, and one process can
hold connections to several clusters (the TUI, `harnx serve`). A key known as a deleted cohort
session on one cluster then refuses to create a legitimate legacy stream on another. The key becomes
the id of the server the connection is on plus the storage key, read from `server_info()`. A
connection that has no server id yet neither reads nor writes the cache.

- Rejected: the cluster name. Two deployments made from the same chart have the same name, and a
  lone server has none.
- Rejected, after it was built: the server id and the connection's client id. `harnx serve` and
  the TUI open a connection per request, so a key per connection never answers there and fills the
  cache with entries for closed connections.
- Cost: on a cluster of N servers a session's answer is learned once per server, and a server
  restart starts its sessions cold. Each is one more record read.
- Not separated: two accounts, JetStream domains or API prefixes on one server share a server id.
  harnx uses one of each per server.
- For release 2 to revisit: the cache holds 4096 entries first-in-first-out, now shared across N
  servers, and an evicted cohort session costs three more requests per operation.

**The first entry waits for the stream to be known everywhere.** Right after a cohort stream is
created, a publish through a server that has not learned of it is answered "no responders", which
async-nats reports as stream-not-found and the append does not retry. Several first sessions of a
cohort starting together (a parent fanning out sub-agents at the start of a UTC day) reach this.
Entry 1's publish follows a lookup or creation of the stream by the same handle, so for entry 1
stream-not-found is retried for the recovery window like the other transient errors.

**Cohort streams deny single-message deletion.** `cohort_stream_config` sets `deny_delete`, and
`mapped_stream` compares it with the other settings that can remove one entry on its own. Nothing in
harnx deletes single messages from these streams; deletion is a filtered purge. No production stream
exists yet, so no stream is created without the setting.

- The setting is one-way: nats-server 2.15.3 lets an update turn it on for an existing stream and
  refuses to turn it off. A stream made by an older build is reported as not ours until an operator
  turns it on (`nats stream edit`).
- So release 2's precondition is that every process, long-lived TUIs included, runs release 1: a
  release 1 process creates the cohort stream when it writes the first entry of a session a
  release 2 process created, and an older build would create it without the setting.

### Release 2: new sessions are cohort

**Form.** `SessionInitializer::for_agent`, which every initializer is built through, starts with the
cohort layout instead of the legacy one. `with_log_layout` stays for the tests that still need a
legacy session until release 3. An agent name that can't form a stream name is refused where the
record is created, since `for_agent` can't fail.

**Creation paths.** Three functions write a first record. `create_or_read_metadata` already refuses
a cohort claim while the key's own stream exists. `reserve_short_session_id` and the invocation
reservation do not look; for a cohort session they treat a candidate ID whose own stream exists as
taken and move to the next one.

**An older server.** The cohort append's fence needs nats-server 2.15. When the connected server is
older, the three functions create a legacy session and log a warning once. Rejected: failing the
creation, which would break every session on an old broker when release 2 changes the default.

**A legacy creator and a cohort creator racing for one new ID.** The record is created with a
create-only write, the loser adopts the winner's record, and every path that creates a stream reads
the record first. A test proves it: two creators of different layouts, one ID, exactly one record,
both logs in its layout, no `SESSION_<hash>` when the cohort creator wins.

**Several creators of one new stream.** Found while testing the hardening change: when several
handles create the same new cohort stream through different servers of a cluster, one to four of
the create requests get no answer and time out after 10 s; the next attempt succeeds. The create
step's window is 15 s, so two unanswered attempts in a row fail the append. Release 2 finds out why
the server doesn't answer and makes the first sessions of a day not wait 10 s: a shorter timeout on
the create with a lookup between attempts is the likely form. A release 1 process that has not
restarted keeps the stall, since it creates the stream when it writes a new session's first entry.
Accepted for the rollout window: it delays, and fails only on two unanswered attempts in a row.

Found 2026-12-11, with a spike on a three-server 2.15.3 cluster and the server's source: the
unanswered request is the lookup (`STREAM.INFO`) that `get_or_create_stream` makes first, not the
create. Once the meta leader has accepted a create, only the stream's leader or its preferred
replica answers a lookup, and until that replica has applied the assignment neither exists, so a
lookup arriving in those few milliseconds gets no answer. `STREAM.CREATE` was answered every time,
including an equal create racing the first one. So the fix keeps the lookup first and gives each
attempt a 2-second request timeout inside the unchanged 15-second window; the retry's lookup is
answered.

- Rejected: sending the create first. The server re-proposes the assignment to the meta group for
  every equal create, which would make every session start a write to the cluster's meta log.
- The same gap exists for any `STREAM.INFO` racing a stream's creation. The lookup an append makes
  through a handle that only opens logs gets the same short timeout; other lookups keep the
  client's default.

**Choosing the layout.** `for_agent` is the request; the three creation functions resolve it once
there is no existing record, through one function on the metadata store: legacy stays legacy, a
server older than 2.15 turns cohort into legacy with one warning per process (a version that can't
be read counts as too old), and otherwise a name that can't form a stream name is refused.
`SessionMetadata::new` stays infallible and stamps no location for such a name, because the
sub-agent path builds a throwaway record from an unresolved initializer to check extension limits.

**A key whose own stream exists (2026-12-11, changes the hardening PR's refusal).** For an ID the
caller chose, a cohort request for a key whose `SESSION_<hash>` stream exists and has no record
becomes a legacy session, under the legacy rules: an empty stream is adopted, one holding entries
is refused. Release 1 refused the cohort claim outright. That would be a regression once cohort is
the default, because reading a session that has no record yet creates an empty `SESSION_<hash>`
stream, so anyone who looked at a name before creating it could not create it until the hourly
sweep. The invariant is unchanged: no cohort record is written for a key whose own stream exists.
A generated ID (short ID, invocation ID) in that state is skipped instead, since another is free.

**Tests when the default flips (measured 2026-12-11).** 85 of 7,738 affected tests fail and 3 never
finish. None showed a product fault: each opens, deletes or counts requests on `SESSION_<hash>`
itself, keys a fault on its API subjects, or hits the label panic. Tests about what only a
per-session stream has (single-message deletion, a stream created again under an unchanged record)
are pinned to the legacy layout; the rest find the log through the record and run on the default.
Known differences, accepted:

- A cohort read retries "cluster not available" (10008) for 15 seconds where a legacy lookup fails
  at once, so a remote follower's interrupt poll gives up after five failed reads that can each
  take 15 seconds, not five quick ones. The bound still holds, and production races the poll
  against the ordinary follow.
- "Largest sessions" lists only legacy sessions, and the cleanup preview reports entries and 0
  stream bytes for a cohort session (both from the stats PR). After this release the list empties
  as legacy sessions expire.
- Recording an error on a cohort session that has no entries fails when its shared stream does not
  exist yet (a creating read makes a legacy stream, never a cohort one). A worker turn always
  follows a prompt entry, so this is not reachable from a turn.

**The location cache** grows from 4096 to 16384 entries: it is keyed by server and storage key, so
a three-server cluster can hold three entries per session.

**Permissions.** The sample needs no new rights for cohort logs on the backend: nothing there
creates a consumer on a `SESSIONS_` stream. It lacks `$JS.API.STREAM.LIST`, which both sweeps use,
for either layout. The permission test gains the worker's filtered purge, stream deletion, follower
and listing on a `SESSIONS_` stream.

### Accepted, not built

- **A session created while the orphan sweep is deleting its key's old state** can lose its
  activity record, its lease and an A2A context. It needs the same explicit ID created again in the
  seconds the hourly sweep spends on that key's orphan, at least a retention window after the old
  session. Closing it needs a marker the sweep writes and every session creation reads. Not worth a
  request on every creation.
- **A legacy session's stream deleted while its record is still live** (the middle of the legacy
  deletion cascade) can be created again by a writer. Legacy only, and the orphan sweep removes it.
- **A key with no record claimed as cohort while a legacy writer is creating its stream.** The
  writer reads no record, the cohort creator sees no stream and writes its record, and the writer
  then creates `SESSION_<hash>`. No production path writes to a key that has no record. Release 2's
  own-stream check in the creation paths can't close it alone.
- **An entry 1 stored under a purged prefix.** A session deleted while its first entry is being
  retried can get that entry after the purge, as with every other publish retry. The orphan-prefix
  sweep removes it.
- **What a process remembers about a deleted cohort session is per server.** Past the marker's
  hour, a process that failed over to another server, or never read the record there, can create a
  stray stream.
- The smaller items deferred from the sweep and stats reviews (an explicit unreadable-location state
  in the cleanup report, the cleanup probe reading only the tail's number, handing the periodic
  pass's records to the cohort pass, and the others listed in those plans). None is needed for
  creation to be safe.

## Before release 2 turns creation on

Collected 2026-12-10. The amendment above says what is built for each item and which are accepted
instead. Each of these is fixed in a release 1 pull request, before the switch's
default changes; none of them needs the switch on to build or test, since tests create cohort
sessions already.

From this work's own pull requests (details in each plan's "Decisions and learnings"):

- Refuse to create a log for a key with no record, and for a key whose orphan cascade is running:
  a process that never saw a deleted cohort session's record can otherwise create a stray
  `SESSION_<hash>`, and a record created after the cascade's own read loses its key's other state.
  This must cover the observer append's first-stream path too (`prepare_first_stream` in
  `observer/pinned_append.rs`): it reads the record, then makes two more requests before
  `ensure_stream`, so a legacy session deleted in between gets a stray stream holding the one
  entry. That stream blocks creating the ID again until the orphan sweep removes it. Until the
  creator-side refusal exists, read the record as the last request before `ensure_stream`.
  (Raised in review of the observer fixes, #3369.)
- The race between a legacy creator and a cohort creator for one new key.
- A check that the server is nats-server 2.15 or newer.
- The location cache is keyed by storage key only, not by cluster.
- The NATS permission sample: consumer-create rights on `SESSIONS_*` for the watcher, and worker
  delete and purge-by-filter on those streams.
- On a three-replica cluster, the first append through another server right after a cohort stream
  is created can fail with no responders.
- Create cohort streams with single-message deletion denied, and compare the setting in
  `mapped_stream`.

From issues filed against the observer work (#3251): #3359 (observed writers can append into a
session created again) and #3360 (the `/events` ticker reads a cohort log's tail every five
seconds). Both are fixed by the 2026-12-10 amendment above, in one pull request between the stats
pull request and the creation-switch one.

## Decided with Dobes

- A prefix per incarnation (the amendment above), at the cost of 33 bytes per subject.
- Deleting a cohort session as in the second 2026-12-07 amendment, decisions 1 to 6.
- Combine sessions into shared streams, grouped by agent and creation date.
- Idle sessions keep full replication; no R1 for idle streams.
- Agent names map to stream names by forbidding special characters and replacing `/` with `__`,
  not by hashing or escaping.
- A staged rollout over four releases, as above.
- Sessions with no agent name go under `inline`; it doesn't matter much.

## Left to the builder

- The field name and shape for the log location, and how "closed" is represented.
- The location cache (size, eviction) and whether full reads walk or fetch entries by number
  concurrently.
- How to list prefixes in a stream efficiently for the orphan sweep and stats.
- The agent-name length limit.
- The form of the creation switch (config key, environment variable or both) and its name.
- How to split release 1 into pull requests. All of it has to be merged and deployed before the
  switch turns on, including the GC, stats and CLI changes: nothing deletes empty cohort streams or
  sweeps cohort orphans without them.
