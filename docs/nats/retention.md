# Compaction, retention, and cleanup

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Compact sessions, remove stored data, and configure retention.

## Manual Compaction

Manual compaction summarizes older conversation history into a single summary entry while preserving recent turns and active context.

In NATS mode, compaction execution routes to the worker holding the session lease:
1. The client appends a durable `CompactRequest` entry to the session log stream (or submits `session/compact` via JSON-RPC). Frontends check the tail first: if already in flight or recently compacted, skip and report status.
2. The leased worker detects the request, executes the configured `compaction_agent` (or the default summarizer), appends a durable `CompactResult`, and publishes progress advisories.
3. Manual and automatic compaction serialize via the `compressing` flag. If already compacting, the worker skips redundant execution and reports `AlreadyCompacted`.
4. If the transcript has too few uncompacted messages or tokens to warrant summarization, the worker yields `Unchanged` (`Nothing to compact`). This is treated across all interfaces as a neutral success (exit 0 / status message), not an error.

Log layout: `CompactRequest` → `Compress` marker → re-logged kept messages → `CompactResult`. The `Compress` marker is not the tail entry; kept messages (latest prompt plus a round-safe tail, or whole recent turns) follow it so replay can reconstruct the transcript without stored indices. The `CompactResult` receipt is the deterministic final entry for manual compaction.

### Default View After Compaction

All interfaces (web, TUI transcript, CLI dump, ACP `load_session`, `session/get`) render the same
default view: display-safe compaction marker → kept messages → later activity. Archived messages
(`compressed_messages`) are **not** shown inline. The marker summarizes what was archived and links
to the prior compaction; browse-back (D3/D4) loads archived content on demand.

Web and serve render via `harnx_core::transcript_view::default_view`; CLI, ACP and TUI `.dump session`
use `harnx_runtime::replay_default_view_to_sink`. See
[Compaction-aware transcript rendering](../development/rendering.md#compaction-aware-transcript-rendering)
for the shared view contract and fixture path.

### Model Context After Compaction

The model receives the stored `compaction_summary` before the retained suffix—never archived messages resurrected from `compressed_messages`. The summary is a transient runtime note, not a durable log entry. Subsequent compactions include the prior summary in the summarizer transcript, preserving completed work across multiple rounds. The worker's cursor folding deduplicates re-logged suffix entries by stable message ID, preventing completed prompts from being scheduled as fresh input.

For summarizer retention priorities, research, and evaluation guidance, see
[Compaction Prompt Design](../agents/prompts.md#compaction-prompt-design) in the Agent Guide.

### Triggering Manual Compaction

- **CLI**:
  ```bash
  harnx compact session <agent> <session> [--timeout <seconds>]
  ```
  Submits the request, streams progress advisories to stdout, and blocks until finished (default 60s timeout). Exits 0 on success or when there is nothing to compact.
- **TUI**:
  ```
  .compact session
  ```
  Triggers compaction for the active session. The TUI displays progress notifications and updates the transcript once the worker commits the result.
- **Web UI**:
  Select **Compact session** from the session dropdown menu next to the session ID in the header. Shows a spinner while compaction runs, followed by a status message if there was nothing to compact.

## Cleanup

Session logs, leases, canonical metadata, attachment blobs, and plan documents
persist in JetStream until explicitly deleted or collected. Manual deletion
and worker retention GC run the same cascade (where `<owner>` is
`session_key(agent, id)`):
1. Capture the canonical metadata KV revision (`sessions/<owner>/meta`, if present) and acquire the A2A deletion fence if A2A state exists (purging `sessions/<owner>/a2a/context`). If the record names a cohort log location, mark it closed in the record with a revision-conditioned update; the final purge in step 9 is then conditioned on the revision that update wrote. A record that changed since it was read is handled as described after these steps.
2. Delete the transcript (first for `harnx delete session` and retention GC; last for orphan-stream GC so an interrupted orphan cleanup still leaves the stream discoverable): delete the session's own stream `SESSION_<sha256(owner)>` if it exists, then, for a cohort session, purge the entries under its prefix of the shared `SESSIONS_<yyyymmdd>_<label>` stream.
3. Delete the worker lease in `harnx_leases`.
4. Purge invocation journal entries in `harnx_tool_invocations` (leaving a 1-hour deletion tombstone).
5. Purge non-canonical metadata keys (`sessions/<owner>/*` in `harnx_sessions`, including activity, read/unread tracking, tasks, and remaining A2A keys), keeping `sessions/<owner>/meta`.
6. Purge private interaction checkpoints in `harnx_interaction_checkpoints`.
7. Delete media objects (`media/<owner>/` in `harnx_attachments`) and plans (`plan/<owner>/` in `harnx_plans`).
8. Finish A2A cleanup (`a2a.tasks.<owner>.*`, `a2a/first-messages/<hash>`, `a2a.registry.<hash>`, and release the A2A scoped lease).
9. Purge the canonical metadata key `sessions/<owner>/meta` last, conditioned on the revision captured at start, or on the one the close in step 1 wrote (a no-op if no live canonical record existed at start).

```bash
harnx delete session <session_id> --agent <agent> --cluster local
```

Because `sessions/<owner>/meta` is purged last, any failure earlier in the
cascade leaves the canonical record in place with its old owner. Other
prompt-only users cannot claim the ID while partial state remains, and
re-running `harnx delete session` or waiting for the next eligible retention GC
pass finishes cleanup. If the canonical record's revision changed between the
start of deletion and the final purge, the final purge is skipped rather than
removing the newer record: `harnx delete session` prints the error
`Incomplete deletion of remote session '<session>' on cluster '<cluster>' (canonical metadata purge skipped because its revision changed; ...)`
including `metadata_keys_deleted` to stderr and exits `1`, while retention GC increments `skipped_metadata_changed`
instead of `deleted`. Once the canonical record is gone, anyone with `prompt`
scope can reuse the ID.

A cohort session's log shares its stream with other sessions, so deleting the
session never deletes the stream. Two steps stop writers instead. The close in
step 1 stops every append that reads the record: it fails with
`The transcript of session '<owner>' was deleted`. A writer whose cached
location is still the open one keeps appending without reading the record
until the prefix purge in step 2 empties the prefix; its next append then finds
the prefix empty, reads the record again and fails. One race is left: the
first entry of a session that has no entries yet, written by a writer that read
the record before the close, can land after the purge, and later appends from
any writer whose cached location is the open one then land after it. Once the
record is gone, the [cohort stream sweep](#cohort-stream-sweep) purges such
entries when they go idle.

Once the location is closed, reads that load entries through a handle that
only opens logs answer an empty log, as they do for a missing `SESSION_`
stream; every other read, tail query and follower fails as deleted (the full
list is in
[sessions](../development/sessions.md#deleting-a-cohort-session)). A read
through a cached location still returns the entries until the purge removes
them.

A deletion that fails after the close leaves the record in place and closed:
the session stays listed, and re-running the deletion finishes it without
writing the record again. The exception is a failure of the last step, removing
the record, when the broker applied it and only its reply was lost: the session
is then gone and no longer listed. The cohort stream stays after its last
session is deleted, until the sweep finds it old and empty. If the record's
log location can't be read, the deletion logs a warning, skips the close and
the prefix purge, and deletes everything else, the record included; entries
under that prefix stay behind for the sweep. `stream_deleted=true` in `harnx
delete session` output means the session's own stream was deleted or at least
one entry was purged from its cohort prefix.

When the close finds the record changed since it was read, `harnx delete
session` and the retention and orphan-stream GC passes read it again. While it
still names the same log location (a metadata patch), the close is retried, 3
attempts in all, after which the deletion fails with the record in place, open
unless another deletion closed it meanwhile. When the record is gone, removed
by another deletion, the cascade goes on and reports the canonical purge as
skipped. When a live record names another location, none, or one that can't be
read, the session was deleted and created again meanwhile: the deletion purges
only the prefix it first read, skips steps 2 to 8 for the session's own stream,
lease, journal, metadata, checkpoints, media, plans and A2A rows, which now
belong to the new session, and reports the canonical purge as skipped, as for
any changed record. The fence in step 1 runs before the close, so if the new
session already had A2A state by then, its `sessions/<owner>/a2a/context` key
is purged like after any deletion that fails past the fence. A record that an
earlier, interrupted deletion left closed has no close to write, so these
passes read it again after the fence and act on it in the same three ways.

`harnx delete expired-sessions` does not retry. It chose the session by the
record revision it listed, and a record written since may be a session that
became active again, so the session's cleanup fails with `changed while the
cleanup was closing its log`, leaving the record as written and the entries in
place, and a later run picks the session up again. A record that an earlier,
interrupted deletion already closed is read again after the fence, and fails
the same way when it changed. When the fence had already purged the session's
`sessions/<owner>/a2a/context` key, the report marks the failure as possibly
partial.

There is no separate control-plane state to reap: interruption leaves nothing
behind but log entries, which the same deletion removes.

**Upgrade order, rollback, and limitations:**
- On clusters with access rules, upgrade every component that deletes sessions (`harnx` CLI, and `harnx-worker` instances running retention or orphan GC) and let in-flight old cleanup runs finish **before** upgrading `harnx-serve`. Older deleters purge canonical metadata before media and plans, which can leave claimable partial deletions.
- **Rollback:** Roll back `harnx-serve` **before** rolling back the deleters (`harnx` CLI and `harnx-worker`), so older deleters that purge canonical metadata first do not run alongside a server that allows client-chosen ID creation under access rules.
- Deletions run by older versions before canonical-last ordering purge metadata before media and leftovers, so failed runs can leave media or plans behind after the stream and metadata are gone. After upgrading, another user could claim such an ID and reach those leftovers via `/v1/cid/*`, and a later retry could delete the new session. Finish retrying any incomplete deletions with `harnx delete session <session_id> --agent <agent> --cluster <cluster>` before enabling or upgrading to a `harnx-serve` with client-chosen claims.
- Reusing a deleted ID within one hour can cause journaled tool calls to fail against the invocation journal's 1-hour tombstone, and retrying deletion rewrites that tombstone for another hour (without delaying the claim itself). Active SSE streams on another `harnx-serve` process or in-flight workers at deletion time are not fenced by session incarnations.

### Automatic Session Garbage Collection

In multi-node deployments, session garbage collection runs from the
`harnx-worker` daemon rather than the CLI or `harnx-serve`. Every running worker
participates in hourly leader election using the `session_metadata_gc` KV lease
on `harnx_leases`. The winning worker checks a durable epoch-hour marker key
(`session_metadata_gc/last_run_epoch_hour`) before scanning, guaranteeing that
only one worker per cluster performs a cleanup pass per wall-clock hour even
when worker startup times are staggered.

Each worker only collects expired sessions in its own cluster
(`daemon.connection_key()`). If a cluster runs `harnx-serve` or other frontends
with zero workers deployed, no automatic garbage collection runs for that
cluster until at least one worker joins.

Automatic collection uses the exact same deletion cascade as manual cleanup,
deleting the transcript first (the session's own stream, or its entries in a
cohort stream) and purging canonical `sessions/<owner>/meta` last. Because
canonical metadata stays present until every earlier step succeeds, a session
whose deletion failed partway remains selectable by the next eligible
retention pass. Workers also verify that candidate sessions are inactive
before deletion, skipping any session with an active or reactivated lease.

Retention is controlled by `cleanup_remote_sessions_days` in `config.yaml` or
the `HARNX_CLEANUP_REMOTE_SESSIONS_DAYS` environment variable. Configure the
same value on every worker in a cluster because the worker elected for an hour
applies its own retention setting:

- **Unset (default)**: Automatic expiry is disabled. Session data grows
  unbounded until removed manually. When unset, workers log a `WARN` at startup
  advising that GC is disabled and explaining how to configure retention.
- **`0`**: Explicitly disabled. Workers log an `INFO` notice at startup and
  skip GC passes without acquiring the election lease or setting marker state.
- **`n > 0`**: Enabled with an `n`-day retention period.

The expiration threshold is measured from the session's last activity timestamp,
falling back to its creation timestamp when no activity record exists. Turns
refresh the activity timestamp (`SessionActivity.last_activity_at`), and so do
writes to attachments (`cid:media:`) and plans (`cid:plan:`), debounced to ≤1
write/hour. Reads don't, so a session whose plans and media are only read
expires on schedule: a `cid:` link outlives its session's last write by at
most the retention window.

The same hourly sweep collects `SESSION_` streams that have no session metadata,
which the activity scan can't see: a stream whose canonical metadata was never
written (for example after a crash between stream creation and the metadata
write) or was lost with a recreated `harnx_sessions` bucket. It also collects
the stream a process can create for a session more than an hour after that
session was deleted, when the process never read the session's record and so
takes it for a legacy session. Within the hour, the deletion marker the purge
leaves at the record's key refuses the write as deleted and no stream is
created; a bucket that doesn't allow per-message TTLs keeps the marker for
good. Such a stream is not always empty: an append through such a process
lands in it and is reported stored. While it exists, a session created again
under that ID uses that stream instead of a shared one, unless the stream
refuses the ID (see [storage](storage.md#jetstream-resources)); besides this
sweep, running `harnx delete session` again removes it, since the cascade
always deletes the session's own stream. Such an orphan is judged by its own
last write, or its creation if it holds no messages, and deleted with whatever
else its session left behind once that is older than the retention window,
unless a session or A2A lease or an unresolved A2A task holds it. The guards,
the metadata and the stream's age are read again immediately before each
delete, and one pass deletes at most 100 orphans (`session_stream_gc.rs`).
The deletion's first step reads the metadata from the stream leader once more
and leaves a session that has it, changing nothing. Metadata written after that read survives, as the deletion purges
only the record it read, but the session's stream and its other state are
deleted with the orphan's. `harnx list orphan-streams --cluster
<cluster>` reports the orphans as a dry run, and `harnx delete orphan-streams
--cluster <cluster>` runs the same cleanup on demand; both also cover cohort
streams (see [Orphan Stream Commands](#orphan-stream-commands)).

### Cohort Stream Sweep

A cohort stream, `SESSIONS_<yyyymmdd>_<label>`, holds many sessions' logs,
each under its own prefix (see [storage](storage.md#jetstream-resources)).
After the `SESSION_` sweep, the hourly pass purges the idle orphan prefixes in
cohort streams, then deletes the cohort streams left old and empty
(`cohort_stream_gc.rs`). It uses the same retention window.

An orphan prefix holds entries and is named by no live session record: either
its storage key has no record, or the record names another log location, or
none, because the session was deleted and created again. A prefix that the
record names, open or closed, is not an orphan; a closed one is left to the
session's own deletion, which a retry finishes. A prefix whose record names a
location that can't be read is kept. The sweep finds a stream's prefixes by
listing their entry 1, and reads records from the stream leader. A prefix is
idle once its newest entry is older than the retention window. An idle orphan
is removed according to its kind:

- **Created again:** the prefix alone is purged. The leases and A2A state of
  its storage key belong to the new session, so they don't hold it.
- **No record:** the prefix is what is left of a whole session. The guards
  are read in this order, slowest first: it is kept while the key's own
  `SESSION_` stream or another of its prefixes that the pass listed was
  written within the window; then while a session lease, a scoped A2A lease or
  an unresolved A2A task holds the key. If neither holds, the whole session
  cascade starts, as for an orphan `SESSION_` stream. Its first step reads the
  record from the stream leader and keeps the prefix, changing nothing, if one
  has appeared; otherwise the cascade runs, and then every prefix of the key
  that the pass listed is purged. A cascade that fails part way leaves the
  prefixes, and with them the key, for the next pass.

Every guard, the record and the newest entry included, is read again just
before the purge. For a key with no record, the record is read last, by the
cascade itself. A record created for the key after that read survives, since
the cascade purges only a record it read, but the key's other state and the
prefixes the pass listed go with the rest, and so does a lease taken in the
few requests between its read and the record's. A created-again prefix runs
no cascade: its record is read before its newest entry, and the prefix is
purged right after.

After the purges, the pass deletes each cohort stream whose date is at least
two days before the pass's UTC date and that no live record names, open or
closed, if a `STREAM.INFO` made just before the delete shows it holds no
messages and still reads as a cohort stream, its subjects and the settings
listed below both. An answer that names no leader is an error, not the
stream's state: while a replicated stream has no leader, any replica answers
that request from its own store. The `SESSION_` sweep refuses such an answer
the same way. A session's location is minted when its record is created, so
by then every record that will name the stream is more than a day old. The
pass lists the session records once for this; if the listing fails or a
record's location can't be read, it counts one error and deletes no stream
that pass.

One pass purges at most 100 prefixes and deletes at most 100 cohort streams.
Each limit is counted on its own and apart from the `SESSION_` sweep's. A
key's prefixes are purged together, even past the limit. Prefixes the limit
left over are counted as `deferred`; streams left over are not counted, and a
later pass deletes them.

The sweep lists a `SESSIONS_` stream only when its name and subjects are a
cohort's and its settings are the ones a cohort stream is created with: limits
retention, single-message deletion denied, and no age, message, byte or
per-subject limit, rollup, per-message TTL or subject delete marker TTL. Under
any other setting one entry of a prefix could leave on its own, and a prefix
is found by its entry 1. A stream that allows single-message deletion was not
created by harnx, or was created by a build from before cohort streams denied
it; its reason is "it allows single messages to be deleted". Running
`nats stream edit <stream> --deny-delete` turns the setting on, and the next
pass lists the stream as a cohort stream again. NATS can't turn the setting
off afterwards. A stream that fails these checks is counted as unmapped, logged
and never touched, and so is a first-entry subject whose storage key or
incarnation is not shaped like the ones harnx gives a prefix. A stream whose
prefixes can't be listed, a listing that names no leader included, counts an
error and is neither swept nor removed that pass.

A stream that lists no prefix's entry 1 but held messages in the stream
listing is read again from its leader. If it still holds messages, it is
counted as unmapped: those entries are under no entry 1, so nothing would
find them. A stream emptied or deleted since the stream listing is not
counted, and a failed read counts an error.

The pass can't tell whether a key has a recent log it did not list. That is
so while any `SESSIONS_` stream:

- can't be listed;
- has a cohort's name and subjects but other settings;
- is not a cohort's by name or subjects, yet has a subject that reaches the
  session logs' (one that starts with `slog`, `*` or `>`);
- lists no prefix's entry 1 but holds messages;
- lists no prefix's entry 1 and can't be read again to see whether it holds
  messages; or
- lists a first-entry subject that is counted as unmapped.

The pass does not look for entries under no entry 1 in a stream that lists
other prefixes: that would take a listing of every entry.

While any such stream exists, the pass purges no prefix whose key has no
record, in any stream, and logs one warning; created-again prefixes are still
purged. `kept_unlisted` counts the idle candidates the pass reached and kept
for this reason. A prefix written within the window is not a candidate, and
one past the batch limit is counted as `deferred`, so the counter is not a
count of every prefix with no record. A `SESSIONS_` stream whose subjects are
all elsewhere, such as `handmade.>`, holds no session log and keeps nothing
back.

The cohort sweep works on the `SESSIONS_` streams that the `SESSION_` sweep's
stream listing returned, so a cluster with no `SESSIONS_` stream gets the
requests it got before cohort streams existed. A failure to list the streams
fails both sweeps before anything is deleted. The sweep reads the record of
every listed prefix and the newest entry of every orphan. When a cohort
counter is not zero, the `session GC completed` log line, at info or debug
level, adds `cohort_orphans`, `cohort_purged`, `cohort_kept`, `cohort_unmapped`
and `cohort_streams_deleted` before `errors`; otherwise the line is as before.
`cohort_kept` includes the prefixes kept for an incomplete listing, and
`cohort_kept_unlisted`, after it, names them when there are any.

### Orphan Stream Commands

`harnx list orphan-streams --cluster <cluster>` deletes nothing. When the
cluster has any `SESSIONS_` stream, a cohort section follows the `SESSION_`
one. It lists every orphan prefix, idle or not, with its storage key, kind
(`no session record` or `session created again`), entries and last write, plus
the lease and A2A lines for a prefix with no record. Each cohort stream with no
messages follows: `<name>: empty, eligible for removal` when it is old enough
and no record names it, `<name>: empty, kept: a session record names it`, or
`<name>: empty` when it is too young or the records could not all be read.
Unmapped streams and subjects, and prefixes whose record names a location that
can't be read, come last. A stream whose prefixes can't be listed fails the
command.

`harnx delete orphan-streams --cluster <cluster>` holds the session GC lease
and runs the `SESSION_` sweep, then the cohort sweep, with the grace period
(`--grace-hours`, or the retention window) as their window. `--max` sets all
three batch limits. When the cluster has any `SESSIONS_` stream, a second line,
`Cohort session log cleanup on cluster '<cluster>': ...`, reports `streams`,
`prefixes`, `idle_orphans`, `purged`, `entries_purged`, `sessions_deleted`,
`streams_deleted`, `skipped_recent`, `skipped_active`, `skipped_metadata`,
`deferred`, `kept_unlisted` when it is not zero, `unmapped` and `errors`. A
note follows for each of: unmapped streams or subjects, prefixes beyond the
batch limit, and prefixes kept because a `SESSIONS_` stream may hold session
logs the run could not list. The first and the last point at
`harnx list orphan-streams`. Both sweeps work from one stream listing. The
command fails only when that listing fails, before anything is deleted; any
later failure is counted in `errors` and the report is printed.

### Stream Retention Decision (`max_age`)

Harnx deliberately avoids configuring a JetStream `max_age` backstop on session
transcript streams. Message age does not equal session inactivity: an automatic
stream-level cutoff would ignore active leases, truncate resumable conversation
history on long-lived sessions, and leave orphaned records behind in the
metadata KV store, invocation journal, attachment, and plan buckets. Session-aware
garbage collection in the worker daemon is the sole authoritative mechanism for
expiring inactive sessions cleanly across all storage layers.
