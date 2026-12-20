# Deploying tool servers

[Documentation](../README.md) · [Deploy Harnx on Kubernetes](../kubernetes-deployment.md)

Deploy native tool servers and the Kubernetes sandbox gateway.

## Tool Servers

Harnx native tool servers are long-running processes that connect to NATS as consumers and register themselves in the `harnx_tool_registry` KV bucket. They do not run as per-call stdio processes.

To deploy a tool server in Kubernetes:
1. Provide the same `HARNX_NATS_URL` and `HARNX_NATS_TOKEN` as the workers.
2. Provide the same `HARNX_SERVER_SCOPE=shared`.
3. Do not pass `--manage-servers` on either worker or tool server.

### Stateless tools: harnx-time-tools

Stateless tool servers run cleanly as standalone Deployments:

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: harnx-time-tools
  labels:
    app: harnx-time-tools
spec:
  replicas: 1
  selector:
    matchLabels:
      app: harnx-time-tools
  template:
    metadata:
      labels:
        app: harnx-time-tools
    spec:
      containers:
        - name: time-server
          image: ghcr.io/dobesv/harnx:0.1.0
          command:
            - harnx-time-tools
            - --healthz-addr
            - :8081
            - --metrics-addr
            - :8456
          env:
            - name: HARNX_SERVER_SCOPE
              value: shared
            - name: HARNX_NATS_URL
              value: nats://nats.default.svc.cluster.local:4222
            - name: HARNX_NATS_TOKEN
              valueFrom:
                secretKeyRef:
                  name: harnx-secrets
                  key: nats-token
          ports:
            - containerPort: 8081
              name: healthz
            - containerPort: 8456
              name: metrics
          readinessProbe:
            httpGet:
              path: /healthz
              port: 8081
            initialDelaySeconds: 2
            periodSeconds: 5
```

### GitHub PR tools: harnx-github-pr-tools

`harnx-github-pr-tools` polls GitHub for the pull requests sessions watch and sends them
messages, and serves the read and write pull request tools; see
[GitHub pull request tools](../github-pr-tools.md). Run it as a shared
Deployment. Replicas are safe: they all answer tool calls, and a lease in `harnx_leases`
(`sessions/github-pr-watch-poller/poller/lock`, created with `HARNX_NATS_REPLICAS`
replicas) lets one of them poll at a time. Losing the lease or shutting down stops a poll
in progress (the next holder re-delivers anything it staged), and a replica whose poller
panics restarts it with a back-off of up to 5 minutes.

```yaml
apiVersion: apps/v1
kind: Deployment
metadata:
  name: harnx-github-pr-tools
spec:
  replicas: 1
  selector:
    matchLabels:
      app: harnx-github-pr-tools
  template:
    metadata:
      labels:
        app: harnx-github-pr-tools
    spec:
      containers:
        - name: github-pr-tools
          image: ghcr.io/dobesv/harnx:latest
          command: ["harnx-github-pr-tools"]
          args:
            - --session-cluster=default   # the workers' --cluster
            - --healthz-addr=:8081
            - --metrics-addr=:8456
          env:
            - name: HARNX_SERVER_SCOPE
              value: shared
            - name: HARNX_NATS_URL
              value: nats://nats:4222
            - name: HARNX_NATS_TOKEN
              valueFrom:
                secretKeyRef: { name: harnx-nats, key: token }
            - name: GITHUB_APP_ID
              value: "123456"
            - name: GITHUB_APP_PRIVATE_KEY
              value: /etc/github-app/private-key.pem
            # Optional: share a cache through ghproxy.
            # - name: HARNX_GITHUB_API_URL
            #   value: http://ghproxy
            # With a proxy or GitHub Enterprise Server, set the web origin
            # that artifact attachments are downloaded from:
            # - name: HARNX_GITHUB_WEB_URL
            #   value: https://github.com
          volumeMounts:
            - name: github-app
              mountPath: /etc/github-app
              readOnly: true
          readinessProbe:
            httpGet: { path: /healthz, port: 8081 }
      volumes:
        - name: github-app
          secret:
            secretName: harnx-github-app
```

Set `--session-cluster` (or `HARNX_GITHUB_PR_SESSION_CLUSTER`) to the workers'
`--cluster`; without it, watches from cluster sessions fail with `session_cluster_unset`.
Instead of an App you can set `GH_TOKEN` or `GITHUB_TOKEN` from a secret.

The App installation or fine-grained token needs these repository permissions:

- Pull requests: read and write (read, edit title and description, artifacts);
- Issues: read and write (conversation comments are issue comments);
- Checks: read;
- Commit statuses: read;
- Contents: read (diffs and file lists of private repositories);
- Metadata: read (always granted).

A classic token needs `repo` (or `public_repo` for public repositories only). Without
write access the read and watch tools still work and the write tools fail with
`github_request_failed`.

The credentials are shared by every caller. Session attestation says which session is
calling, not which repositories it may touch, so any session allowed to call the tools can
read, comment on, edit and publish artifacts to every pull request the credentials reach,
as the App or token owner. Limit the installation or token to the repositories agents work
on, and grant the `github_pr` tools only to agents that should write.

Middleware runs in the worker that calls the tool, not in this server. When rolling the
server out to cloud workers, ship the Pantheon package's `tool_servers/github_pr.yaml`
with its `github-pr-attribution` middleware entry, and the
`middleware/github-attribution.py` script it names, to every worker that loads the
`github_pr` tool server. A worker with the tool server but without that entry posts
comments without the attribution footer.

To put [ghproxy](https://github.com/kubernetes-sigs/prow/tree/main/cmd/ghproxy) in front
of GitHub, run it with `--legacy-disable-disk-cache-partitions-by-auth-header=false` and
set `HARNX_GITHUB_API_URL=http://ghproxy`. The proxy sees the App's installation tokens,
so only point the server at a proxy you run.

The NATS user needs:

- the JetStream API to create, read and write the `harnx_pr_watches`,
  `harnx_tool_registry` and `harnx_tool_invocations` KV buckets;
- read and write on `harnx_leases` (session leases are read; the poller lease is written);
- read access to the `harnx_sessions` session metadata;
- subscribe on `harnx.v1.<scope>.tools.<identity>.>` and `harnx.v1.<scope>.tools.control`,
  and publish on reply inboxes and the control subject, as for
  [harnx-review](review.md#nats-permissions);
- for delivery, what a harnx frontend needs to prompt a session: write admission records
  under `sessions/<storage key>/` in `harnx_sessions`, read and append to session logs, and
  publish session activations.
- for `read_pull_request_artifact_attachment`, write access to the `harnx_attachments`
  object store (stream `OBJ_harnx_attachments`): the JetStream API to create and read that
  stream (`$JS.API.STREAM.CREATE.OBJ_harnx_attachments`,
  `$JS.API.STREAM.INFO.OBJ_harnx_attachments` and the matching consumer and message-get
  APIs) and publish on `$O.harnx_attachments.>`. Downloaded files are stored there for the
  calling session, like files from `attachment_create`.

Anything that can call the tools can watch any pull request the server's credentials can
read and have updates sent to its session, and can write to any pull request they can
write to, so only trusted harnx workers should be able to publish on its tool subjects.
There's no webhook receiver to expose.

### Review pages: harnx-review

`harnx-review` registers the `reviews` toolset (GitHub diff review and plan review) like the
servers above and also serves the review web UI, so it needs ingress, GitHub OAuth and a
second hostname for plan attachments. Run it with `--auth-config` and the workers'
`HARNX_SERVER_SCOPE`, on the same NATS broker, account and TLS settings as the workers, but
as its own restricted NATS user rather than with the workers' credentials (a client
certificate mapped to that user works; a shared token can't tell the two apart). See
[Deploying harnx-review](review.md) for the permissions, how to identify its user, worker
setup and a [Kubernetes example](review.md#kubernetes-deployment).

### Filesystem and shell tools: use sandbox gateway

`harnx-fs-tools` and `harnx-bash-tools` are not suitable as standalone container deployments. A standalone container has its own isolated, empty filesystem rather than the repository or project files that agents need to inspect and modify.

For filesystem and shell execution in Kubernetes, deploy `harnx-k8s-sandbox-tools`. It manages isolated agent sandboxes dynamically via Kubernetes Agent Sandboxes. See [Kubernetes Sandbox Tool Gateway](../kubernetes-sandbox-tools.md).

### External MCP servers: harnx-mcp-bridge

To use external Model Context Protocol (MCP) servers that communicate over stdio, run `harnx-mcp-bridge` in a container that installs the external MCP tool. `harnx-mcp-bridge` wraps the stdio process and exposes it as a native tool server on NATS within `HARNX_SERVER_SCOPE`.

Set the bridge container's `HARNX_MCP_MAX_RESULT_BYTES` to change the default
131,072-byte (128 KiB) compact JSON cap per tool result. A `--max-result-bytes` argument
before `--` overrides that environment variable; the minimum is 1,024 bytes:

```yaml
env:
  - name: HARNX_MCP_MAX_RESULT_BYTES
    value: "262144"
```

Oversized originals use the existing session-owned `harnx_attachments` object
store when trusted caller identity is available. Keep that store available and
size its retention for original outputs, not only previews. Contextless calls
(no trusted session, `--call-tool`, or a storage failure) can't retain originals:
they get a bounded preview marked "original not retained" and keep the tool's
own status. See
[bridge result limits](../../crates/harnx-mcp-bridge/README.md#result-limits-and-original-attachments)
and [journal/broker limits](../nats/tool-results.md#oversized-terminal-tool-replies).

---
