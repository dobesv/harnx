# Session storage and cleanup commands

[Documentation](../README.md) · [Command-Line Guide](../command-line-guide.md)

Inspect storage usage and remove expired sessions.

## Session Storage Statistics and Manual Cleanup

Two operator commands inspect and clean up broker-side session storage without
changing any configuration and without touching worker cleanup behavior:
`harnx info sessions` (read-only statistics) and `harnx delete expired-sessions`
(bounded, guarded manual retention cleanup). Both take an explicit
`--cluster <name>` matching a cluster key from `config/nats_servers/<name>.yaml`;
there is no `local` alias. The built-in local key is `__local__` (the managed
broker), and these commands use named-cluster routing the same way
`harnx delete session --cluster` does.

[`harnx info script-usage`](script-usage.md), documented separately, reads session logs instead of
storage statistics and takes `--cluster` the same way.

### `harnx info sessions --cluster <cluster> [--json]`

Cluster-wide storage report: metadata-backed session count (inline and
metadata-only sessions included), session-stream totals split into matched to
metadata / orphan with recovered key / orphan unmappable (the three reconcile
with the whole), effective-activity age buckets (`<1d`, `1–7d`, `7–30d`, `30d+`),
oldest/newest effective activity, the seven shared buckets
(`KV_harnx_sessions`, `KV_harnx_tool_invocations`, the retired
`KV_harnx_execution_control`, `KV_harnx_interaction_checkpoints`,
`KV_harnx_plans`, `OBJ_harnx_attachments`, `KV_harnx_leases`) with physical
backing-stream bytes and messages, per-agent totals sorted by descending
session-stream and cohort-stream bytes together, and snapshot-estimated
retention eligibility. Missing buckets report `present: false` with zero sizes;
the retired execution-control bucket's absence is normal.

A session whose metadata names a location in a shared cohort stream
(`SESSIONS_<yyyymmdd>_<label>`) keeps its log there instead of in a `SESSION_`
stream. New sessions are created this way on nats-server 2.15 or newer, while
older sessions keep their `SESSION_` streams (see
[storage](../nats/storage.md#jetstream-resources)). Cohort streams are counted
apart from the session-stream totals, and the text report prints them only when
the cluster has a `SESSIONS_` stream or a session names one. A count of one
session reads `1 session` in these lines, the agent lines and the agent view's
stream lines:

- `cohort streams: <count>, <bytes>, <messages> msgs, named by <n> sessions`
  (`named by 1 session` for one) counts the streams that read as cohort streams and the sessions whose
  metadata names a cohort location. Those sessions are not metadata-only.
- `not readable as cohort streams: ...` counts `SESSIONS_` streams whose name,
  subjects or settings are not a cohort stream's. It appears only when there are
  some.
- An agent's line gains `; <count> cohort streams, <bytes>, <messages> msgs,
  <n> sessions` when it has any (`1 cohort stream` and `1 session` for one). A cohort stream belongs to the agent whose
  label its name carries (the lowercased agent name with `/` as `__`, or
  `inline`); two agent names with the same label each count the same streams.
  A cohort stream whose label matches no agent with sessions is in the cluster
  total and on no agent line, so the agent lines need not add up to it.
- The heading `agents by session-stream bytes:` reads
  `agents by session and cohort stream bytes:` when any agent has cohort
  streams.

NATS reports bytes per stream, not per subject, so a cohort session has no size
of its own in these views. Collection still lists streams once and reads the
metadata snapshot once; it does not list the session logs inside each cohort
stream, so orphan prefixes (logs no session's metadata names) are not counted
here. `harnx list orphan-streams` reports them.

### `harnx info sessions --cluster <cluster> --agent <agent> [--json]`

The same totals scoped to one named agent, plus that agent's largest sessions
(by stream bytes) and oldest sessions (by effective activity), each list capped
at 10 entries. `--agent` is an exact named-agent match; inline sessions never
match it and only appear in the unfiltered cluster view. Shared-bucket bytes
cannot be attributed per agent and stay in the cluster view.

When the agent has cohort streams, or its sessions name one, a
`cohort streams: ...` line follows the session-stream line, with one line per
stream, newest date first: its name, bytes, messages and how many of the
agent's sessions name it. Cohort sessions are left out of the largest-sessions
list, since they have no size of their own, so its heading,
`largest sessions (top <n> of <m>):`, counts only the sessions it can rank,
and when the agent has cohort sessions a line after the list says how many
are not ranked:
`<count> sessions in shared streams are not ranked: their sizes can't be read
without scanning the streams`. In `--json`, `largest_sessions` leaves them
out and `cohort_sessions` counts them.

### `harnx info sessions --cluster <cluster> --agent <agent> <session-id> [--json]`

One session's storage detail: metadata revision and creation time, effective
last activity, the session stream's bytes/messages/first/last sequence and
timestamps, live holds (session lease, A2A lease, A2A unresolved context, A2A
unsettled first-message reservation), and owned-resource counts (journal rows,
checkpoints, plans and plan documents, attachments with logical bytes). A
session id requires `--agent`; an unknown session is a clear error.

A cohort session keeps its log in a shared stream. The view prints the log in
place of the stream lines, or after them when the session also has a
`SESSION_` stream; `stream: (no session stream)` appears only when it has
neither:

```text
log: <entries> entries in cohort stream <stream>, last write <time>
  prefix <prefix>[, closed]
  shared stream: <bytes>, <messages> msgs
```

The entry count and last write come from the log's newest entry; the log is
not read through. NATS reports bytes per stream, not per subject, so the view
gives no bytes for the session's log alone: `shared stream` is the size of the
whole cohort stream, every session in it included, or `(not created)` when the
stream does not exist. `closed` means a deletion of the session has started. In
`--json` the same facts are in `cohort_log`, which is `null` for a session with
a `SESSION_` stream.

For all three views, `--json` prints the typed report (stable field names,
`null` for missing timestamps/sequences, structured agent identity —
`{"kind":"named","name":...}` or `{"kind":"inline"}`) with no other text, so it
pipes straight into `jq`. Collection is read-only: no bucket is created, no
activity is refreshed, and `effective activity` follows the same rule as
retention GC (activity record, falling back to metadata creation time). The
retention block is a snapshot estimate of what a real GC pass might delete, not
a guarantee: new leases, activity, revisions and cascade failures all change the
outcome.

### `harnx delete expired-sessions --cluster <cluster> [--days <n>] [--agent <agent>] [--max <n>] [--dry-run]`

Runs one manual expired-session cleanup pass on the cluster. Candidates are
metadata-backed sessions whose effective activity is strictly older than the
retention days, processed oldest first; the existing deletion guards (fresh
activity, session/A2A leases, A2A admission holds, revision checks, the full
deletion cascade with its final revision CAS) all still apply per session.

Options:

- `--days <n>`: retention days for this pass. When omitted, the configured
  `cleanup_remote_sessions_days` is used and must be set to a positive value:
  an unset value fails with a message telling you to pass `--days` or configure
  the setting, and `0` (retention disabled) fails the same way. `--days 0` is
  always rejected. Passing `--days` never changes the stored configuration and
  never re-enables the hourly worker GC.
- `--agent <agent>`: exact named-agent filter. Inline sessions are only cleaned
  without a filter.
- `--max <n>`: bounds sessions admitted to the deletion path — including
  attempts that fail or get skipped late after admission — not just successful
  deletions, so `--max 1` can never touch a second session. Read-only skips do
  not consume budget. Defaults to `100`, like the orphan-stream CLI. `--max 0`
  is rejected.
- `--dry-run`: runs the same read-only guards and preview selection and deletes
  nothing. The sole mutation is the GC lease helper's own coordination key in
  `harnx_leases` (the pass holds the `session_metadata_gc` lease for its
  duration, exactly like a worker pass).

The pass holds the `session_metadata_gc` leader lease; if another pass (worker
or CLI) holds it, the command fails immediately with a retry message instead
of waiting. It never runs the orphan-stream pass and never writes the worker's
hourly dedup marker. `bound reached: yes` means the cap stopped the pass, not
that exactly that many candidates remain — run the command again to continue.

The report prints scanned candidates, attempted/deleted/skipped counts,
per-session dispositions with pre-delete session-stream bytes, and totals.
Session-stream byte estimates cover `SESSION_` streams only, not the full disk
a cascade can reclaim. A cohort session's log is in a shared stream, and NATS
reports no bytes for one session's part of it, so its line shows the log's
entry count instead, read from the newest entry before the cascade:
`<storage key>: would delete (<n> log entries)`. The summary adds
`cohort log entries deleted: <n>` after the session-stream bytes when deleted
sessions had any. Exit status is `0` for a clean pass, nonzero when any
session errored, any partial effects are possible, or the GC lease was lost
mid-pass — the summary still prints first. The worker's periodic cleanup,
orphan pass and marker behavior are unchanged by this command.

### `harnx list orphan-streams --cluster <cluster>` and `harnx delete orphan-streams --cluster <cluster> [--grace-hours <n>] [--max <n>]`

The orphan commands find what the metadata scan can't: `SESSION_` streams with
no session metadata, and session logs in `SESSIONS_` cohort streams that no
session record names. `list` reports them and deletes nothing. `delete` holds
the `session_metadata_gc` lease, like a worker pass, and removes those that have
gone unwritten for the grace period: `--grace-hours`, or by default the
configured `cleanup_remote_sessions_days`, which must then be positive. It also
deletes old, empty cohort streams. `--max` (default `100`) bounds the `SESSION_`
streams deleted, the cohort prefixes purged and the cohort streams deleted, each
on its own. The guards and what both commands print are described in [Cohort
Stream Sweep](../nats/retention.md#cohort-stream-sweep) and [Orphan Stream
Commands](../nats/retention.md#orphan-stream-commands).
