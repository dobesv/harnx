# Workers, remote agents, and discovery

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Deploy workers and tool servers, connect frontends, and discover agents.

## Running Workers

A worker is its own binary, `harnx-worker`. It joins a cluster and waits for
session assignments.

```bash
harnx-worker --cluster local --worker-id worker-1
```

- `--cluster`: The key from `nats_servers/`.
- `--worker-id`: (Optional but recommended) A stable identity for the worker.
- `--manage-servers`: Launch this worker's own tool servers as child
  processes. Without it, the worker discovers independently deployed servers
  under `HARNX_SERVER_SCOPE` instead — see
  [Independently Deployed Tool Servers](#independently-deployed-tool-servers)
  below.

A managed server starts when the first turn needs it and stops 60 seconds after
its last user is released. Set `linger: <seconds>` or `linger: never` in the
server's `tool_servers/*.yaml` to override that for one server; see
[Idle Lifetime](../configuration/tool-servers.md#idle-lifetime-linger).

For the default local cluster you don't run this yourself: `harnx` and
`harnx-serve` spawn `harnx-worker` themselves, always with `--manage-servers`.
They look for it at `HARNX_WORKER_BIN` first, then next to the running
front-end, then on `PATH` — so normally the worker just has to be installed
alongside the front-end.

When developing with `cargo run --bin harnx-serve`, build the worker too:
`cargo build -p harnx-worker` (or `cargo build --workspace`). Cargo does not
build the separate worker binary when it builds only the server. An explicit
`HARNX_WORKER_BIN` must point to an existing binary; a missing override is an
error, even if another worker is installed on `PATH`. Relative overrides are
resolved from the server's working directory.

If a Web UI message appears in the transcript without an agent response,
check the displayed run error and the server's `session run failed` log entry.
The prompt is saved before worker startup, so a saved message alone does not
prove a worker was activated.

`--cluster __local__` is rejected. The reserved name identifies shared local
session state on the frontend side, but local worker execution uses a separate
frontend-managed `--session-scope __local__` mode and an exact worker target.
Persistent workers continue to use `--cluster`; their topology and
cluster-shared dispatch are unchanged.

### Shared local state, frontend-owned execution

Every local frontend owns one worker child with a generated `local-<uuid>` ID.
Two frontends therefore share the same local broker, session logs, advisory
events, session list, and lease bucket while retaining different execution
environments. An idle prompt wakes only the submitting frontend's child. If
another child already holds that session's lease, the holder consumes the new
durable messages at a tool boundary or final drain; the targeted wakeup remains
available in case the holder releases before seeing them.

The worker inherits its owning frontend's environment and current directory.
Restart the frontend after intentional configuration, environment, working
directory, installation, or binary changes. Before reusing a running child,
the frontend waits for a fresh readiness heartbeat; a child whose process still
exists but whose event loop has stopped is replaced. Health checks do not
restart a responsive child merely for input changes. Crash and stall recovery
retain the same worker ID and consumer route but start a new PID.

Frontend and worker executables may be built separately as long as their local
readiness protocol is compatible. The version a worker reports is diagnostic
and does not decide admission or affinity. A local protocol upgrade is a hard
cutover: restart all local frontend and worker processes. Legacy local
activation streams, consumers, and `worker.lock` files are simply left inert.
Canonical session metadata is also a hard protocol boundary: transcripts
created with legacy embedded headers/title rows or without
`sessions/{id}/meta` are rejected rather than repaired.

On a persistent cluster, you can run multiple workers for redundancy. If the
active worker for a session dies, another persistent worker will acquire the
lease and resume execution. Local redundancy instead comes from the owning
frontend respawning its worker on the same targeted route.

### Independently Deployed Tool Servers

By default a worker launches its own tool servers as child processes
and assigns them a scope. To run them as their own containers instead, give
every process the same `HARNX_SERVER_SCOPE` and leave `--manage-servers` off:

```bash
# Tool server container
HARNX_NATS_URL=nats://nats:4222 HARNX_NATS_TOKEN=… \
  HARNX_SERVER_SCOPE=shared harnx-time-tools

# Worker container
HARNX_NATS_URL=nats://nats:4222 HARNX_NATS_TOKEN=… \
  HARNX_SERVER_SCOPE=shared harnx-worker --cluster prod
```

**`--cluster prod` alone is not enough for the worker container.** `--cluster`
only tells the worker which `nats_servers/<cluster>.yaml` to use for the
*session* connection (leases, session log, control plane). Discovering tool
servers is a separate connection that never reads that file — it
always resolves from `HARNX_NATS_URL`/`HARNX_NATS_TOKEN` (or, on a broker that
names its users, `HARNX_NATS_USER` and `HARNX_NATS_PASSWORD`; and, on a TLS or
mTLS cluster, `HARNX_NATS_TLS`, `HARNX_NATS_TLS_CERT`, `HARNX_NATS_TLS_KEY`,
`HARNX_NATS_TLS_CA`, plus `HARNX_NATS_IGNORE_DISCOVERED_SERVERS` when that is
set explicitly) in the worker's own environment. A worker pod must carry
these env vars *in addition to* `--cluster`, even when `prod.yaml` already
has the same URL and TLS settings — otherwise the worker connects fine for
sessions but can't discover any tool server, or (on a TLS cluster)
can't discover them at all because that connection falls back to plaintext.
A worker refuses `HARNX_NATS_URL` with no login at all. If the broker needs
none, set `HARNX_NATS_TOKEN` to any value.

Both sides must carry the same scope value. A mismatch is not an error — the
worker finds no servers and logs that it searched an empty scope.

Servers deployed this way must not depend on the worker's filesystem: each
container has its own. `harnx-fs-tools` and `harnx-bash-tools` are therefore
not suitable for this mode.

A shared scope is reachable by every worker holding cluster credentials. The
instance header on each request records which worker called, but is not
checked by the server, so NATS account permissions are the enforcement
boundary.

Each worker also serves its own sub-agent toolset in-process. When several
workers share a scope they all register that toolset under the same key and
join one queue group, so any worker may serve any sub-agent request.

### Remote MCP Tool Servers

`harnx-mcp-remote` registers a remote HTTP MCP server's tools on NATS
directly, with one upstream credential shared by every user, so a
`tool_servers/*.yaml` entry runs it without `harnx-mcp-bridge`. The worker
launches it with `HARNX_SERVER_SCOPE`, `HARNX_NATS_URL` and the registration
identity set. If NATS or the upstream isn't reachable at startup it retries
with backoff instead of exiting, but under the worker it must still register
within 15 seconds: the worker kills a launch that misses that window (#1391)
and starts it again only when a later activation needs it, so a slow token
endpoint or upstream handshake can still leave it unavailable. To run it
independently, set the cluster connection env vars and `HARNX_SERVER_SCOPE`
like any other tool server:

```bash
HARNX_NATS_URL=nats://nats:4222 HARNX_NATS_TOKEN=… \
  HARNX_SERVER_SCOPE=shared harnx-mcp-remote \
  --url https://mcp.example.com/mcp --name example \
  --bearer-token "$EXAMPLE_TOKEN"
```

See the [harnx-mcp-remote README](../../crates/harnx-mcp-remote/README.md).

### Per-User Credentials for Remote Tool Servers

A remote MCP server can run in native mode so every user connects their own
account (OAuth or a token) instead of sharing one upstream credential. The
server needs the cluster connection env vars and `HARNX_SERVER_SCOPE` like any
independently deployed tool server, plus its key file:

```bash
# Tool server container (native per-user credential mode)
HARNX_NATS_URL=nats://nats:4222 HARNX_NATS_TOKEN=… \
  HARNX_SERVER_SCOPE=shared harnx-mcp-remote \
  --url https://atlassian.com/…/mcp --name jira \
  --credentials-key-file /etc/harnx/jira-credentials-key.json \
  --auth-methods oauth --oauth-scope offline_access \
  --public-base-url https://harnx.example.com/mcp-remote/ \
  --http-bind 0.0.0.0:8080
```

The public base URL must be routed to the server's HTTP port (an ingress
subpath or a dedicated host), and a hosted deployment must also set
`--trusted-user-header` so the request's user identity is authenticated. The
credential itself never passes through NATS or tool arguments; users enter it
on the connect page. Connection management from any front-end:
`harnx credentials list|connect|disconnect` or the TUI `.credentials`
command. See [Tool Server Credentials](../tool-credentials.md) for details.

## Using Remote Agents

To use an agent via NATS, append `@cluster` to the agent name:

```bash
harnx -a coder@local
```

This works from the CLI, the TUI, and `harnx-serve` (the HTTP API and Web UI).
Over HTTP the `@` in the agent name is percent-encoded, so `sisyphus@shared`
is addressed as `/v1/agents/sisyphus%40shared`; a package-qualified remote
agent combines both, e.g. `/v1/agents/coding%2Fcoder%40shared`. A remote agent
runs its turns on a worker in the target cluster, and a server addressing only
remote agents never starts a local broker or worker.

### Running a front-end as a cluster client

To connect a front-end (`harnx` CLI/TUI or `harnx-serve`) to an existing NATS
cluster instead of self-hosting a local broker and worker, set `HARNX_NATS_SERVER`:

```bash
export HARNX_NATS_SERVER=remote
```

The front-end reads connection settings from `nats_servers/<name>.yaml` (in this
example, `nats_servers/remote.yaml`) and runs as a pure client:

- It does not start a local `nats-server`, worker, or tool servers.
- No local chat model or `clients/` directory is required. The model requirement
  belongs to the worker that runs the agent loop, not to the front-end. When the
  local catalog is empty, `setup_model` logs an informational message and
  proceeds without selecting a model; remote agents resolve their models on the
  target worker. Local named-agent activation fails with a clear error at the
  worker's model guard (`ensure_named_agent_has_model` in
  `nats_worker/daemon_session_exec.rs`).
- Bare agent names (for example, `assistant`) automatically route to that named
  cluster as if addressed as `assistant@remote`.
- Local (`__local__`) agents are unavailable. Addressing a local agent returns
  an error directing you to use `<agent>@<cluster>` or unset `HARNX_NATS_SERVER`.
- When `HARNX_NATS_SERVER` is unset (the default), the front-end self-hosts a
  local broker and worker, ignoring operator `HARNX_NATS_URL` and `HARNX_NATS_TOKEN`
  for `__local__` routing.

Configuration files in `nats_servers/` support `${VAR}` environment variable
expansion. You can pull transport credentials from the environment while
keeping cluster topology in the file:

`nats_servers/remote.yaml`:
```yaml
url: "${HARNX_NATS_URL}"
token: "${HARNX_NATS_TOKEN}"
```

Note that `HARNX_NATS_URL` and `HARNX_NATS_TOKEN` configure transport credentials
for workers, standalone tool servers, or `${VAR}` expansion in cluster configs.
Setting them on a front-end does not join an external cluster on its own; use
`HARNX_NATS_SERVER` with a corresponding `nats_servers/<name>.yaml` file.

- **New Sessions**: Canonical metadata and activity are reserved before the
  first user row is appended. The worker creates a lease only when activated.
- **Resuming Sessions**: Clients attach with an explicit agent and local session ID. Multiple clients can attach to the same session simultaneously (Multiplayer Mode).

Workers load agent identity from canonical metadata on every activation. Named
agents are re-read from disk and then overlaid with persisted session variables
and explicit overrides; inline sessions keep their raw instruction template in
metadata. A client publishing directly to `sessions.{id}.log` must initialize
metadata first. Supported frontends do this through `NatsSession` or the HTTP
session-creation API.

## Agent Catalog (Static Discovery)

To make remote agents discoverable in shell completion and interactive pickers, you can declare them in your cluster configuration.

Add an `agents:` list to `nats_servers/<cluster>.yaml`:

```yaml
url: "nats://nats.example.com:4222"
agents:
  - name: atlas
    description: "Main orchestrator"  # Reserved for future use / stored only
    role: assistant                # Optional: 'assistant' (default) or 'subagent'
  - name: critic
    role: subagent
```

### Discovery Behavior

- **Naming**: Canonical discovery (`--list-agents`) returns `name@cluster`. For example, `name: atlas` in `prod.yaml` surfaces as `atlas@prod`. In cluster-client mode (`HARNX_NATS_SERVER=prod`), assistant listings (`--list-assistant-agents`), TUI pickers/completion, and the Web UI show default-cluster agents as bare names (`atlas`). Agents on other clusters retain their suffix. TUI/CLI assistant discovery omits local and package catalogs in this mode because bare names route to the default cluster.
- **Filtering**:
    - **Shell Completion**: All agents appear in `--list-agents` and tab-completion regardless of role.
    - **Assistant Picker**: Only agents with `role: assistant` (the default) appear in interactive assistant selection menus, including the TUI picker and the Web UI agent list served by `GET /v1/agents?role=assistant`. `subagent` entries are excluded from the picker.
- **Static Config**: This is purely local configuration. Harnx does not perform network calls to discover or list these agents.
