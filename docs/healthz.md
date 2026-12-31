# Health & Readiness Endpoint

Harnx provides an opt-in `/healthz` HTTP endpoint for Kubernetes readiness probes and load-balancer health checks across long-running workspace binaries.

## Overview

Readiness checks are **off by default**. When `--healthz-addr` (or `HARNX_HEALTHZ_ADDR` where supported) is unset, no HTTP listener starts and process behavior remains unchanged.

When enabled, each binary starts a dedicated HTTP listener on the specified port and serves `GET /healthz`. The endpoint returns:

- `200 OK` when the process is ready to serve traffic.
- `503 Service Unavailable` while the process is starting up or shutting down.

The response returns only HTTP status codes with no response body. The healthz listener runs independently of Prometheus metrics (`docs/metrics.md`), OpenTelemetry tracing (`docs/tracing.md`), and main application transports.

## Configuration & Environment Variables

You can enable the healthz listener using either the CLI flag or an environment variable fallback:

- `--healthz-addr <ADDR>`: Available as a CLI argument on all 20 in-scope binaries. Accepts `IP:PORT` or `:PORT`. Passing a blank host (e.g. `--healthz-addr :8081`) binds `0.0.0.0`, allowing scrapers or Kubernetes probes to reach the endpoint. Passing `127.0.0.1:8081` restricts the listener to loopback.
- `HARNX_HEALTHZ_ADDR`: Environment variable fallback honored by `harnx-a2a-server`, `harnx-slack-gateway` and shared-entrypoint binaries: `harnx-attachment-tools`, `harnx-bash-tools`, `harnx-fs-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-grep-tools`, `harnx-k8s-sandbox-tools`, `harnx-time-tools`, `harnx-claude-hook-tools`, `harnx-github-pr-tools`, `harnx-plans-tools` (non-HTTP mode), `harnx-mcp-remote`, and `harnx-mcp-bridge`. If both the CLI flag and environment variable are set, the CLI flag takes precedence.

## Binary Coverage

Healthz support is available across 20 long-running binaries:

- **Core runtime & proxies**: `harnx-serve`, `harnx-worker`, `harnx-a2a-server`, `harnx-slack-gateway`, `harnx-aws-creds`, `harnx-k8s-creds`, `harnx-proxy-auth`
- **Tool servers**: `harnx-attachment-tools`, `harnx-bash-tools`, `harnx-fs-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-grep-tools`, `harnx-k8s-sandbox-tools`, `harnx-plans-tools`, `harnx-time-tools`, `harnx-claude-hook-tools`, `harnx-github-pr-tools`
- **MCP bridges & servers**: `harnx-mcp-bridge`, `harnx-mcp-remote`

`--healthz-addr` is supported as a CLI flag across all 20 binaries.

## Readiness Semantics & Lifecycle

Readiness is tracked per process and transitions from `503` to `200` once initialization completes:

- **HTTP servers** (`harnx-serve`, `harnx-aws-creds`, `harnx-k8s-creds`, `harnx-proxy-auth`, `harnx-plans-tools` HTTP mode): Become ready as soon as their HTTP listener binds.
- **NATS-consumer servers** (`harnx-attachment-tools`, `harnx-bash-tools`, `harnx-fs-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-grep-tools`, `harnx-k8s-sandbox-tools`, `harnx-time-tools`, `harnx-claude-hook-tools`, `harnx-github-pr-tools`): Become ready after NATS subscriptions connect and initial queue requests are flushed. The Kubernetes sandbox gateway waits until all three of its toolset registrations are visible.
- **A2A server** (`harnx-a2a-server`): Becomes ready only after agent validation, NATS/JetStream connection, coordination provisioning, backend initialization and the A2A listener bind succeed. This tracks startup/shutdown, not ongoing broker health or worker capacity. Example ports are `3020` for A2A, `8081` for healthz and `8456` for metrics; the optional listeners have no default ports.
- **Slack gateway** (`harnx-slack-gateway`): Ready while NATS is connected and at least one connection to Slack is up. Unlike the others it goes back to `503` when either is lost, and it reconnects by itself, so use a `readinessProbe` only.
- **Worker daemon** (`harnx-worker`): Becomes ready once NATS worker services and activation streams are live.
- **`harnx-mcp-remote`**: In its default shared NATS mode, and in native mode, it is a NATS-consumer server and becomes ready after its NATS subscriptions connect. Shared mode connects to the upstream and lists its tools first, so it is not ready before the upstream answers. While NATS or the upstream is unavailable it keeps retrying (1-second backoff doubling to 60 seconds) and stays `503` the whole time; the pod is Running but not Ready. Point only a `readinessProbe` at `/healthz` for this server, never a `livenessProbe`, or the kubelet restarts it while it waits. A Deployment rollout still waits for readiness and can hit `progressDeadlineSeconds` if the upstream stays down. With `--mcp-stdio` it becomes ready once the stdio transport starts, before the upstream is contacted.
- **Stdio MCP bridge** (`harnx-mcp-bridge`): Becomes ready once its transport setup finishes.

### Shutdown Behavior

When a process initiates shutdown, binaries with shutdown hooks transition `/healthz` back to `503 Service Unavailable` before draining in-flight work. This signals Kubernetes ingress controllers and service meshes to de-register the pod before traffic stops.

Two binaries (`harnx-aws-creds` and `harnx-k8s-creds`) operate as ready-only services by design and do not flip back to `503` on shutdown.

`harnx-worker` transitions `/healthz` to `503 Service Unavailable` on SIGTERM or Ctrl+C and performs a failover shutdown: it releases its session lease and NAKs the activation so a replacement worker resumes execution immediately from the session journal.

#### Graceful SIGTERM Shutdown by Binary Class

- **HTTP and AG-UI servers (`harnx-serve`)**: Readiness flips to `503`. The server stops accepting new connections. In-flight HTTP requests complete within the grace window. Active AG-UI and SSE client streams close over an independent random 1–20s jitter window (each stream calls `finalize_open_lifecycles()` and emits `RUN_ERROR` to settle client UIs without cancelling backend worker turns). Backend turns running in the worker continue undisturbed. The process exits under a configurable drain ceiling (`--drain-timeout-seconds`, default 25s).
- **Worker daemon (`harnx-worker`)**: Readiness flips to `503`. The daemon stops pulling activations and NAKs unstarted activations. In-flight local LLM and tool waits abort without writing a durable `Cancel` entry to the session log. The worker releases the session lease (revision-conditional against active renewal) and immediately NAKs the activation (`Nak(None)`), allowing a replacement worker to claim the lease and resume immediately from the journal. After a bounded client flush, the process exits under an internal ~25s ceiling (`WORKER_SHUTDOWN_TIMEOUT`).
- **A2A server (`harnx-a2a-server`)**: Readiness flips to `503` on SIGTERM or Ctrl-C before aborting/draining runners and finishing HTTP shutdown. This isn't proof that admitted tasks have settled and doesn't add a drain ceiling; follow [A2A operations](a2a-operations.md#upgrade-and-rollback-without-mixed-writers) when replacing writers.
- **Slack gateway (`harnx-slack-gateway`)**: Readiness flips to `503`. The gateway closes its connections to Slack, lets running work finish and hands its threads over to other replicas, all in under 25s. See [Readiness and shutdown](deployment/slack-gateway.md#readiness-and-shutdown).
- **Tool servers**: Deregister from discovery or NATS, then drain in-flight invocations up to their drain timeout.

#### Deployment Guidance

Configure Kubernetes `terminationGracePeriodSeconds` larger than the binary drain ceiling so the process finishes cleanup before the container runtime sends `SIGKILL`. For binaries using the default 25s drain ceiling (`harnx-serve` and `harnx-worker`) and for `harnx-slack-gateway`, set `terminationGracePeriodSeconds` to at least 30s (e.g. 35s to provide headroom for container runtime operations).

## Distinction from Prometheus Metrics

While both listeners use HTTP, they serve distinct operational purposes:

| Feature | Readiness (`/healthz`) | Prometheus Metrics (`/metrics`) |
| --- | --- | --- |
| **Purpose** | Traffic routing & pod readiness | Telemetry & performance monitoring |
| **Default Path** | `/healthz` | `/metrics` |
| **CLI Flag** | `--healthz-addr` | `--metrics-addr` |
| **Env Var** | `HARNX_HEALTHZ_ADDR` | `HARNX_METRICS_ADDR` on selected binaries only; not `harnx-a2a-server` or `harnx-slack-gateway` |
| **Response Format** | Status code (`200` or `503`), no body | Prometheus text format exposition |

Do not configure `--healthz-addr` and `--metrics-addr` to use the same port, as each feature runs a dedicated listener.

## Runnable Examples

### Local Testing with Curl

Start `harnx-serve` with a healthz listener on port `8081`:

```bash
harnx-serve --healthz-addr 127.0.0.1:8081
```

Query the endpoint:

```bash
curl -i http://127.0.0.1:8081/healthz
```

Output when ready:

```text
HTTP/1.1 200 OK
content-length: 0
```

### Kubernetes Readiness Probe

Add a `readinessProbe` to your pod manifest:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: harnx-serve
spec:
  template:
    spec:
      terminationGracePeriodSeconds: 35
      containers:
        - name: harnx-serve
          image: harnx-serve:latest
          args:
            - "--healthz-addr"
            - ":8081"
          ports:
            - containerPort: 8081
              name: healthz
          readinessProbe:
            httpGet:
              path: /healthz
              port: 8081
            initialDelaySeconds: 2
            periodSeconds: 5
            failureThreshold: 3
```
