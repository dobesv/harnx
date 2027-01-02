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
            - --webhook-addr=0.0.0.0:8090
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
            - name: HARNX_GITHUB_PR_WEBHOOK_SECRET
              valueFrom:
                secretKeyRef: { name: harnx-github-webhook, key: secret }
            # Optional: share a cache through ghproxy.
            # - name: HARNX_GITHUB_API_URL
            #   value: http://ghproxy
            # With a proxy or GitHub Enterprise Server, set the web origin
            # that artifact attachments are downloaded from:
            # - name: HARNX_GITHUB_WEB_URL
            #   value: https://github.com
          ports:
            - containerPort: 8090
              name: webhook
            - containerPort: 8081
              name: healthz
            - containerPort: 8456
              name: metrics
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
---
apiVersion: v1
kind: Service
metadata:
  name: harnx-github-pr-tools
spec:
  selector:
    app: harnx-github-pr-tools
  ports:
    - name: webhook
      port: 8090
      targetPort: webhook
---
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: harnx-github-pr-tools-webhook
  annotations:
    # ingress-nginx defaults to 1m; the webhook receiver accepts up to 5 MiB.
    nginx.ingress.kubernetes.io/proxy-body-size: "5m"
spec:
  # Public HTTPS ingress so GitHub can deliver webhooks (not an internal class like nginx-internal).
  ingressClassName: nginx
  tls:
    - hosts: [github-webhooks.example.com]
      secretName: github-webhooks-example-com-tls
  rules:
    - host: github-webhooks.example.com
      http:
        paths:
          - path: /github/webhook
            pathType: Exact
            backend:
              service:
                name: harnx-github-pr-tools
                port:
                  name: webhook
```

Set `--session-cluster` (or `HARNX_GITHUB_PR_SESSION_CLUSTER`) to the workers'
`--cluster`; without it, watches from cluster sessions fail with `session_cluster_unset`.
Instead of an App you can set `GH_TOKEN` or `GITHUB_TOKEN` from a secret.

The webhook receiver is optional; omit `--webhook-addr`, `HARNX_GITHUB_PR_WEBHOOK_SECRET`,
the `webhook` port, and the `Service` and `Ingress` above to run polling-only. When
enabled:

- **Startup requirements:** `--webhook-addr` (or `HARNX_GITHUB_PR_WEBHOOK_ADDR`) takes a
  full `HOST:PORT` such as `0.0.0.0:8090` (`:PORT` shorthand is not accepted), and requires
  both a non-empty `HARNX_GITHUB_PR_WEBHOOK_SECRET` (environment-only; there is no CLI
  flag) and configured GitHub credentials, or startup fails before spawning the poller.
  Without an address, `HARNX_GITHUB_PR_WEBHOOK_SECRET` and
  `HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS` are ignored.
- **Replicas:** every replica starts the webhook listener whether or not it holds the
  poller lease, and marks matching watches in the shared `harnx_pr_watches` KV bucket.
- **Public HTTPS Ingress:** use a public ingress class (not an internal class such as
  `nginx-internal` used by `harnx-review`) so GitHub can reach
  `https://github-webhooks.example.com/github/webhook`, route `/github/webhook` with
  `pathType: Exact` to the `webhook` port, and set the body-size annotation to at least
  `5m` (5 MiB; the receiver returns `413` above 5 MiB, while `ingress-nginx` defaults to
  `1m`). Keep `healthz` and `metrics` off the `Service` and public `Ingress`.
- **GitHub settings:** configure a repo, org, or App webhook with content type
  `application/json` and the same secret; see
  [Webhooks (optional, cluster)](../github-pr-tools.md#webhooks-optional-cluster) for which
  events to subscribe and best-effort timing.
- **Secret:** create the `harnx-github-webhook` Secret before applying the Deployment,
  with no trailing newline in the value (for example
  `kubectl create secret generic harnx-github-webhook --from-literal=secret="$SECRET"`).
  The secret is read once at startup, so after rotating it update GitHub and the Secret
  together and restart the Deployment; deliveries signed with the other secret get `401`
  until both sides agree.
- **Network policy:** only the ingress controller needs to reach port `8090`. If the
  namespace uses NetworkPolicies, allow ingress to the `webhook` port from the ingress
  controller's namespace only.
- **Limits:** the receiver handles at most 32 request bodies at once (`503` beyond that)
  and answers `503` if one takes longer than 8 seconds, below GitHub's 10-second delivery
  timeout (usually the KV store stalling; it's logged at WARN with the delivery id).
  GitHub doesn't retry failed deliveries on its own; polling covers them. The receiver
  doesn't cap open connections or slow header reads, so it relies on the ingress for
  those and on the NetworkPolicy above to keep anything else off the port.
- **GitHub API load:** every matching delivery schedules a poll of that pull request.
  `check_run` and `check_suite` events can be frequent on busy repositories, so expect
  more polls than with polling alone. Deliveries inside the settle window coalesce; raise
  `HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS` or drop those events from the subscription to
  cut the load.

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
When `--webhook-addr` is set, only `POST /github/webhook` is served on that port; every
request is checked against `HARNX_GITHUB_PR_WEBHOOK_SECRET` (`X-Hub-Signature-256`) before
any watch is read, and deliveries only move existing watches' `next_poll_at` forward
without reading or rendering untrusted payload text.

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

Where `harnx-fs-tools` does run against a broker with restricted accounts, such as on a
workstation or VM, its `create_attachment` tool needs write access beyond what the other
file tools use. Let its user subscribe to `_INBOX.>` for replies and publish on:

| Subject | Used for |
| --- | --- |
| `$O.harnx_attachments.>` | The file's chunks and metadata |
| `$JS.API.STREAM.INFO.OBJ_harnx_attachments` | Opening the object store |
| `$JS.API.STREAM.MSG.GET.OBJ_harnx_attachments`, `$JS.API.DIRECT.GET.OBJ_harnx_attachments.>` | Looking for an earlier copy of the file |
| `$JS.API.STREAM.CREATE.OBJ_harnx_attachments` | Creating the object store. Every call tries this first, even when it exists |

`harnx-k8s-sandbox-tools` stores files for `fs_create_attachment` in the same way, so its
user needs these grants too. Sandbox pods need none.

These grants cover the whole object store, not one session's files. Whoever holds the
credential can read and overwrite the attachments of every session.

The rest are optional:

- `$JS.API.STREAM.INFO.KV_harnx_sessions`, `$JS.API.STREAM.MSG.GET.KV_harnx_sessions` and
  `$KV.harnx_sessions.*` together let the tool record that the session is active. It needs
  all three, and the `harnx_sessions` bucket must already exist: these grants don't let the
  tool create it. They aren't limited to activity records:
  - `STREAM.MSG.GET` can read every record in the bucket, including all sessions'
    metadata, even if you leave out the write grant.
  - `$KV.harnx_sessions.*` can overwrite every record. NATS can't grant the activity
    records alone: the keys look like `sessions/<storage key>/activity` and
    `sessions/<storage key>/meta`, with no dots for a wildcard to match between.

  For least privilege leave out all three. The file is still stored, but the server logs a
  warning and attaching a file doesn't count as session activity.
- `$JS.API.STREAM.PURGE.OBJ_harnx_attachments` lets the tool clear an older version's
  chunks when it replaces one, for example after `nats object del` left a deletion record.
  The cleanup is best-effort: if it fails, the old chunks can stay in the store. The grant
  can also purge any or all attachments in the store.
- `$JS.API.STREAM.UPDATE.OBJ_harnx_attachments` lets the tool raise the replica count of an
  existing object store when `HARNX_NATS_REPLICAS` is higher. The grant allows any change to
  the store's configuration. If the update fails, the server logs a warning and uses the
  store as it is.

NATS doesn't answer a refused request, so a missing grant shows up as a delay in the calls
that would have used it. With the client's default timeouts, a test against a single local
server measured these:

| Missing | Extra time |
| --- | --- |
| All three session grants | 20 seconds |
| Only `$KV.harnx_sessions.*` | 5 seconds |
| `STREAM.CREATE`, on an existing store | 10 seconds |
| `STREAM.MSG.GET` on the object store | 15 seconds |
| `DIRECT.GET`, when the file isn't already stored | 10 seconds |
| `STREAM.PURGE`, when there's an older version to clear | 10 seconds |
| `STREAM.UPDATE`, when the replica count should be raised | 10 seconds |

The file was stored in each of these cases. The session delays repeat on every call,
because only a successful update is remembered: after one, the server doesn't update that
session again for an hour.

`HARNX_NATS_REPLICAS` is the replica count for an object store the tool creates. For an
existing store with fewer replicas, the tool tries to raise it as described above. It never
lowers the count.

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
