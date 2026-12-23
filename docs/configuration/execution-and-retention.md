# Execution limits and session retention

[Documentation](../README.md) · [Configuration Guide](../configuration-guide.md)

Configure execution budgets, worker claim timeouts, and garbage collection.

### Run Execution Limits (`run_limits`)

Autonomous runs have a finite wall-clock deadline. If no positive timeout is set, the global fallback is **86,400 seconds (24 hours)**. This is a policy default, not a measured workload threshold. Only a fresh external admission starts a new run; autonomous delegation, continuation and replay don't renew its deadline.

#### Global and Per-Agent Configuration

Set a global allowance in `config.yaml`:

```yaml
run_limits:
  timeout_secs: 86400
```

Override the local allowance for a target agent in its Markdown front matter (`<config-dir>/agents/<name>.md`):

```yaml
---
model: openai:gpt-6.2-sol
run_limits:
  timeout_secs: 7200
---
You are a helpful assistant.
```

For long work, use a longer finite value. Seven days is `604800` seconds; thirty days is `2592000`:

```yaml
run_limits:
  timeout_secs: 2592000
```

The field accepts integers, not strings. There is no deadline-disable setting. Duration and timestamp arithmetic is checked; values that overflow are rejected.

#### Precedence and Inheritance

1. A positive global `run_limits.timeout_secs` replaces the 24-hour fallback.
2. A positive target-agent timeout replaces the global allowance. The target worker's effective configuration, including package patches, is authoritative.
3. A positive delegation `timeout_secs` replaces the target's local allowance for that invocation.
4. A frozen ancestor deadline clamps the result: `min(admitted_at + local allowance, ancestor deadline)`.

At every configuration and delegation level, **omitted, `null`, zero and negative integers all mean inherit/default**. A target with any of these values uses the global allowance; a global setting with any of these values uses 24 hours. A delegation override with any of these values uses the target's effective policy. None can bypass or extend a shorter inherited deadline.

An HTTP caller (AG-UI SSE or JSON-RPC `session/prompt`) may set `timeout_secs` to shorten the run. The value is clamped at or below the target agent's configured policy and cannot extend the policy deadline. The target worker makes this comparison with its own effective configuration, so it doesn't matter whether `harnx-serve` can load the agent (see `harnx-serve` README for request parameters).

#### Frozen Admissions

`RunLimitsRecord` captures the original admission timestamp and resolved absolute deadline before execution. Config reloads apply to new admissions; active runs and worker replays retain their saved deadlines. Each newly admitted root has a finite deadline, including macro and incoming MCP request roots. Cancellation remains invocation-fenced and doesn't roll back external side effects.

> **Timing notices:** Active runs receive progress notices delivered before model calls — see [Current-Run Timing Notices](../agents/run-limits.md#current-run-timing-notices) in the agent guide.

### NATS Worker Claim Timeout

- **nats_lease_acquisition_timeout_secs**: Maximum seconds a client waits for a
  worker to claim an activated NATS session. Defaults to `60` and must be a
  positive integer. This setting applies to top-level and sub-agent sessions.
  Override it with `HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS` when configuring
  deployments through environment variables.

```yaml
nats_lease_acquisition_timeout_secs: 60
```

### Session Retention and Garbage Collection

- **cleanup_remote_sessions_days** (env: `HARNX_CLEANUP_REMOTE_SESSIONS_DAYS`):
  Retention period in days for remote NATS sessions (integer). Defaults to unset
  (`null`), which leaves automatic session garbage collection disabled. Set `0`
  to explicitly disable collection. When set to a positive integer (such as `30`),
  `harnx-worker` daemons collect inactive sessions older than that many days during
  periodic hourly sweeps.

  Purged resources are removed in cascade order (where `<owner>` is `session_key(agent, id)`):
  1. Transcript: the `SESSION_<sha256(owner)>` stream, or for a cohort session the entries under its prefix of a shared `SESSIONS_` stream, after its log location is closed in the record (first on normal deletion and retention GC; last on orphan-stream GC; see [Cleanup](../nats/retention.md#cleanup))
  2. Leases: `harnx_leases`
  3. Invocation journal: `harnx_tool_invocations` (retaining a 1-hour tombstone)
  4. Non-canonical metadata keys: `sessions/<owner>/*` in `harnx_sessions` (activity, read/unread state, tasks, A2A keys), keeping `sessions/<owner>/meta`
  5. Private interaction checkpoints: `harnx_interaction_checkpoints`
  6. Media objects: `media/<owner>/` in `harnx_attachments`
  7. Plans KV: `plan/<owner>/` in `harnx_plans`
  8. A2A external cleanup (task events, first-message reservation, recovery registry, scoped lease)
  9. Canonical metadata key: `sessions/<owner>/meta` in `harnx_sessions` (removed last, conditioned on the revision read at start, or on the one a cohort session's close wrote)

  Because canonical metadata (`sessions/<owner>/meta`) is purged last, a failure at any earlier step leaves the session with its old owner, prevents other prompt-only users from claiming the ID, and lets a later retention GC pass or `harnx delete session` retry finish cleanup. If the canonical record's revision changed during deletion, the final purge is skipped instead of deleting the newer record; `harnx delete session` prints `Incomplete deletion of remote session '<session>' on cluster '<cluster>' (canonical metadata purge skipped because its revision changed; ...)` including `metadata_keys_deleted` to stderr and exits `1`, and retention GC counts `skipped_metadata_changed` instead of `deleted`. A cohort session found deleted and created again while the deletion was closing its log location is reported the same way, and its deletion removes only the old incarnation's entries and skips every later cleanup step, which would remove the new session's state. The one exception is the A2A fence, which runs before the close: if the new session already had A2A state by then, its `sessions/<owner>/a2a/context` key has been purged; `harnx delete expired-sessions` instead fails such a session's cleanup on any change to its record before the close and tries again on a later run (see [Cleanup](../nats/retention.md#cleanup)). Retrying deletion rewrites the invocation journal's 1-hour tombstone, which refuses journaled tool calls on the reused ID for another hour (it does not delay claiming the ID). Once deletion completes, the ID can be reused by anyone with `prompt` scope. For sessions whose deletion failed before canonical-last ordering, finish retrying `harnx delete session` to remove leftover media or plans before enabling or upgrading to a `harnx-serve` with client-chosen claims.

  When unset, workers emit a startup warning that automatic expiry is disabled
  and remote session state will grow unbounded.

  A session is collected once its activity record
  (`SessionActivity.last_activity_at`) is older than the retention window, or
  its creation if it has none. Turns refresh the record, and so do attachment
  (`cid:media:`) and plan (`cid:plan:`) writes, those with an in-process
  hourly debounce. Reads refresh nothing, so a session that is only read for
  the whole window is collected. A session held by a session lease, a scoped
  A2A lease or an unresolved A2A task is kept.

  The same sweep collects `SESSION_` streams that have no session metadata,
  which the activity scan can't see: a stream whose canonical metadata was
  never written (a crash or network failure between stream creation and the
  metadata write) or was lost with a recreated `harnx_sessions` bucket. Such a
  stream is deleted, messages and all, once its last write, or its creation if
  it holds no messages, is older than the retention window, unless a lease or
  A2A work holds the session. The guards, the metadata and the stream's age are
  read again immediately before each delete, and each delete runs the whole
  cascade above. One pass deletes at most 100 such streams, so a backlog drains
  at about 100 an hour. The sweep also purges session logs that no session
  record names from shared cohort streams, and deletes old, empty cohort
  streams, each with a batch limit of its own (see
  [Cohort Stream Sweep](../nats/retention.md#cohort-stream-sweep)).

  `harnx list orphan-streams --cluster <cluster>` reports both kinds of orphan
  as a dry run; `harnx delete orphan-streams --cluster <cluster>` runs the same
  guarded cleanup on demand. The hourly sweep runs wherever
  `cleanup_remote_sessions_days` is positive. When retention is unset or set to
  `0` (disabled), the CLI path needs an explicit
  `harnx delete orphan-streams --cluster <cluster> --grace-hours <n>`; a zero
  grace period is always rejected.

  `harnx delete expired-sessions --cluster <cluster>` runs the metadata-backed
  retention pass on demand, for sessions (not orphan streams), and reuses this
  setting as its retention bound when `--days` is omitted: it must be set to a
  positive value, and the command fails with a clear message when it is unset or
  disabled. An explicit `--days <n>` overrides it for that one run without
  changing this file or re-enabling the hourly worker GC. See the session
  storage statistics and manual cleanup section of the command-line guide.

Example `config.yaml`:

```yaml
cleanup_remote_sessions_days: 30
```
