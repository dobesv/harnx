# Kubernetes architecture and diagnostics

[Documentation](../README.md) · [Deploy Harnx on Kubernetes](../kubernetes-deployment.md)

Check prerequisites, NATS routing, ingress, versions, and startup diagnostics.

## Architecture

```text
Browser / API client
        |
        v
  [harnx-serve] (HTTP UI :8000, embeddings/rerank API)
        |
        v
  [NATS JetStream] (session state, work queues, tool registry)
        ^
        | leases sessions & executes turns
  [harnx-worker] (scalable pool, --cluster prod)
        |
        v calls via NATS
  [tool servers] (harnx-time-tools, harnx-k8s-sandbox-tools, etc.)
```

`harnx-serve` does not run LLM loops. Instead, it accepts client requests and coordinates with NATS JetStream. One or more `harnx-worker` pods lease active sessions over NATS and execute agent turns. Workers call tool servers that register themselves as NATS consumers in a shared scope.

`harnx-slack-gateway` is another front-end next to `harnx-serve`, for direct messages in Slack. It has no HTTP address for users: it opens connections to Slack and to NATS. See [Deploying the Slack gateway](slack-gateway.md).

---

## Prerequisites

- **NATS 2.15+ with JetStream enabled** (mandatory). Harnx relies on JetStream key-value buckets, work-queue streams, and object stores. New sessions keep their logs in streams shared by an agent's sessions of the same day, which need 2.15 on every server of the cluster. On 2.11 to 2.14 harnx still runs, logs a warning once per process and keeps creating a stream per session; a later release removes that fallback. Before upgrading a cluster that already runs harnx, follow [Upgrading to shared session streams](../nats/storage.md#upgrading-to-shared-session-streams).
- **Configuration directory (`HARNX_CONFIG_DIR`)**: Contains `config.yaml`, plus subdirectories `clients/`, `agents/`, `tool_servers/`, and `nats_servers/` (e.g., `nats_servers/prod.yaml`). Typically mounted into pods via a ConfigMap.
- **Secrets (`HARNX_ENV_FILE` or environment variables)**: Model provider API keys (such as `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`), mounted from Kubernetes Secrets.
- **Container images**:
  - `ghcr.io/dobesv/harnx:<version>`: All-in-one image containing workspace binaries and baked Web UI static assets.
  - `ghcr.io/dobesv/harnx-web-assets:<version>`: Minimal OCI image (`FROM scratch`) containing only the Web UI bundle at `/web-assets`.

---

## NATS Connection Configuration

All Harnx components communicate over NATS. Workers and standalone tool servers connect directly using `HARNX_NATS_URL` and `HARNX_NATS_TOKEN` from their environment, or `HARNX_NATS_USER` and `HARNX_NATS_PASSWORD` on a broker that names its users (see [Broker login](../nats/setup.md#broker-login)). Front-ends (`harnx-serve`) connect as cluster clients by setting `HARNX_NATS_SERVER=<name>` (`harnx-slack-gateway`: `--cluster <name>`) pointing to a cluster definition under `nats_servers/<name>.yaml`, which can expand `${HARNX_NATS_URL}` and `${HARNX_NATS_TOKEN}`. For high-availability JetStream clusters, set `HARNX_NATS_REPLICAS=3`.

For TLS or mTLS clusters, set the corresponding TLS environment variables:
- `HARNX_NATS_TLS=true`
- `HARNX_NATS_TLS_CA=/etc/harnx/certs/ca.crt`
- `HARNX_NATS_TLS_CERT=/etc/harnx/certs/tls.crt`
- `HARNX_NATS_TLS_KEY=/etc/harnx/certs/tls.key`

`HARNX_NATS_URL` also accepts `ws://` and `wss://`, which is what reaches a
broker behind an HTTP load balancer such as an mTLS-gated AWS ALB. Peers the
broker advertises are ignored on those schemes, since they address the cluster
directly; `HARNX_NATS_IGNORE_DISCOVERED_SERVERS` overrides that either way. See
[NATS HA deployment](../nats-ha.md) for the broker-side listener and health-check
configuration.

Harnx automatically creates the required JetStream streams and KV buckets on connect. See [NATS HA deployment](../nats-ha.md) for cluster topology and stream replication settings.

---

## Startup Diagnostics

When `harnx-serve` starts, it validates the resolved web assets directory before binding the HTTP listener.

If the directory does not exist or does not contain `index.html`, `harnx-serve` logs an actionable warning:

```text
Web assets unavailable at '<path>': directory is missing or does not contain index.html; set HARNX_WEB_ASSETS, pass --web-assets, or run `cargo xtask install`
```

The server continues running to serve API endpoints (`/v1/embeddings`, `/v1/rerank`), but requests to the Web UI return `404 Not Found`.

If you see this warning in your pod logs:
1. **Baked image path:** Ensure the container image was not overridden with a custom binary-only build.
2. **Image volume path:** Verify that the `image` volume is mounted at the exact path configured in `HARNX_WEB_ASSETS` (for example, `/web-assets`), and that `volumeMounts[].mountPath` matches.
3. **Image reference:** Verify that the image volume references `ghcr.io/dobesv/harnx-web-assets:<version>` and that the image was pulled successfully.

---

## Version Pinning

Always pin `ghcr.io/dobesv/harnx-web-assets` to the **exact same release `<version>` tag** as `ghcr.io/dobesv/harnx`.

Both images are published by the same release workflow from git release tags (`harnx/v<version>`). Stable releases publish both `<version>` and `:latest` tags.

Avoid `:latest` in production:
- The Web UI interacts directly with `harnx-serve` HTTP routes and payload schemas.
- Version mismatches between frontend assets and backend APIs can lead to silent errors or UI drift.
- Because both images share release versioning, upgrading is a coordinated one-line change across image tags.

## A2A backends behind ingress

A2A replicas sharing NATS do not require sticky routing. Follow
[A2A replica operations](../a2a-operations.md) before scaling: configure service
permissions, provision finite non-evicting task events and size retention for your
workload. Drain admitted old turns before stopping old writers; don't mix ownership
implementations. Runtime readers must understand `admission_closed` before its
writers are enabled. Keep exports configured until unresolved work settles.

Lease-TTL recovery is eventual, with no fixed failover SLO during NATS outages.
Interrupted work isn't replayed and completed tool side effects aren't rolled back.
Ingress disconnect is not task cancellation. Preserve the existing trusted-user
header handling and disable SSE buffering. R3/deployment fanout capacity must be
measured separately from the R1 regression probes documented in the operations guide.

Configure each A2A container with separate application, healthz and metrics ports.
This container-spec fragment assumes the `reviewer` export and `production` NATS
cluster are present in its mounted harnx configuration:

```yaml
containers:
  - name: harnx-a2a-server
    image: ghcr.io/dobesv/harnx:<version>
    command: [harnx-a2a-server]
    args:
      - --agent
      - reviewer
      - --cluster
      - production
      - --host
      - 0.0.0.0
      - --port
      - "3020"
      - --healthz-addr
      - :8081
      - --metrics-addr
      - :8456
    ports:
      - name: a2a
        containerPort: 3020
      - name: healthz
        containerPort: 8081
      - name: metrics
        containerPort: 8456
    readinessProbe:
      httpGet:
        path: /healthz
        port: healthz
      periodSeconds: 5
      timeoutSeconds: 2
```

Route the ingress/Service to `a2a` (`3020`), not `healthz` or `metrics`. Allow the
kubelet to reach `8081` and Prometheus to scrape `8456/metrics`, but don't expose
these unauthenticated operational listeners through public ingress.

Readiness returns `503` until bootstrap and the A2A bind succeed, then `200`.
SIGTERM/Ctrl-C switches it back to `503` before runner shutdown and HTTP drain.
It doesn't continuously check NATS or worker capacity. Don't use this readiness
endpoint as a liveness probe, or Kubernetes could restart a healthy process during
startup or shutdown. Choose `terminationGracePeriodSeconds` for your workload's
drain needs; A2A doesn't inherit `harnx-serve`'s 25-second drain ceiling. Readiness
isn't proof that admitted tasks have settled; follow the [upgrade/drain procedure](timing-rollout.md)
before replacing old writers.
