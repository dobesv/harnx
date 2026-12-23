# NATS setup and observability

[Documentation](../README.md) · [High-Availability Deployment (NATS Mode)](../nats-ha.md)

Stand up NATS, configure connections and TLS, and monitor the cluster.

## Architecture Overview

Harnx NATS mode decouples the execution of an agent from the user interface:

- **Clients**: The TUI and CLI processes that post user messages and render events. They do not execute tools.
- **NATS Cluster**: The central nervous system. Uses JetStream for a durable session log and Key-Value (KV) for leader election (leases).
- **Workers**: Daemon processes that execute the agent loop. Persistent-cluster
  workers compete for activations. Local workers are frontend-owned and receive
  targeted activations. In both cases, only one worker holds a session lease at
  a time.

## Prerequisites

- **NATS Server 2.15+**: Requires JetStream and Key-Value support. New sessions
  keep their logs in streams shared by an agent's sessions of the same day,
  which need 2.15 on every server of the cluster. On 2.11 to 2.14 harnx still
  runs, logs a warning once per process and keeps creating a stream per
  session; a later release removes that fallback. See
  [Upgrading to shared session streams](storage.md#upgrading-to-shared-session-streams).
- **Configuration**: A NATS cluster configuration file in your `nats_servers/` directory.

## Standing up NATS

For development, a single NATS server with JetStream is sufficient:

```bash
nats-server -js
```

For production HA, run a NATS cluster with at least 3 nodes and set `replicas: 3`
in the cluster's `nats_servers/<cluster_key>.yaml` (see the production example
below) so the resources harnx creates survive losing a node.

## Configuration

Harnx looks for NATS cluster definitions in `nats_servers/<cluster_key>.yaml`. The filename (stem) is used as the cluster key.

### Example: Development (Plaintext)
`nats_servers/local.yaml`:
```yaml
url: "nats://localhost:4222"
```

### Example: Production (Token + TLS)
`nats_servers/prod.yaml`:
```yaml
url: "nats://nats.example.com:4222"
token: "${NATS_TOKEN}"
user_id: "cluster-owner" # Optional default owner for new sessions on this cluster
replicas: 3   # JetStream replica count for resources harnx creates; defaults to 1
tls: true
tls_cert: "/etc/harnx/client-cert.pem"
tls_key: "/etc/harnx/client-key.pem"
tls_ca: "/etc/harnx/nats-ca.pem" # Optional: private CA for the broker; works with a client cert
```
Restart `harnx-serve` after replacing the TLS files in place: serve keeps one NATS client per cluster and builds its TLS config once. A changed `url`, token, user or password takes effect at the next connect, but the old connection stays open until serve restarts.

*Note: Environment variable expansion `${ENV_VAR}` is supported in all fields.*

### Broker login

A cluster config logs in with a token, or with a user and password:

```yaml
url: "nats://nats.example.com:4222"
user: "harnx_worker"
password: "${NATS_PASSWORD}"
```

`user` is the NATS user, which decides what the broker lets the connection do.
It has nothing to do with `user_id`, the owner of new sessions. Set `user` and
`password` together: one without the other is an error.

Credentials in the URL work too: `nats://user:password@host` is a user and
password, and `nats://token@host` is a token. Percent-encode characters that
mean something in a URL, such as `@`, `/`, `:` and `%`; harnx refuses a URL it
can't read them from. The separate settings need no encoding, so prefer them
for generated passwords.

A setting wins over the URL: `user` and `password`, as a pair, over a user and
password in the URL, and `token` over a token in the URL. A config with both a
token and a user sends both, and the broker checks the one it is set up for.

Workers and tool servers take the same settings from `HARNX_NATS_USER`,
`HARNX_NATS_PASSWORD`, `HARNX_NATS_TOKEN` and `HARNX_NATS_URL`, with the same
rules. Harnx leaves the credentials out when it prints a broker's URL. The
certificate in `tls_cert` and `tls_key` is a login as well, on a broker that
maps certificates to users.

### Session User Identity

Each NATS cluster config can declare a default `user_id` string for sessions created on that cluster:

```yaml
user_id: "shared-cluster-user"
```

When a new session's metadata is first created on the cluster, this value serves as the cluster-level default. Request identity (from `harnx-serve`) and nonblank explicit or inherited initializer values take precedence over the cluster default. Sub-agents and handoff-created sessions inherit the source's `user_id` unless its inheritance flag is disabled; absent or blank inherited identities fall back to destination defaults. If `user_id` is omitted or empty in the cluster configuration, session creation falls back to the global `user_id` setting. Identity values are opaque strings recorded once at session creation and cannot be overwritten. Note that `nats_servers/__local__.yaml` ignores `user_id` because `__local__` is a reserved dynamic broker identity.

## Observability

### Logs
Workers emit structured logs for:
- Lease acquisition, renewal, and loss.
- Fenced-write rejections.
- Session activation and failover.

### Metrics
Harnx tracks internal counters (exported to logs and future metrics endpoints):
- `active_sessions_per_worker`: Current active loops.
- `lease_acquisitions` / `lease_losses`: Lease churn.
- `lease_reclaims`: Leases taken back from a stale holder — one provably
  dead on this host, or one whose age on the broker's clock is strictly
  past three effective TTLs.
  Internal only, not exported; the exported signal for a reclaim is
  `harnx_nats_operations_total{op="lease_reclaim",outcome="ok"}` plus the
  info log line; lost-CAS attempts have `outcome="error"`.
- `fenced_writes_rejected`: Safety triggers.
- `interrupt_errors_synthesized`: Data points on failover impact.

See [Prometheus metrics](../metrics.md) for the exported metric families. To look
into an interruption, read the session log: the `Cancel` entry and the
`ToolResults` that answers its orphaned calls are the whole record of what
happened and when.

### Tracing
Workers participate in OpenTelemetry distributed tracing when `OTEL_EXPORTER_OTLP_ENDPOINT` is set. Trace context propagates across process boundaries over NATS message headers for sub-agent activations and tool executions. See [OpenTelemetry Tracing](../tracing.md).

## TLS Support Note
Harnx supports TLS and mTLS for NATS connections, over both the TCP protocol
(`nats://`, `tls://`) and WebSocket (`ws://`, `wss://`). Token authentication,
config-based TLS and the WebSocket transport are verified; automated PKI-backed
integration tests for live TLS handshakes are ongoing, so the mTLS handshake
itself is exercised by configuration rather than end to end.

Harnx builds the rustls config for these connections itself. Leaving it to
async-nats resolves rustls' process-default crypto provider, which this
workspace makes ambiguous by linking both `ring` and `aws-lc-rs` — that
resolution panics. One case is deliberately not covered: a `nats://` URL with
no TLS settings, pointed at a server that demands TLS in its INFO. Say
`tls: true` (or use `tls://`) for such a cluster.

Config-based TLS (`tls`/`tls_cert`/`tls_key`/`tls_ca` in `nats_servers/<cluster>.yaml`)
covers the client and worker session connection. It does **not** cover tool
discovery — see
[Independently Deployed Tool Servers](workers.md#independently-deployed-tool-servers)
for the separate `HARNX_NATS_TLS*` env vars that connection needs.
