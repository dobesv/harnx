# harnx-worker

The worker daemon executes Harnx agent turns. Frontends append user messages
to a NATS session log and publish activations; a worker acquires the session
lease and runs the model, tool, and hook loop.

## Persistent clusters

Run a cloud or otherwise persistent worker against a configured cluster:

```sh
harnx-worker --cluster prod --worker-id worker-1
```

- `--cluster` selects `nats_servers/<name>.yaml`. The reserved name
  `__local__` is rejected because local workers are owned and addressed by a
  frontend, not shared through cluster dispatch.
- `--worker-id` is the deployment identity used for session leases. All cluster
  workers share one durable activation consumer, so the ID no longer names a
  per-worker consumer. It defaults to a generated ID; a stable value is
  recommended in production.
- `--manage-servers` launches this worker's tool servers. Without it,
  the worker discovers independently deployed servers under
  `HARNX_SERVER_SCOPE`.
- `-x KEY VALUE` / `--agent-variable KEY VALUE` sets an agent variable and may
  be repeated.

Multiple persistent workers compete through the same cluster-wide activation
stream. This cloud topology is unchanged.

When session retention is configured (`cleanup_remote_sessions_days` /
`HARNX_CLEANUP_REMOTE_SESSIONS_DAYS`), cluster workers also run periodic session
garbage collection. Passes are leader-elected across workers, ensuring one
cleanup pass runs per wall-clock hour per cluster. Each pass also deletes
`SESSION_` streams whose session metadata is missing once nothing has written
to them for the retention window, after re-checking metadata, leases, A2A state
and the stream's age; at most 100 per pass. It also purges session logs that
no session record names from shared `SESSIONS_` streams, and deletes old, empty
ones (see [Cohort Stream Sweep](../../docs/nats/retention.md#cohort-stream-sweep)).
Both sweeps find their streams in a stream listing, so where NATS permissions
are restricted the worker's user needs `$JS.API.STREAM.LIST` (see
[A2A permissions](../../docs/a2a-operations.md#permissions)).

When `serve_public_url` (`HARNX_SERVE_PUBLIC_URL`) is set, workers record
`web_session_url` in session metadata before turn 1 for named-agent sessions
that do not yet have an address (such as handoffs, sub-agents, or A2A tasks).
See [Session properties](../../docs/nats/storage.md#session-properties).

## Frontend-managed local workers

`harnx` and `harnx-serve` each supervise one worker for their own process
lifetime. They use the `--session-scope __local__` execution mode with an
explicit generated worker ID, `--manage-servers`, and a broker credential
handoff in `HARNX_NATS_URL` and `HARNX_NATS_TOKEN`. This is an internal
frontend topology, not a manually operated local daemon mode.

Local frontends still share the broker, durable session logs, advisory events,
session listing, and session leases. Only execution is frontend-affine: an
idle prompt targets the submitting frontend's child. If another child already
holds the session lease, that holder consumes newly appended messages from the
shared log. Nested sub-agent turns target the same child as their parent.

Each child inherits its frontend's environment and current directory. Restart
the frontend to pick up intentional configuration, environment, working
directory, installation, or binary changes; a normal worker health check does
not hot-reload them. A crashed child is respawned on the same activation route.

Frontend and worker binaries may be compiled separately. Readiness accepts a
different build SHA when their readiness protocol is compatible. After an
upgrade that changes the local protocol, restart all local frontend and worker
processes; durable session history is preserved.

Readiness protocol compatibility does not imply durable history compatibility.
The timing-receipt release requires a [coordinated hard cutover](../../docs/deployment/timing-rollout.md#timing-receipt-compatibility-cutover-and-rollback): stop all old readers before always-on receipt writers start. Rollback must retain receipt-compatible readers, including frontend-owned children. Draining work does not remove incompatible rows from saved histories.

The frontend finds `harnx-worker` in this order:

1. The path in `HARNX_WORKER_BIN`.
2. A sibling of the running frontend binary.
3. `harnx-worker` on `PATH`.

Worker and tool-server output goes to the frontend's log file,
`~/.local/state/harnx/harnx.log` by default.

Local tool-server diagnostics remain available with:

```sh
harnx-worker --session-scope __local__ --diagnose
```
