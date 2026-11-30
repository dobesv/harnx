# A2A setup, endpoints, and observability

[Documentation](../../../docs/README.md) · [harnx-a2a-server](../README.md)

Start the server, select exported agents, and configure logs or metrics.

## Overview

Use `harnx-a2a-server` when you want external A2A clients—such as Atlassian Forge Jira remote agents (`rovo:agentConnector`), the `a2a-python` SDK, Google ADK, `a2a-inspector`, or LangGraph—to invoke harnx agents.

Each exported agent gets its own JSON-RPC endpoint and Agent Cards under `/agents/{name}`. Incoming requests create or resume durable, NATS-backed harnx sessions. The server handles task supervision, event streaming, deduplication, and session-scoped task persistence.

## CLI Flags and Options

```text
Usage: harnx-a2a-server [OPTIONS] --agent <SPEC>
```

| Flag | Default | Description |
|---|---|---|
| `--host <HOST>` | `127.0.0.1` | HTTP bind host. Set explicitly (for example, `0.0.0.0`) when listening behind a reverse proxy or container gateway. |
| `--port <PORT>` | `3020` | HTTP bind port. Distinct from toolset ports (3000–3007) and MCP HTTP (3010). |
| `--agent <SPEC>` | *(required)* | Agent export specification: bare `name` or `alias=name`. Repeatable, comma-separated. Environment variable `HARNX_A2A_AGENTS`. Specifying CLI flags replaces `HARNX_A2A_AGENTS`. There is no default "expose all" mode; at least one agent is required. |
| `--healthz-addr <ADDR>` | disabled | Optional readiness listener at `/healthz` (`IP:PORT` or `:PORT`); environment variable `HARNX_HEALTHZ_ADDR`. CLI takes precedence. |
| `--metrics-addr <ADDR>` | disabled | Optional Prometheus listener at `/metrics` (`IP:PORT` or `:PORT`); exports HTTP request metrics and recovery, pending-age and sweep diagnostics. CLI only, no environment variable fallback. |
| `--cluster <CLUSTER>` | none | Target NATS cluster name for shared workers. |
| `--config-dir <PATH>` | `HARNX_CONFIG_DIR` | Path to the harnx configuration directory containing `config.yaml`. |
| `--access-rules <PATH>` | `<config dir>/access.yaml` if present | Access rules file, also set by `HARNX_ACCESS_RULES`. Requires `--user-id-header` when rules are enabled. |
| `--public-base-url <URL>` | none | Base URL used in Agent Card interface URLs (for example, `https://agents.example.com`). If omitted, inferred from `X-Forwarded-*` or `Host` headers. |
| `--user-id-header <NAME>` | none | Trusted identity source: bare header name, `header:NAME` (opaque), `header-csv:NAME` (first list item), `cookie:NAME`, `forge-fit`, or `bearer-claim:CLAIM` (repeatable, first present source wins). Bare `forge-fit` is the Forge token source, not a header name. Without verification flags, bearer sources operate in decode-only mode. Empty or invalid values fail closed. Enables user isolation mode. |
| `--group-header <NAME>` | none | Trusted group header spec: `header:NAME`/bare `NAME` for an opaque item per field, `header-csv:NAME` for quoted comma lists (repeatable, all items contribute). |
| `--role-header <NAME>` | none | Trusted role header spec (same syntax as `--group-header`; repeatable, all items contribute). |
| `--bearer-jwks-url <URL>` | none | Verify bearer identity sources against this JWKS URL. Requires `--bearer-issuer` and `--bearer-audience`; off by default. |
| `--bearer-issuer <ISSUER>` | none | Expected bearer token issuer (requires `--bearer-jwks-url` and `--bearer-audience`). |
| `--bearer-audience <AUDIENCE>` | none | Expected bearer token audience (requires `--bearer-jwks-url` and `--bearer-issuer`). Pinning audience is essential because all Forge apps share signing keys. |
| `--max-data-part-bytes <BYTES>` | `65536` | Maximum combined byte budget for rendered data and inline text/JSON file parts per message. Over-limit requests return an invalid params error. |

### Export Specifications and Startup Validation

Pass agent exports using `--agent <SPEC>`. For example:

```sh
harnx-a2a-server \
  --agent reviewer \
  --agent jira=team/triage \
  --user-id-header X-User-Id
```

- **Explicit exports only**: Wildcards (`*`, `?`, glob characters) are rejected.
- **Agent validation**: Every exported agent must exist in local agent markdown or builtin configuration at startup. Unknown agents cause startup failure.
- **Lookup key uniqueness**: Any collision across export lookup keys fails startup immediately.

## Readiness and metrics ports

```sh
harnx-a2a-server --agent reviewer --host 0.0.0.0 --port 3020 \
  --healthz-addr :8081 --metrics-addr :8456
curl -i http://127.0.0.1:8081/healthz
curl http://127.0.0.1:8456/metrics
```

A2A traffic uses port `3020` by default. Readiness and metrics are opt-in,
independent listeners; `8081` and `8456` are example ports, not defaults. Don't
reuse the application port or put both optional listeners on the same port.
Blank hosts bind `0.0.0.0`. Restrict readiness and metrics to your probe/scraper
network; they don't use A2A authentication or access rules.

`GET /healthz` returns an empty `503 Service Unavailable` until agent validation,
NATS/JetStream connection, coordination provisioning, backend initialization and
the A2A listener bind succeed, then an empty `200 OK`. SIGTERM or Ctrl-C flips it
back to `503` before runners are aborted/drained and HTTP shutdown finishes. This
is startup/shutdown readiness, not a continuous check of broker or worker health.
Use it for a Kubernetes readiness probe, not a liveness probe.

`GET /metrics` serves Prometheus text, including HTTP request counts and durations
with bounded route-template labels, plus A2A recovery diagnostics. Metrics use
`--metrics-addr` only, matching `harnx-serve` and `harnx-worker`; they don't read
`HARNX_METRICS_ADDR`. See [operations](../../../docs/a2a-operations.md#listeners-and-readiness)
and [Kubernetes deployment](../../../docs/deployment/overview.md#a2a-backends-behind-ingress).

## Request logging

Each handled A2A request emits one `info` event on the tracing target
`harnx_a2a_server::requests` when it finishes. Streaming requests log at stream
EOF or drop, not when the handler returns the SSE response. Agent Card fetches
(including the legacy alias), identity rejections, hidden exports and compatibility
rejections are included.

To see only request records, in JSON with separate structured fields:

```sh
HARNX_LOG_LEVEL=info \
HARNX_LOG_FILTER=harnx_a2a_server::requests \
HARNX_LOG_FORMAT=json \
harnx-a2a-server --agent jira=team/triage
```

The server uses the shared `HARNX_LOG_LEVEL`, `HARNX_LOG_FILTER` (target prefix)
and `HARNX_LOG_FORMAT` settings. `RUST_LOG` is a fallback for a **bare level** only,
not per-target directives. When no `HARNX_LOG_*` setting is present, an ignored
non-bare `RUST_LOG` value produces one startup warning without echoing its value.
`HARNX_LOG_FILTER` matches one target prefix, so you can isolate request records
but not exclude them while keeping other logs — there's no negation or
per-target directive syntax. Logs go to stderr. A2A tracing JSON events store
structured values under `fields` rather than embedding them in `message`.

| Field | Meaning |
| --- | --- |
| `export` | Public export name, even when addressed through another lookup key |
| `method` | Canonical `SendMessage`, `SendStreamingMessage`, `GetTask`, `SubscribeToTask`, `CancelTask`, `ListTasks`, `AgentCard`, or an optional protocol method |
| `task_id`, `context_id` | IDs from the request or returned task/events, when available |
| `message_id` | Incoming message ID for sends |
| `state` | Returned/latest delivered task state, for example `Working`, `Completed`, `InputRequired` |
| `error_code`, `error_message` | A2A error, including mapped task-not-found (`-32001`), busy (`-32000`) and invalid-params errors |
| `duration_ms` | Elapsed milliseconds through unary completion or stream end/drop |
| `events_sent` | Stream events yielded to the SSE codec, including snapshots and error envelopes; excludes keepalive comments |
| `end_reason` | Stream end classification (below) |
| `tasks_returned` | Number of tasks in a successful `ListTasks` page (no single task state applies) |
| `http_status` | HTTP status for discovery and pre-dispatch rejections |

Clients should use opaque, non-sensitive IDs: IDs are logged as sent (up to
256 characters plus `…`), so treat info correlation logs as operational data.
Error messages for unsupported media types, unsupported
A2A versions and non-cancelable tasks omit echoed client values. Wire responses
are unchanged.

Stream end reasons are `terminal` (completed, canceled, failed or rejected),
`interrupted` (input/auth required), `client_disconnect` (dropped before a response
boundary), and `server_shutdown` (backend abort). `error` records a setup,
rejection or delivery error; pre-stream rejections have `events_sent=0`.
`stream_closed` means the source ended without a response boundary.
`events_sent` counts events handed to the transport, not client acknowledgements.
Disconnecting doesn't cancel the underlying task. Shutdown abort closes open
streams so they don't hold graceful shutdown indefinitely.

Request records never contain message parts, prompt/response text or bearer
tokens. Resolved `user_id` is emitted only by a separate `debug` event on the same
target (`A2A caller resolved`). It can contain a Forge account DN; enable
`HARNX_LOG_LEVEL=debug` only when needed and protect those logs as personal data.

**Coverage gap:** JSON-RPC parse, invalid-envelope, parameter-decoding and
method-not-found errors generated inside the external `a2a_server_lf` router
don't reach our handler and aren't recorded here. Requests to unknown export
names or paths aren't request records either. HTTP metrics still count these
responses. Our identity/access and compatibility rejections log only protocol
metadata; unrecognized methods in those rejections are labeled `Unknown`.

## Endpoints and Name Resolution

For each exported agent, the server exposes endpoints rooted under `/agents/{name}`:

| Method | Path | Description |
|---|---|---|
| `GET` | `/agents/{name}/.well-known/agent-card.json` | A2A 1.0 Agent Card |
| `GET` | `/agents/{name}/.well-known/agent.json` | Legacy 0.3 Agent Card alias (returns identical 1.0 card payload) |
| `POST` | `/agents/{name}` or `/agents/{name}/` | A2A JSON-RPC 2.0 endpoint (unary and SSE streaming) |

### Name Forms

An agent can be addressed by three URL segment forms:

1. **Explicit alias**: The alias given on the CLI (for example, `--agent jira=team/triage` exposes `/agents/jira`).
2. **Sanitized package form (`pkg__agent`)**: Slashes in package-qualified names are sanitized to double underscores (for example, `team/triage` is exposed as `/agents/team__triage`).
3. **Percent-encoded form (`pkg%2Fagent`)**: Decoded by the router (for example, `/agents/team%2Ftriage`).

**Public URLs never contain `%2F`**: In generated Agent Cards, `supportedInterfaces[].url` always uses the explicit alias if configured, or the sanitized `pkg__agent` form. Reverse proxies never receive `%2F` from public cards.

Agent Cards are public when access rules are disabled. With access rules enabled, cards require a trusted user identity and return HTTP 404 for hidden agents.

## Limitations

- **Non-modal surfaces not rendered**: A2A supports modal A2UI forms that suspend execution via `TASK_STATE_INPUT_REQUIRED`. It does not render or accept actions for non-modal user-audience surfaces (`ToolResult.user_surfaces`). A2A has no out-of-band user channel: task messages are model-facing turn inputs (which would leak user surfaces to model text), and `TASK_STATE_INPUT_REQUIRED` is turn-suspending by design. Non-modal surfaces are excluded from the A2A stream, allowing the task to run uninterrupted. Users can inspect and act on published surfaces using the Web UI, TUI, or CLI (`harnx surface list|act`) for the same session.
- **Multi-replica routing**: Shared admission, ownership, cancellation and streaming work through any backend without sticky sessions. Drain old turns and exclude mixed writers when upgrading; deploy runtime readers before `admission_closed` writers. See [operations](../../../docs/a2a-operations.md). Recovery is eventual and TTL-based, not a fixed failover SLO. Interrupted work is never replayed and tool side effects aren't rolled back.
- **No push notifications**: Push notification methods (`CreateTaskPushNotificationConfig`, etc.) return `PushNotificationNotSupportedError` (`-32003`). `capabilities.pushNotifications` is set to `false`.
- **Anonymous mode lacks isolation**: When `--user-id-header` is not configured, all requests operate as a single anonymous principal. Any client reaching the endpoint can access or resume sessions.
- **A2A 0.3 compatibility is input-only**: The server accepts 0.3 method names, legacy `blocking`, and relaxed enum names on incoming requests, but always responds with canonical A2A 1.0 wire payloads. Full 0.3 wire responses are not supported.
- **ListTasks requires contextId**: Unscoped listing across all tasks is disabled. `ListTasks` requires a non-empty `contextId` and lists only tasks within that authorized session.
- **A2A TCK waivers**: The TCK workflow is gating, with 16 known failures listed individually in [`scripts/a2a-tck/waivers.toml`](../../../scripts/a2a-tck/waivers.toml). Strict pytest xfail markers keep these tests running and report their reasons. Any unwaived failure, unexpected pass (`XPASS(strict)`), or waiver matching no collected test fails the job. When a test is fixed, remove its `[[waiver]]` entry and rerun `scripts/run-a2a-tck.sh`; see the [waiver guide](../../../scripts/a2a-tck/README.md) for categories and scope.
- **protoc required at build time**: The underlying `a2a-pb` crate compiles protocol buffer schemas during the build. While release builds and CI can use vendored binaries, environments with non-executable cargo home directories require a system compiler via `PROTOC=/usr/bin/protoc`.
