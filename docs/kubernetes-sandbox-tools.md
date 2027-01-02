# Kubernetes Sandbox Tool Gateway

`harnx-k8s-sandbox-tools` lets centrally operated Harnx workers run filesystem
and shell tools inside per-workload Kubernetes Agent Sandboxes. It is designed
for the common topology where several agents may work in one sandbox, while a
given session normally stays attached to one sandbox.

The gateway uses the `v1beta1` Sandbox and SandboxClaim APIs served by Agent
Sandbox v1.0.3. Install the core and extensions CRDs; a core-only installation
does not provide SandboxClaims. Agent Sandbox v1 removed the `v1alpha1` APIs.
Create a `SandboxWarmPool` backed by a `SandboxTemplate` with the Harnx MCP
servers before starting the gateway. Set `--sandbox-warm-pool` to that pool's
name; the v1beta1 claim API requires `warmPoolRef` and no longer accepts a
template reference on the claim.

## Architecture

```text
Harnx worker -- native tool request --> harnx-k8s-sandbox-tools
                                           |
                                           | Kubernetes API: create/wake/hibernate
                                           | HTTP MCP: bash (:3002) / fs (:3003)
                                           v
                                    Agent Sandbox pod
                                    +--------------------------------+
                                    | harnx-bash-tools --mcp-http   |
                                    |   port 3002 (/mcp)             |
                                    | harnx-fs-tools --mcp-http     |
                                    |   port 3003 (/mcp)             |
                                    +--------------------------------+
```

Only the central gateway connects to the Harnx NATS cluster. Sandboxes have no
NATS credentials and no Harnx worker or model client. This keeps scheduling,
model configuration, logs, metrics, and session ownership centralized while
putting only the stateful execution boundary in the sandbox.

The gateway is an independently deployed native tool server. Give it and every
worker the same `HARNX_SERVER_SCOPE`, NATS connection variables, and JetStream
replica count as described in [NATS HA deployment](nats/workers.md#independently-deployed-tool-servers).
The process publishes three registrations (`bash`, `fs`, and `sandbox`) and is
ready only after all three are visible.

Leave worker-managed tool servers disabled for this deployment. In particular,
do not also launch a local `bash` or `fs` registration in the shared scope:
duplicate agent-visible names make routing ambiguous and would reintroduce host
filesystem access on the coordinator worker.

## Tools and routing

The gateway preserves the standard Harnx tool names and schemas:

- `bash_exec`, `bash_spawn`, `bash_status`, `bash_wait`,
  `bash_terminate`, `bash_read_exec_log`, and `bash_rollback_file`
- `fs_read`, `fs_write`, `fs_write_attachment`, `fs_edit`, `fs_insert`,
  `fs_re_replace`, `fs_ls`, `fs_grep`, `fs_find`, and `fs_rollback_file`
- `sandbox_connect`, `sandbox_status`, and `sandbox_release`

Every proxied bash/fs schema has an optional `sandbox_id`. Resolution order is:

1. a non-empty explicit `sandbox_id` on that call;
2. the private sandbox binding on the invoking Harnx session; or
3. a recoverable error telling the agent to call `sandbox_connect`.

An explicit override affects one call and does not replace the ambient binding.
An ID-less `sandbox_connect` reuses the sandbox already bound to the invoking
session; if there is no bound sandbox, it creates one. It binds a claim after
successful activation, and also binds it on activation failure unless the claim
is proven absent, so the next connect can resume it. That delayed bind only
applies while the session's binding is still the one the connect observed when
it started: if a concurrent connect has bound another sandbox in the meantime,
the failed connect leaves that binding alone and destroys its own
now-untracked claim instead of leaking it — but only after re-reading the
binding, and never when the bind write's commit status is unknown (there the
claim is left to its TTL; a destroy that fails or times out is logged only).
The destroy runs under a 30-second deadline and the re-read has its own
request bound (~15s), so a degraded metadata store can hold a failed
connect's error for roughly a minute before it returns. The re-read and the
delete are not atomic: a binding can change in the short window between
them, which the TTL eventually reconciles. The binding lives in the
private, versioned `dev.harnx.tool_context` session-metadata extension. It is
excluded from redacted HTTP metadata and model-visible tool arguments.

New sub-agent sessions receive a snapshot of their parent's tool context, so a
delegated implementation or review agent starts in the same sandbox without
having to repeat the ID. Existing child sessions keep their own snapshot if a
parent later connects elsewhere. Several independent sessions can deliberately
bind to the same sandbox.

## Sandbox MCP endpoints

Each sandbox must expose streamable HTTP MCP at path `/mcp` on two ports:
- `harnx-bash-tools --mcp-http` on port 3002, exposing raw tools (`exec`, `spawn`, `wait`, `terminate`, `read_exec_log`, `rollback_file`).
- `harnx-fs-tools --mcp-http --sandbox-transport` on port 3003, exposing raw filesystem tools plus the gateway-only `write_bytes(path, data_base64)` and `read_bytes(path)` transports. Without `--sandbox-transport`, neither is listed or callable.

The gateway compiles tool schemas from its Harnx bash and filesystem crates.
Upgrade the gateway and sandbox image together when those schemas change.

### Attachments

Pods have no NATS access and don't know which session is calling, so the
gateway moves attachments itself:

- `fs_write_attachment` resolves the `cid:` URL in the gateway and sends the
  bytes to the pod's private `write_bytes` tool.
- `fs_create_attachment` reads the file through the pod's private `read_bytes`
  tool, checks the whole reply, then stores the bytes for the calling session.
  The stored bytes, MIME type and digest are the same as the local tool's. If
  the read fails or the reply is malformed or too large, the call returns a
  recoverable error and stores nothing.

Both tools handle files up to 100 MiB, and `fs_create_attachment` may take up to
10 minutes, as it may locally. The pod applies its own path rules, so only files
under `/workspace` can be attached with the configuration below. To attach a
command's output, write it under `/workspace/.harnx-attachment-staging/`, which
is outside every repository checkout. Nothing cleans that directory up while the
pod lives.

RMCP traces whole messages, file contents included. A pod started with
`--sandbox-transport` and the gateway therefore leave every `rmcp` record out of
their logs and OTLP exports, at any `HARNX_LOG_LEVEL` and `HARNX_LOG_FILTER`.

### Rollout and sandbox configuration

Attachments route through the central gateway to the pod's private `write_bytes` and `read_bytes` tools. Because the sandbox launch configuration lives in an external infrastructure repository, follow these rollout steps:

1. **Rollout order**: Roll sandbox pods with `--sandbox-transport` first, then deploy the gateway with this release. A pod that already had the flag still needs the new image, because older images have no `read_bytes`. The reverse order is also safe: if an updated gateway routes `fs_write_attachment` or `fs_create_attachment` to a pod that has not yet rolled, the call fails cleanly with a recoverable error:
   ```text
   sandbox fs server does not support write_bytes; enable --sandbox-transport (HARNX_FS_SANDBOX_TRANSPORT=1) for harnx-fs-tools in the sandbox image
   sandbox fs server does not support read_bytes, so nothing was stored; update harnx-fs-tools in the sandbox image and start it with --sandbox-transport (HARNX_FS_SANDBOX_TRANSPORT=1)
   ```
   No data is corrupted or partially written, and requests succeed once the pods roll. The refusal doesn't close the gateway's connection to the pod, so other filesystem calls running at the same time aren't interrupted.

   **NATS permissions**: If the gateway's NATS account is restricted, grant it write access to the attachment store before you deploy the new gateway. `fs_create_attachment` makes the gateway publish to `$O.harnx_attachments.>` and `$JS.API.STREAM.CREATE.OBJ_harnx_attachments`. [Kubernetes tool deployment](deployment/tools.md#filesystem-and-shell-tools-use-sandbox-gateway) lists the full set. Without these grants `fs_create_attachment` fails and the other tools keep working. Pods need no NATS permissions.

2. **Update launch arguments or environment**: Update the sandbox pod definition or launcher script in your infrastructure repository to start `harnx-fs-tools` with `--sandbox-transport`, or set `HARNX_FS_SANDBOX_TRANSPORT=1`. For example:
   ```sh
   harnx-fs-tools --mcp-http --sandbox-transport --allow-rwx /workspace
   ```
   `--sandbox-transport` (or `HARNX_FS_SANDBOX_TRANSPORT=1`) works only with `--mcp-http`; startup rejects it in NATS-hosted and MCP stdio modes. This flag exposes the pod-private `write_bytes` and `read_bytes` tools and raises that server's MCP HTTP request body limit to 140,858,712 bytes ≈ 134.3 MiB (base64 of the 100 MiB file cap plus 1 MiB envelope). The gateway accepts replies of the same size, but only from the filesystem port (`--fs-mcp-port`); replies from the bash server stay limited to 16 MiB. Proxies between the gateway and pod must permit request and response bodies of this size. Other tool servers retain their default 4 MiB request limits. Do not add NATS credentials or network access to the pod; the gateway resolves attachments centrally.

3. **Roll existing pods**: Running sandbox pods keep their existing startup commands until replaced. Terminate or drain existing warm-pool pods so new pods start with the updated flags.

4. **Memory expectations**: Transfers of the maximum 100 MiB attachment size produce a base64 payload of 139,810,136 bytes ≈ 133.3 MiB (≈140 MB). On the gateway, encoding peaks at ~233 MiB (100 MiB raw + ~133 MiB base64). Raw bytes are dropped before serializing into the JSON-RPC request body (another ~133 MiB), giving a lower-bound estimate of ~267 MiB per in-flight call (HTTP and JSON buffering may add more). The pod similarly holds the request body plus decoded bytes while decoding before dropping the base64 string to write.

   `fs_create_attachment` needs about as much in both places. With a 100 MiB file, peak resident memory rose about 270 MiB over idle on the gateway and on the pod (release builds on Linux), and both returned to near idle after the call. Smaller files need proportionally less.

   Nothing limits how many transfers run at once, so each concurrent call adds its own peak. Set the gateway's memory limit to its usual use plus about 300 MiB for each 100 MiB transfer you expect to overlap; four at once need about 1.2 GiB. Sandbox pods with 30 GB of RAM have plenty of room.

5. **Verification**:
   - Inspect the pod's `/mcp` endpoint (`tools/list` over HTTP) to verify that `write_bytes` and `read_bytes` are present in the list before routing agent traffic.
   - Test by running `fs_write_attachment` and `fs_create_attachment` from an agent session.

### Adding gateway-private pod tools

`write_bytes` and `read_bytes` are the templates for a tool the gateway can call
inside a pod that agents must never see:

- Keep the tool out of `builtin_tool_specs()`
  (`crates/harnx-fs-tools/src/toolset.rs`). The gateway builds every public
  `fs_*` schema from those specs, so anything listed there becomes
  agent-visible. The pod toolset lists and dispatches the private tool only
  when its opt-in flag is set (`--sandbox-transport`).
- `McpToolsetAdapter::dispatch_call_tool`
  (`crates/harnx-toolset-server/src/mcp.rs`) rejects any tool name missing from
  `toolset.tools()` with INVALID_PARAMS `unknown tool: <name>`. The gateway
  recognizes a pod without the private tool from that preserved typed error
  (protocol code plus exact message, see `pod_lacks_tool` in
  `crates/harnx-k8s-sandbox-tools/src/toolsets.rs`) and maps
  it to recoverable rollout guidance — no `tools/list` round-trip, no retry.
- Select gateway-side translation by backend identity
  (`proxy::Backend::Fs` in `toolsets/proxy.rs`), not by registered toolset
  name: `--fs-name` can rename the public toolset, or assign the name `fs` to
  the bash backend.
- Reject private fields on the public schema (`deny_unknown_fields` on the
  shared params struct), so agent-supplied `data_base64` never reaches the
  gateway's translation.
- Treat the pod's reply as untrusted. Check its shape and decoded size before
  acting on it, and bound any error text passed on to the agent (pod `isError`
  text is cut at 2000 characters in `attachment_create.rs`). When the caller
  requests execution context, `checked_execution_context` parses it as
  `ExecutionContextObservation`, clears `provenance`, caps the serialized size
  at 64 KiB, and drops invalid or oversized values instead of failing the call.
  RMCP's parse errors and serde's messages quote the input, so replace them with
  fixed text when the reply can hold file contents (`transport_failure` in
  `crates/harnx-k8s-sandbox-tools/src/toolsets/attachment_create.rs` and
  `decode_payload` in `crates/harnx-fs-tools/src/server/sandbox_transport.rs`;
  errors from other proxied tools still carry RMCP's text).

Run the sandbox container with `/workspace` as its working directory. Pass `--allow-rwx /workspace` and `--no-sandbox` to `harnx-bash-tools`. Disabling the bash process sandbox here is intentional only when the Kubernetes pod is itself the security boundary. The filesystem server remains limited to `/workspace` via `--allow-rwx /workspace`.

Configure the central gateway's connection ports using the CLI flags `--bash-mcp-port` (env `BASH_MCP_PORT`, default `3002`) and `--fs-mcp-port` (env `FS_MCP_PORT`, default `3003`). The two must differ: the gateway refuses to start when they're equal, because the larger reply limit belongs to the filesystem port alone.

Agent-visible tool names remain prefixed (`bash_exec`, `fs_read`), auto-prefixed by the runtime layer from the NATS server name. The gateway connects to each server's `/mcp` endpoint and invokes the corresponding raw tool name.

The gateway forwards Harnx execution-context capability metadata through MCP, so repository/branch observations made inside the sandbox still update the central session picker. W3C trace context is forwarded as well. Cancellation is sent to the in-sandbox MCP request without closing unrelated concurrent calls. The gateway retains one stateful MCP session per `(sandbox_id, endpoint)` tuple so process handles from `bash_spawn` remain valid for later `bash_wait`, log, and terminate calls. Sessions are replaced when the pod IP changes and closed on `sandbox_release`. On a protocol error, only `INVALID_PARAMS` keeps the shared session open (on both ports; see `request_was_refused` in `crates/harnx-k8s-sandbox-tools/src/mcp.rs`). Other protocol error codes close it, because RMCP's client reports an expired session as `INTERNAL_ERROR`.

## High-availability deployment

Run multiple gateway replicas in an active/active topology behind a
`RollingUpdate` deployment strategy. The gateway Deployment manifest lives in
your infrastructure repository. Set `terminationGracePeriodSeconds` to at least
the 10-second handler-drain budget so terminating pods finish in-flight work.

Precondition: active/active serving requires the two native HTTP MCP servers
in the sandbox. Because each server maintains independent in-sandbox state per
endpoint, independent gateway replicas route to the same sandbox processes
without requiring central proxy state.

Serving routes through NATS:

- **Active/active serving**: Replicas join the same NATS queue group for their
  tool subjects (`bash`, `fs`, `sandbox`). NATS load-balances requests across
  healthy replicas. Follower replicas report ready to Kubernetes independently
  of leader election and actively serve traffic.
- **Graceful rollout without dropped calls**: On graceful shutdown (such as a
  rolling deployment), the terminating replica marks its readiness probe
  unready, drains its NATS queue subscription (`drain()` and `flush()`), and
  immediately leaves the queue group. New calls route to surviving siblings. The
  terminating replica finishes dispatching buffered requests and waits for
  in-flight handlers to complete within the 10-second drain budget.
- **HA registration preservation**: `RegistrationShutdown::Expire` is the
  default for all tool servers, not an HA opt-in. The gateway's explicit setting
  selects the same default. Terminating replicas leave the shared registration
  key in the `harnx_tool_registry` KV bucket so a rolling pod does not unregister
  tools while siblings are actively serving. Surviving replicas refresh the key
  every 30 seconds. When all replicas stop, discovery can remain stale for up to
  90 seconds after the final refresh, until the bucket TTL removes the key.
  Process shutdown does not mean the shared toolset has been removed.
- **Idle watcher election**: Exactly one idle watcher per namespace is elected
  via a NATS lease (`harnx_leases` bucket, key
  `sessions/k8s-sandbox-idle-watcher/{namespace}/lock`, 30s TTL, 10s renew).
  Standbys retry acquisition every 5 seconds (with up to 2 seconds jitter) and
  promote automatically when the leader shuts down or loses its lease. Graceful
  shutdown explicitly releases the lease so a standby promotes immediately. If
  a leader loses its lease mid-scan, it cancels the in-flight scan loop.

### High-availability limitations

- **Ungraceful crashes**: An ungraceful pod crash (such as `SIGKILL` or a node
  failure) loses calls currently in flight on that pod. These surface to the
  worker as transport errors or timeouts. The worker does not retry
  automatically. New calls route to surviving replicas.
- **Deferred lifecycle race**: A narrow race between the idle watcher's
  scale-to-zero patch and an incoming activation request remains possible
  (pre-existing from before leader election). Closing this race requires
  optimistic concurrency preconditions on `resourceVersion`, tracked in
  issue #2037.
- **Sandbox pod restarts**: Gateway restarts and rollouts do not terminate
  in-flight background processes in the sandbox, but a restart of the sandbox
  pod itself still terminates in-flight background processes.

## Lifecycle behavior

`sandbox_connect` resolves the sandbox in order: an explicit non-empty
`sandbox_id` argument wins; otherwise it reuses the sandbox bound to the
invoking session, creating a `SandboxClaim` from the configured warm pool only
when no valid binding exists. A stored binding with an unknown version or blank
ID is treated as unusable and replaced by the next connect. Malformed binding
metadata still errors rather than silently creating a duplicate. When the bound
sandbox's claim has expired or been deleted in Kubernetes, an ID-less connect
disconnects it, creates a replacement, and rebinds the session to the new
sandbox instead of failing. A newly created claim whose activation fails for an
error other than not-found is still bound, so the next connect resumes it rather
than creating another claim. If the claim is proven absent, it is not bound; if
a concurrent connect replaced the session's binding first, the delayed bind is
skipped and the untracked claim is destroyed instead of leaked — but only after
re-reading the binding, and never when the bind write's commit status is
unknown (there the claim is left to its TTL; a destroy that fails or times out
is logged only). An
explicit `sandbox_id` that no longer exists still fails with `sandbox not found`,
and transient, timeout, auth, or cancellation errors never trigger a replacement.
If a bound sandbox never becomes usable, escape it with `sandbox_release`
(`destroy: true`, which clears the matching binding) or attach elsewhere with
`sandbox_connect` and an explicit `sandbox_id`. The claim name is derived from
the Harnx tool-call ID, so a redelivered creation request converges on the same
claim. Optional `repos` are
cloned through the bash server's `exec` tool after the sandbox is ready; each
result reports its path, checked-out branch, or an error. Clone destinations must be below
`/workspace`, and authentication/network-shaped failures are retried up to
three times.

Before every proxied bash/fs call, the gateway:

1. loads the claim and best-effort extends a nearly expired shutdown time;
2. updates the last-activity annotation so an in-flight wake is not mistaken for idle;
3. changes a suspended backing `Sandbox` to `spec.operatingMode: Running`;
4. waits for the claim's `Ready=True` condition, sending keep-alive activity updates every 60 seconds while polling so slow starts stay protected;
5. re-wakes the sandbox up to 2 recovery attempts (3 wakes total) if the idle watcher suspends it again during readiness, failing fast if suspensions continue;
6. updates the last-activity annotation once ready; and
7. resolves the sandbox pod IP.

`sandbox_status` is observational: it neither wakes the sandbox, extends its
TTL, nor updates activity. With `timeout_secs`, it polls until ready, deleted,
hibernated, a recognized terminal error, or timeout.

`sandbox_release` defaults to hibernating (`spec.operatingMode: Suspended`) while retaining
storage and TTL. `destroy: true` deletes the claim and its storage according to
the claim's `Delete` shutdown policy, and clears a matching ambient binding.

The elected idle watcher replica scans claims in the namespace every 15
minutes by default and hibernates running sandboxes whose last activity is older
than 15 minutes. A two-minute creation grace period prevents it from racing new
claims. Hibernation also closes the gateway's pooled MCP session for that
sandbox. Standby replicas do not run the scan loop while the lease is held.

## Gateway configuration

All flags have environment-variable equivalents:

| Flag | Environment | Default |
| --- | --- | --- |
| `--sandbox-namespace` | `SANDBOX_NAMESPACE` | `agent-sandboxes` |
| `--sandbox-warm-pool` | `SANDBOX_WARM_POOL` | `formative-buildbox` |
| `--default-ttl-minutes` | `DEFAULT_TTL_MINUTES` | `4320` (72 hours) |
| `--sandbox-scan-interval-minutes` | `SANDBOX_SCAN_INTERVAL_MINUTES` | `15` |
| `--idle-timeout-minutes` | `IDLE_TIMEOUT_MINUTES` | `15` |
| `--auto-extend-threshold-hours` | `AUTO_EXTEND_THRESHOLD_HOURS` | `48` |
| `--auto-extend-ttl-hours` | `AUTO_EXTEND_TTL_HOURS` | `72` |
| `--k8s-request-timeout-secs` | `K8S_REQUEST_TIMEOUT_SECS` | `30` |
| `--k8s-operation-timeout-secs` | `K8S_OPERATION_TIMEOUT_SECS` | `60` |
| `--mcp-pre-dispatch-timeout-secs` | `MCP_PRE_DISPATCH_TIMEOUT_SECS` | `30` |
| `--mcp-response-timeout-secs` | `MCP_RESPONSE_TIMEOUT_SECS` | `90000` (25 hours; `0` disables) |
| `--retry-backoff-base-ms` | `RETRY_BACKOFF_BASE_MS` | `250` |
| `--retry-backoff-cap-ms` | `RETRY_BACKOFF_CAP_MS` | `10000` |
| `--retry-max-attempts` | `RETRY_MAX_ATTEMPTS` | `5` (includes initial attempt) |
| `--bash-mcp-port` | `BASH_MCP_PORT` | `3002` |
| `--fs-mcp-port` | `FS_MCP_PORT` | `3003` |
| `--bash-name` | `BASH_TOOLSET_NAME` | `bash` |
| `--fs-name` | `FS_TOOLSET_NAME` | `fs` |
| `--sandbox-name` | `SANDBOX_TOOLSET_NAME` | `sandbox` |

The three name options let multiple gateways or local tool servers register in
the same scope without sharing NATS queue groups. For example,
`--bash-name review` exposes `review_exec` instead of `bash_exec`. Changing a
registered proxy name does not change its upstream: bash calls still go to the
in-sandbox bash MCP port, and filesystem calls still go to the filesystem MCP
port.

The binary also accepts the shared `--metrics-addr` / `HARNX_METRICS_ADDR` and
`--healthz-addr` / `HARNX_HEALTHZ_ADDR` options. In addition to the standard
tool metrics it emits:

- `harnx_sandbox_wakes_total`
- `harnx_sandbox_hibernations_total{reason="release|idle"}`
- `harnx_sandbox_gateway_operation_total{boundary,operation,outcome}`, where
  `outcome` is `success`, `timeout`, `cancelled`, `transport_error`,
  `permanent_error`, `retry_exhausted`, or `sandbox_error`
- `harnx_sandbox_gateway_retries_total{boundary,operation,reason}`

Gateway metrics don't include sandbox IDs, endpoints, or command text.

## Kubernetes permissions

Use a namespaced service account. The gateway does not use pod exec and needs
no pod permissions:

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: harnx-k8s-sandbox-tools
  namespace: agent-sandboxes
rules:
  - apiGroups: ["extensions.agents.x-k8s.io"]
    resources: ["sandboxclaims"]
    verbs: ["create", "get", "list", "patch", "delete"]
  - apiGroups: ["agents.x-k8s.io"]
    resources: ["sandboxes"]
    verbs: ["get", "patch"]
```

If the Deployment and sandboxes use different namespaces, bind this Role to
the gateway service account with a `RoleBinding` in `agent-sandboxes`.

## Network and credential boundary

NetworkPolicy should allow gateway egress to the Kubernetes API, central NATS,
telemetry endpoints, and sandbox pods on TCP 3002 and TCP 3003. Sandbox ingress
on TCP 3002 and TCP 3003 should accept only the gateway pod selector/namespace.
Sandbox egress may allow source control, package registries, and approved
proxies, but does not need central NATS. Do not mount NATS tokens,
model-provider credentials, or the gateway service-account token into sandbox
pods.

The sandbox ID is a routing hint, not an authorization credential. NATS account
permissions, gateway Kubernetes RBAC, namespace isolation, and NetworkPolicy
remain the security boundary.

## Failure and retry semantics

Each Kubernetes request has a 30-second default deadline, including response
body decoding. Composite `get` and `list` operations also have a 60-second
budget, so a list containing many claims can't multiply the per-request limit
without bound. Activation, pod-IP, status, and idle-watcher waits poll
concurrently with their cancellation token and deadline.

The gateway classifies Kubernetes validation and authorization responses (400,
401, 403, and 422) as permanent and fails without retrying. Request timeout,
429, and server responses are transient. A claim lookup returning 404 means the
claim is absent, while other missing-resource cases remain errors. Create
`AlreadyExists` and delete-not-found converge on the intended state. Transient
retries use bounded exponential full jitter, honor Kubernetes
`retryAfterSeconds`, and stop at the configured attempt or operation budget.
The configured attempt count includes the initial request.

MCP retries have one owner: the MCP caller retries transient connection failures
before dispatch. It never automatically replays a tool call after submission,
because a transport failure doesn't show whether a bash or filesystem mutation
already ran. Slot-lock acquisition, connection establishment, and request
submission share the short pre-dispatch budget. MCP `isError: true` results are
returned unchanged for the agent to inspect and are counted as `sandbox_error`.

The MCP response budget defaults to 25 hours so it doesn't shorten
`bash_exec`'s documented 24-hour foreground default. Setting the response
budget to `0` disables it. When the budget expires, the gateway sends a bounded
best-effort `notifications/cancelled` and drops this request's response waiter.
A late reply is ignored. The call itself comes back as a recoverable
`DeadlineExceeded` tool error, which the agent can read and act on. This timeout
is **not proof that sandbox execution stopped**, and nothing reports back that it
did. If the turn was interrupted rather than merely timed out, the call is
answered a different way: wind-up writes it a placeholder result, and a worker
that resumes re-sends the cancel from the invocation journal, which is
idempotent. Cancellation doesn't invalidate the shared MCP session or kill the
sandbox, so other calls continue on the same connection.

Permanent handler errors remain recoverable tool results when the agent can
correct its request. Transport lifecycle death and result serialization are
fatal because the stateful bridge can't safely continue. A failed stateful MCP
connection is discarded before a later agent-directed retry establishes a new
session.
