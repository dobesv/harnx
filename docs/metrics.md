# Prometheus Metrics

Harnx provides an opt-in, pull-based Prometheus `/metrics` HTTP endpoint across long-running workspace binaries.

## Overview

Metrics collection is **off by default**. When `--metrics-addr` (or `HARNX_METRICS_ADDR` where supported) is unset, no HTTP listener starts, no metrics recorder is installed, and process behavior remains unchanged.

When enabled, each binary runs a dedicated HTTP listener on the requested port and serves metrics at `/metrics`. This listener runs independently of the binary's main transport, whether the binary communicates via NATS, stdio, Hyper, Axum, or Hudsucker.

Prometheus metrics operate independently from OpenTelemetry distributed tracing (`docs/tracing.md`) and standard application logging (`HARNX_LOG_LEVEL`).

## Configuration & Environment Variables

You can enable metrics using either the CLI flag or an environment variable fallback:

- `--metrics-addr <ADDR>`: CLI flag available on most binaries. Accepts `IP:PORT` or `:PORT`. Passing a blank host (e.g. `--metrics-addr :8456`) binds `0.0.0.0`, allowing scrapers from other containers or Kubernetes pods to reach the endpoint. Passing `127.0.0.1:9109` restricts the listener to loopback.
- `HARNX_METRICS_ADDR`: Environment variable fallback honored by shared-entrypoint binaries: `harnx-attachment-tools`, `harnx-bash-tools`, `harnx-fs-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-grep-tools`, `harnx-k8s-sandbox-tools`, `harnx-time-tools`, `harnx-claude-hook-tools`, `harnx-github-pr-tools`, `harnx-plans-tools` (non-HTTP mode), `harnx-mcp-remote`, and `harnx-mcp-bridge`. If both the CLI flag and environment variable are set, the CLI flag takes precedence.

`harnx-a2a-server`, like `harnx-serve`, `harnx-worker` and `harnx-slack-gateway`, uses the shared `MetricsFlags` CLI option without an environment variable fallback. Pass `--metrics-addr :8456` explicitly. A2A HTTP request counts and durations use bounded outer route templates such as `/agents/{name}` and `/agents/{name}/{*path}`, never export names or task IDs. Its application (`3020`), readiness (`8081` in examples) and metrics (`8456` in examples) listeners use separate ports; see [A2A operations](a2a-operations.md#listeners-and-readiness).

## Binary Coverage

Metrics support is implemented across 20 long-running binaries:

- **Core runtime & proxies**: `harnx-serve`, `harnx-worker`, `harnx-a2a-server`, `harnx-slack-gateway`, `harnx-aws-creds`, `harnx-k8s-creds`, `harnx-proxy-auth`
- **Tool servers**: `harnx-attachment-tools`, `harnx-bash-tools`, `harnx-fs-tools`, `harnx-exa-tools`, `harnx-fetch-tools`, `harnx-grep-tools`, `harnx-k8s-sandbox-tools`, `harnx-plans-tools`, `harnx-time-tools`, `harnx-claude-hook-tools`, `harnx-github-pr-tools`
- **MCP bridges & servers**: `harnx-mcp-bridge`, `harnx-mcp-remote`

**Out of scope (unchanged)**:
- `harnx` (interactive TUI/CLI)
- `harnx-pkg` (package manager)
- Short-lived sandbox helpers (`harnx-sandbox-exec`, `harnx-sandbox-run`)
- Utility binaries (`harnx_tty_probe`)

## Metric Families

All exported metrics use the `harnx_` prefix.

| Metric Name | Type | Labels | Description | Binaries |
|-------------|------|--------|-------------|----------|
| `harnx_llm_tokens_total` | Counter | `agent`, `client`, `provider`, `model`, `type` | Chat-completion token count (`type` is `input`, `output`, `cache_read`, `cache_write`, or deprecated alias `cached`). | `harnx-worker` |
| `harnx_llm_cost_dollars` | Gauge | `agent`, `client`, `provider`, `model` | Cumulative estimated LLM cost in USD. Monotonically increases over process lifetime. | `harnx-worker` |
| `harnx_llm_unpriced_calls_total` | Counter | `agent`, `client`, `provider`, `model` | Chat-completion calls with nonzero token usage whose cost could not be computed because the model is missing a required price (e.g. `cache_read_price` for cached tokens). Counted instead of silently dropping the call's spend signal. | `harnx-worker` |
| `harnx_http_requests_total` | Counter | `method`, `route`, `status` | HTTP request count. `route` uses template patterns or static names. | HTTP servers (`harnx-serve`, `harnx-a2a-server`, `aws-creds`, `k8s-creds`, `proxy-auth`, rmcp `--mcp-http` servers) |
| `harnx_http_request_duration_seconds` | Histogram | `method`, `route` | HTTP request latency histogram (buckets: 0.005s to 10s). | HTTP servers |
| `harnx_tool_calls_total` | Counter | `tool`, `status` | Tool execution count (`status` is `ok` or `error`). | Tool & MCP servers |
| `harnx_tool_call_duration_seconds` | Histogram | `tool` | Tool execution duration histogram. | Tool & MCP servers |
| `harnx_github_pr_requests_total` | Counter | `class` | GitHub REST responses by result: `200` (any 2xx), `304`, `rate_limited`, or `error` (any other status). Requests that get no response aren't counted. A quiet poll of a pull request is six `304`s; one of a branch watch still waiting for its pull request is one. | `harnx-github-pr-tools` |
| `harnx_github_pr_paused_buckets` | Gauge | none | Rate-limit buckets (token, installation or App) this process is holding back until GitHub's reset. | `harnx-github-pr-tools` |
| `harnx_github_pr_watches` | Gauge | `state` | Stored pull request watches (`active` or `idle`), counted by the process holding the poller lease. | `harnx-github-pr-tools` |
| `harnx_github_pr_polls_total` | Counter | `outcome` | Watch poll outcomes: `delivered`, `unchanged`, `not_due`, `fetch_failed`, `delivery_pending`, `conflict`, `superseded` (a waiting branch watch dropped because another watch of the session already covers its pull request), `ended`, `expired`, `session_gone`, or `error` when the poll itself failed (an unexpected error such as a watch-store failure; the watch is retried next wake). | `harnx-github-pr-tools` |
| `harnx_sandbox_wakes_total` | Counter | none | Kubernetes sandboxes resumed from `Suspended` mode. | `harnx-k8s-sandbox-tools` |
| `harnx_sandbox_hibernations_total` | Counter | `reason` | Kubernetes sandboxes suspended explicitly or after idle timeout. | `harnx-k8s-sandbox-tools` |
| `harnx_activation_phase_seconds` | Histogram | `phase` | Duration of worker activation phases (`publish_to_delivery`, `delivery_to_admission`, `admission_to_lease`, `lease_to_turn_start`, `busy_wait`). Extended buckets: 0.005s to 300s. | `harnx-worker` |
| `harnx_activations_received_total` | Counter | `attempt` | Activation deliveries received by workers (`first` or `redelivery`). | `harnx-worker` |
| `harnx_activation_claims_total` | Counter | `outcome` | Activation claim dispositions (`claimed`, `busy`, `busy_foreign`, `lease_held`, `busy_overflow`, `same_delivery`, `preflight_not_ready`, `failure_budget_term`, `refused_term`, `delivery_limit_term`, `error`). | `harnx-worker` |
| `harnx_activation_naks_total` | Counter | `reason` | Successfully NAKed activation deliveries by bounded reason (`busy`, `preflight_not_ready`, `shutdown`, `settlement_rejection`, `claim_error`, `preparation_error`). | `harnx-worker` |
| `harnx_activation_redeliveries_total` | Counter | none | Activation redeliveries received by workers (delivery count > 1). | `harnx-worker` |
| `harnx_activation_claim_deadlines_total` | Counter | none | Client/parent watchdog timeouts waiting for a worker to claim an activated session. | Client / parent (`harnx`, `harnx-serve`) |
| `harnx_worker_admission_permits` | Gauge | none | Available admission semaphore permits on this worker (0 to 8). | `harnx-worker` |
| `harnx_worker_activation_handlers` | Gauge | none | In-flight activation handler tasks on this worker. | `harnx-worker` |
| `harnx_worker_activations_waiting` | Gauge | none | Activations waiting locally for an admission permit on this worker (0 or 1). | `harnx-worker` |
| `harnx_worker_busy_waiters` | Gauge | none | Activations parked on busy waiters in this worker process. | `harnx-worker` |
| `harnx_nats_operation_seconds` | Histogram | `op` | JetStream and KV operation duration by bounded operation type. Extended buckets: 0.005s to 300s. | `harnx`, `harnx-serve`, `harnx-worker` |
| `harnx_nats_operations_total` | Counter | `op`, `outcome` | JetStream and KV operation count by bounded operation and outcome (`ok`, `timeout`, `error`). | `harnx`, `harnx-serve`, `harnx-worker` |

Histogram buckets for standard duration metrics use default boundaries: `[0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0]` seconds. `harnx_activation_phase_seconds` and `harnx_nats_operation_seconds` use extended boundaries: `[0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 20.0, 40.0, 60.0, 120.0, 300.0]` seconds.

## Design & Label Details

- **`client` label semantics**: The `client` label matches the configured client name (`model.client_name()`). This may be a package-qualified alias like `mypkg/openai` rather than a canonical backend name.
- **`provider` label semantics**: The `provider` label is the canonical backend kind (`openai`, `claude`, `bedrock`, `openai-compatible`, …) resolved from the model's configured client. It is empty (`""`) when the client cannot be resolved. Unlike `client`, it is never package-qualified.
- **Chat completions only**: Token usage and cost metrics apply exclusively to chat completions. Embeddings and reranker requests do not emit token metrics.
- **Cost metric mechanics**: `harnx_llm_cost_dollars` is exported as a gauge because the underlying metrics facade does not support floating-point counters. It increases monotonically per process and is emitted only when required unit prices are configured for the model. If a request includes cached tokens (cache-read or cache-write) but the matching cache price is missing, the cost calculation returns `None` and the gauge is not incremented for that call; instead the call is counted by `harnx_llm_unpriced_calls_total` so the missing spend stays visible.
- **Cached token pricing**: Cost calculations include cache-read (`cache_read_price`) and cache-write (`cache_write_price`) pricing using a uniform formula: `(uncached_input × input_price + cache_read × cache_read_price + cache_write × cache_write_price + output × output_price) / 1,000,000`. `harnx_llm_tokens_total` emits `cache_read` and `cache_write` series in addition to `input` and `output`. The `cached` type is retained as a deprecated alias of `cache_read` for dashboard backward compatibility.
- **Token counting semantics change**: `input_tokens` uses the OpenTelemetry subset convention, where `input_tokens` includes all cache tokens (`input_tokens >= cache_read + cache_write`). For Anthropic and Bedrock providers, `input_tokens` now includes cached tokens (previously Anthropic excluded cache-read tokens; Bedrock excluded cache-read and discarded cache-write). OpenAI and Gemini were already subset models and remain unchanged. Dashboards or queries that sum Anthropic or Bedrock `input_tokens` will reflect higher values than before.
- **Cardinality protection**: Metrics omit `session_id` and raw dynamic URL paths to prevent cardinality explosion. HTTP route labels use matched path templates (such as `/token/{context}`) or fixed route identifiers (`proxy` for `harnx-proxy-auth`).

## Worker Activation and Lease Claims

When an agent turn is initiated, the submitting frontend or parent agent appends user input to the session log, publishes a `SessionActivate` message to the cluster work queue (`WORK_NOTIFY_<cluster>`), and starts a lease acquisition watchdog (configured by `nats_lease_acquisition_timeout_secs`, default 60s). A worker daemon pulls the message, acquires an admission permit, claims the session lease in the `harnx_leases` KV bucket, and launches the turn.

If no worker claims the lease before the deadline, the client watchdog fires:

```text
No worker claimed this session within 60 seconds after activation. Check that a worker is running and subscribed to this agent's cluster.
```

A worker that claimed the lease and lost it is reported sooner, about 14 seconds after losing it, as `The worker handling this session stopped without answering`. The watchdog doesn't have to see the lease held for this. It reads the lease key before the activation is published, so a newer release or expiry marker on the key proves that a worker held the lease in between. If the previous turn's lease is still live at that point, its marker doesn't count, and an unseen claim that ends before the next check can still be reported as unclaimed.

### Activation and NATS Metrics

The activation pipeline exports metrics on both the initiating client/parent process and worker daemons:

| Metric Name | Type | Recorded In | Labels | Meaning |
|-------------|------|-------------|--------|---------|
| `harnx_activation_phase_seconds` | Histogram | Worker | `phase` | Duration of each worker activation pipeline stage (buckets: 0.005s to 300s). |
| `harnx_activations_received_total` | Counter | Worker | `attempt` | Total activation deliveries received from JetStream (`first` or `redelivery`). |
| `harnx_activation_claims_total` | Counter | Worker | `outcome` | Activation claim dispositions. |
| `harnx_activation_naks_total` | Counter | Worker | `reason` | Count of successfully NAKed activation deliveries by bounded reason. |
| `harnx_activation_redeliveries_total` | Counter | Worker | none | Count of activations received with JetStream delivery count > 1. |
| `harnx_activation_claim_deadlines_total` | Counter | Client / Parent | none | Count of client-side timeouts waiting for a worker to claim the session. |
| `harnx_worker_admission_permits` | Gauge | Worker | none | Available admission permits in this worker process (semaphore max 8). |
| `harnx_worker_activation_handlers` | Gauge | Worker | none | Active activation handler tasks in flight in this worker process. |
| `harnx_worker_activations_waiting` | Gauge | Worker | none | Activations waiting locally for an admission permit in this worker (strictly 0 or 1). |
| `harnx_worker_busy_waiters` | Gauge | Worker | none | Activations parked on busy waiters in this worker process. |
| `harnx_nats_operation_seconds` | Histogram | Worker, Client | `op` | Latency of individual JetStream and KV operations (buckets: 0.005s to 300s). |
| `harnx_nats_operations_total` | Counter | Worker, Client | `op`, `outcome` | Count of JetStream and KV operations by bounded op and outcome (`ok`, `timeout`, `error`). |

#### Label Cardinality and Recording Seams

- **Bounded cardinality**: Metrics omit `session_id`, `agent_name`, and stream/subject names to prevent cardinality explosion. All labels are strictly bounded enums. To inspect specific sessions, correlate using structured log events.
- **Process locality**: The worker gauges (`harnx_worker_admission_permits`, `harnx_worker_activation_handlers`, `harnx_worker_activations_waiting`, `harnx_worker_busy_waiters`) are process-local. Prometheus scrape targets identify individual worker instances via the `instance` or `pod` label.
- **Worker waiting gauge vs true backlog**: `harnx_worker_activations_waiting` is strictly binary (`0` or `1`). The worker loop buffers at most one pending message while its 8 admission permits are busy. It does not reflect total backlog in NATS JetStream. For true consumer backlog across the cluster, check JetStream consumer `num_pending` via `nats consumer info <stream> <consumer>` (CLI) or the Prometheus NATS exporter metric `nats_consumer_num_pending`.
- **Client vs Worker separation**: `harnx_activation_claim_deadlines_total` is recorded in the client process (`harnx`, `harnx-serve`, or parent worker running a sub-agent) when its lease watchdog expires. All other activation lifecycle metrics are recorded in `harnx-worker`.

#### Activation Phases

The `harnx_activation_phase_seconds` histogram segments activation time into lifecycle phases. Phase durations can overlap; don't sum them as sequential time.

1. `publish_to_delivery`: Time elapsed between broker message publication (`info.published`) and worker stream delivery receipt (`delivered_wall`). Reflects JetStream queueing delay and network delivery.
   - **Clock skew caveat**: Compares the NATS server's publish timestamp against the worker host's local wall clock. If clock skew makes the worker clock appear behind the broker clock (negative elapsed time), the sample is clamped to 0s (`Duration::ZERO`) so it remains accounted for in the lowest histogram bucket (`le="0.005"`). Synchronize system clocks with NTP across NATS servers and worker hosts.
2. `delivery_to_admission`: Time a delivered activation waited to acquire one of the worker's 8 concurrent admission permits. Reflects worker admission queueing and worker saturation.
3. `admission_to_lease`: Time taken to run preflight checks and acquire the session lease in the KV bucket (`lease_create`). Reflects lease acquisition latency.
4. `lease_to_turn_start`: Time from lease acquisition to active turn dispatch (task launch and active session registration). Reflects local turn preparation.
5. `busy_wait`: Time a busy activation spent parked on a busy waiter before it claimed, settled or was handed back. Parking preserves the current JetStream delivery count, which may already exceed one after redelivery. For a parked delivery that claims on wake, `busy_wait` includes that claim, which is also measured by `admission_to_lease`; these phase durations overlap.

#### Claim Outcomes

The `harnx_activation_claims_total` counter categorizes the worker's decision for each delivered message:

- `claimed`: Worker acquired the session lease and accepted the turn.
- `busy`: Another delivery of the same session is already reserved on this worker. This counts claim outcomes, not parking: exhausted waiter capacity can lead to a NAK, and a wake may claim or settle without another `busy` count.
- `busy_foreign`: The lease preflight found another worker holding the session. This counts claim outcomes, not parking: exhausted waiter capacity can lead to a NAK, and a wake may claim or settle without another `busy_foreign` count.
- `lease_held`: Lease creation in the KV bucket found another holder for this session (the preflight raced a takeover). The claim path parks the message on a busy waiter; the wind-up and failure-budget preflights hand it straight back with a delayed NAK (NAK reason `busy`) instead of parking.
- `busy_overflow`: The session's parked-waiter capacity (or the worker's total) was exhausted, so the busy delivery fell back to a delayed NAK (NAK reason `busy`).
- `same_delivery`: Duplicate delivery of an in-flight delivery attempt already being processed.
- `preflight_not_ready`: `activation_is_ready` declined the activation after settling it: session metadata was not ready (NAK reason `preflight_not_ready`), shutdown caused a NAK (`shutdown`), a wind-up lease race caused a busy NAK, or targeted-route validation terminated the delivery. Stale, cancelled, or missing-metadata activations may also be acked or terminated without a turn. `harnx_activation_naks_total` by reason distinguishes NAK outcomes; a Term has no NAK count. `activation_claim_deferred` only reports `reason="not_claimed"`.
- `failure_budget_term`: The worker terminated the message with a JetStream `Term` ack because the activation failed ten times before its turn started, its turn failed, or it hit a typed size rejection. Size rejections terminate on the first failure. The worker attempts to record an `Error` on the session first; a size rejection remains terminal even if that diagnostic cannot be appended.
- `refused_term`: The worker refused the activation on two deliveries, recorded why as an `Error` on the session, and terminated the message. A prompt with no durable run admission, such as one sent before run admissions existed, is refused this way.
- `delivery_limit_term`: The activation had been delivered `MAX_ACTIVATION_DELIVERIES` (100) times, and the worker terminated it instead of NAKing it again. Busy deferrals are exempt from this worker limit, but busy NAKs still increment JetStream's shared delivery count. After enough busy redeliveries, one claim, preparation, preflight or settlement error can reach the 100-delivery limit and terminate the activation; repeated errors aren't required. A busy-only cycle remains exempt here, with JetStream's consumer `max_deliver` (200) as its backstop. The worker logs the session and the reason it would have NAKed.
- `error`: Unexpected error occurred while attempting to claim the activation (e.g. NATS communication error). Counts both admission claims and parked-waiter wake claims, so a worker whose broker is flapping shows the same outcome from both paths.

#### NAK Reasons

The `harnx_activation_naks_total` counter tracks activation deliveries that the worker explicitly and successfully NAKed back to JetStream for redelivery or failover:

- `busy`: The busy delivery fell back to broker redelivery: waiter capacity was exhausted, the six-hour busy-wait budget elapsed, or a lease race handed the delivery back (`lease_held`). The NAK requests 10–12s; consumer backoff adjusts the effective delay after delivery 30 (see [Delivery limits](nats/activation.md#delivery-limits)). The elapsed-time budget is not a session-health check; a healthy turn can exceed it. Busy NAKs increment JetStream's shared delivery count but don't trigger the worker's 100-delivery termination; a later non-busy error can. A busy-only cycle is bounded by the consumer's `max_deliver` (200).
- `preflight_not_ready`: Session metadata or route preflight failed (or the lease-holder lookup errored); delayed-NAKed for retry.
- `shutdown`: Worker is shutting down; immediately NAKs unhandled activations (including any buffered message waiting for an admission permit) so replacement workers can resume execution immediately.
- `settlement_rejection`: Activation was rejected during active turn settlement.
- `claim_error`: Error occurred while attempting to claim the activation (e.g. NATS communication error).
- `preparation_error`: Error occurred while preparing session state or journal before turn execution.

#### Bounded NATS Operations

The `harnx_nats_operation_seconds` and `harnx_nats_operations_total` metrics track 14 bounded operations:

- `stream_lookup`: Fetch stream state (`get_stream`).
- `stream_create`: Create session or notification stream (`create_stream`).
- `consumer_create`: Create or retrieve pull consumer (`get_or_create_consumer`).
- `consumer_fetch`: Request message batch from pull consumer (`consumer.stream().max_messages_per_batch(...).messages()`).
- `consumer_messages`: Pull next message from stream (`messages.next()`). **Caveat:** When the worker is idle and waiting for incoming work, this latency includes idle wait time on the broker stream, not solely server processing.
- `kv_bucket_open`: Open KV bucket (`get_key_value`).
- `kv_bucket_create`: Create KV bucket (`create_key_value`). Expected conflict errors during startup fallback to `kv_bucket_open`.
- `lease_get`: Read session lease record (`bucket.entry` for direct record lookups, or leader-backed `STREAM.MSG.GET` via `leader_reads` during lease acquisition assessment and once per followed turn, before its activation is published).
- `lease_create`: Acquire session lease with TTL: a publish expecting no prior message, then, over a release or expiry marker, one expecting the marker's revision (`publish_with_headers`).
- `lease_renew`: CAS update to renew session lease fence token (`publish_with_headers`).
- `lease_release`: Replace the lease with an expiring purge marker, with revision fencing (`bucket.purge_expect_revision_with_ttl`).
- `lease_reclaim`: Replace a stale session lease with an expiring purge marker, at the observed revision (`bucket.purge_expect_revision_with_ttl`). Stale means a holder provably dead on this host, or — on the worker activation path only — a lease whose age on the broker's clock is strictly past three effective TTLs (the larger of the claimant's and the observed writer's TTL). `outcome="ok"` counts successful reclaims; a lost CAS race (another writer moved first) records `outcome="error"` and is benign.
- `lease_clock`: `STREAM.INFO` request to the lease stream to sample the broker's wall clock for a lease age check (worker activation only). Transport errors, request timeouts, and JetStream API errors fail the operation; a successful broker reply without usable time evidence (missing or invalid `ts`, or a clustered response naming no `cluster.leader`) is not a request failure and leaves the holder protected.
- `activation_publish`: Publish `SessionActivate` message to work queue.

The `outcome` label is classified as:
- `ok`: Operation succeeded.
- `timeout`: Operation timed out (error message contains `timed out`, `timeout`, `deadline`, or `elapsed`).
- `error`: Operation failed with any other error.

### Diagnosing Activation Timeouts

When a parent process or client logs `No worker claimed this session within 60 seconds after activation`, use the following PromQL queries and dashboard panels to identify which stage failed.

#### 1. No Subscribed Worker

**Symptom**: Activations are published and parent claim deadlines expire, but workers never receive the messages.

- **Published activations rate**:
  ```promql
  sum(rate(harnx_nats_operations_total{op="activation_publish",outcome="ok"}[5m]))
  ```
- **Parent claim deadline timeouts rate**:
  ```promql
  sum(rate(harnx_activation_claim_deadlines_total[5m]))
  ```
- **Worker activations received rate**:
  ```promql
  sum(rate(harnx_activations_received_total[5m]))
  ```

**Diagnosis**: If published rate > 0 and claim deadlines rate > 0, but activations received rate == 0 across all workers, no worker is subscribed to the cluster's activation work queue (`WORK_NOTIFY_<cluster>`). Check worker daemon status and cluster subscription configuration.

#### 2. Undelivered or Queued Activation

**Symptom**: Activations are published and workers are running, but messages sit in the JetStream queue or redeliver repeatedly.

- **Publish to delivery latency (p99)**:
  ```promql
  histogram_quantile(0.99, sum(rate(harnx_activation_phase_seconds_bucket{phase="publish_to_delivery"}[5m])) by (le))
  ```
- **Redelivery rate**:
  ```promql
  sum(rate(harnx_activation_redeliveries_total[5m]))
  ```
- **NAK rate by reason**:
  ```promql
  sum(rate(harnx_activation_naks_total[5m])) by (reason)
  ```
- **Activations waiting for permit on worker (0 or 1 per worker)**:
  ```promql
  max(harnx_worker_activations_waiting) by (instance)
  ```

**Diagnosis**: High `publish_to_delivery` latency indicates messages are sitting unacknowledged in JetStream before reaching workers (if values cluster at 0s, check host NTP synchronization against the NATS server). A rising redelivery rate or NAK rate indicates workers are rejecting or failing activations (for example, due to worker shutdown, a session lease held elsewhere, or preflight failures) and JetStream is redelivering them.

**Queue backlog note**: `harnx_worker_activations_waiting` is strictly 0 or 1 per worker (at most one buffered message waiting for an admission permit). To inspect true queue backlog across the entire cluster, check JetStream consumer `num_pending` using the NATS CLI (`nats consumer info <stream> <consumer>`) or the Prometheus NATS exporter metric `nats_consumer_num_pending`.

#### 3. Worker Admission Saturation

**Symptom**: Workers pull messages from JetStream, but local concurrency limits delay processing. Each worker admits at most 8 concurrent activations.

- **Available admission permits (0 to 8)**:
  ```promql
  min(harnx_worker_admission_permits) by (instance)
  ```
- **In-flight activation handlers**:
  ```promql
  max(harnx_worker_activation_handlers) by (instance)
  ```
- **Delivery to admission latency (p99)**:
  ```promql
  histogram_quantile(0.99, sum(rate(harnx_activation_phase_seconds_bucket{phase="delivery_to_admission"}[5m])) by (le))
  ```
**Diagnosis**: If `harnx_worker_admission_permits` drops to 0, `harnx_worker_activation_handlers` stays at 8, and `delivery_to_admission` p99 latency spikes, workers are saturated. While all permits are taken the daemon holds at most one delivered message (`harnx_worker_activations_waiting == 1`) and stops pulling more; the rest stay pending in JetStream, so look for `publish_to_delivery` latency and consumer `num_pending` rising at the same time. Saturation does not produce NAKs. Add worker replicas or inspect handler execution duration.

#### 4. Slow JetStream or KV Operations

**Symptom**: Worker admission is fast, but acquiring leases, renewing leases, or opening streams stalls or fails.

- **NATS operation latency by op (p99)**:
  ```promql
  histogram_quantile(0.99, sum(rate(harnx_nats_operation_seconds_bucket{op!="consumer_messages"}[5m])) by (le, op))
  ```
- **NATS operation failure and timeout rate**:
  ```promql
  sum(rate(harnx_nats_operations_total{outcome!="ok"}[5m])) by (op, outcome)
  ```
- **Admission to lease latency (p99)**:
  ```promql
  histogram_quantile(0.99, sum(rate(harnx_activation_phase_seconds_bucket{phase="admission_to_lease"}[5m])) by (le))
  ```

**Diagnosis**: Spikes in `admission_to_lease` latency accompanied by elevated `lease_create` or `kv_bucket_open` duration indicate NATS broker latency or KV storage contention. (Exclude `consumer_messages` from latency alerts because it measures pull wait time when workers are idle.)

#### 5. Turn Started But Did Not Return Before Parent Deadline

**Symptom**: Parent logs a 60-second claim deadline timeout, but the activation pipeline completed normally.

- **Lease to turn start latency (p99)**:
  ```promql
  histogram_quantile(0.99, sum(rate(harnx_activation_phase_seconds_bucket{phase="lease_to_turn_start"}[5m])) by (le))
  ```
- **Successful claims rate**:
  ```promql
  sum(rate(harnx_activation_claims_total{outcome="claimed"}[5m]))
  ```

**Metrics vs logs**:
Metrics confirm whether the worker successfully claimed the lease and handed off to the turn runner within milliseconds. All four activation phases (`publish_to_delivery`, `delivery_to_admission`, `admission_to_lease`, `lease_to_turn_start`) will report low latencies (typically under 20ms).
However, metrics cannot show why the turn itself took longer than expected. Once `lease_to_turn_start` completes, execution enters the agent loop: calling LLM providers, executing tool calls, or waiting on sandboxes.
Check logs for `activation_turn_started`. If `activation_turn_started` was logged within 1 second of publication, the claim succeeded; the timeout was caused by slow downstream execution (such as LLM rate limits or slow tool runs) rather than activation delivery failure.

### Log Correlation Recipe

When investigating an activation failure for a specific session, correlate structured tracing events in worker and client logs.

#### Tracing Events

The runtime emits 7 structured `info` events during activation lifecycle:

| Event Name | Emitted At | Key Fields | Description |
|------------|------------|------------|-------------|
| `activation_published` | Client / Parent | `session_id`, `activation_id`, `agent`, `cluster`, `delivery_attempt`, `elapsed_ms`, `reason` | Client published `SessionActivate` to NATS work queue. |
| `activation_delivered` | Worker | `session_id`, `activation_id`, `agent`, `cluster`, `delivery_attempt`, `elapsed_ms`, `reason` | Worker received message from JetStream consumer. `elapsed_ms` is publish-to-receipt latency. |
| `activation_admitted` | Worker | `session_id`, `activation_id`, `agent`, `cluster`, `delivery_attempt`, `elapsed_ms`, `reason` | Worker acquired admission permit. `elapsed_ms` is receipt-to-permit latency. |
| `activation_lease_acquired` | Worker | `session_id`, `activation_id`, `agent`, `cluster`, `delivery_attempt`, `elapsed_ms`, `reason` | Worker claimed lease in KV store. `elapsed_ms` is permit-to-lease latency. |
| `activation_turn_started` | Worker | `session_id`, `activation_id`, `agent`, `cluster`, `delivery_attempt`, `elapsed_ms`, `reason` | Worker launched active session task. `elapsed_ms` is lease-to-turn-start latency. |
| `activation_claim_deferred` | Worker | `session_id`, `activation_id`, `agent`, `cluster`, `delivery_attempt`, `elapsed_ms`, `reason` | Worker did not claim activation (`reason="not_claimed"`). |
| `activation_claim_failed` | Worker | `session_id`, `activation_id`, `agent`, `cluster`, `delivery_attempt`, `elapsed_ms`, `reason` | Worker encountered an error claiming activation (`reason="error"`). |

Routine lease renewal events (`nats lease renewed: ...`) are emitted at `debug` level to prevent high log volume across long-running sessions. Lease losses and renewal errors remain at `warn` and `error` levels.

#### Filtering Logs by Session ID

Filter client and worker logs by `session_id` to trace the full lifecycle:

```bash
# Grep text logs
grep "s_01J8K9P2X" /var/log/harnx/*.log

# Parse JSON logs with jq
jq -c 'select(.session_id == "s_01J8K9P2X") | {timestamp, event, elapsed_ms, delivery_attempt, reason}' worker.log
```

#### Example Healthy Timeline

```text
2026-09-30T22:15:00.010Z INFO event="activation_published" session_id="s_01J8K9P2X" activation_id="2026-09-30T22:15:00.005Z" agent="coding" cluster="prod" delivery_attempt=0 elapsed_ms=5 reason="published" activation published
2026-09-30T22:15:00.018Z INFO event="activation_delivered" session_id="s_01J8K9P2X" activation_id="2026-09-30T22:15:00.005Z" agent="coding" cluster="prod" delivery_attempt=1 elapsed_ms=8 reason="delivered" activation delivered
2026-09-30T22:15:00.019Z INFO event="activation_admitted" session_id="s_01J8K9P2X" activation_id="2026-09-30T22:15:00.005Z" agent="coding" cluster="prod" delivery_attempt=1 elapsed_ms=1 reason="admitted" activation admitted
2026-09-30T22:15:00.032Z INFO event="activation_lease_acquired" session_id="s_01J8K9P2X" activation_id="2026-09-30T22:15:00.005Z" agent="coding" cluster="prod" delivery_attempt=1 elapsed_ms=13 reason="claimed" activation lease acquired
2026-09-30T22:15:00.035Z INFO event="activation_turn_started" session_id="s_01J8K9P2X" activation_id="2026-09-30T22:15:00.005Z" agent="coding" cluster="prod" delivery_attempt=1 elapsed_ms=3 reason="started" activation turn started
```

In this trace:
- Publication took 5 ms.
- JetStream delivery took 8 ms (`elapsed_ms` in `activation_delivered`).
- Admission permit was acquired in 1 ms (`elapsed_ms` in `activation_admitted`).
- Lease was acquired in 13 ms (`elapsed_ms` in `activation_lease_acquired`).
- Turn launched 3 ms later (`elapsed_ms` in `activation_turn_started`).
Total time from client publish to worker turn start was 30 ms.

If a step stalls or fails:
- Missing `activation_delivered` means the worker never received the message.
- High `elapsed_ms` in `activation_admitted` indicates worker permit contention.
- `activation_claim_deferred` means this worker did not claim the delivery: another worker holds the lease, the worker NAKed it (see `harnx_activation_naks_total`), or preflight settled it without a turn.
- `activation_claim_failed` indicates a failure during lease acquisition (check the preceding warning/error log for details).

For distributed trace spans covering downstream LLM calls and tool executions once the turn is running, see [OpenTelemetry Tracing](tracing.md).

## Extending Metrics

### Adding LLM token/cost recording

Token and cost metrics are recorded once at the runtime retry wrapper (`harnx-runtime/src/client/retry.rs`), **not** at `ModelEvent::Usage` or `Final`. The event stream double-counts: tool-loop turns emit multiple `Usage` events, and `Final.usage` duplicates the terminal call. Recording at the retry seam ensures correct attribution across fallbacks, sub-agents, title generation, and compaction.

To add per-call LLM instrumentation (billing, cost attribution, audit), add it at the same seam.

### Adding tool dispatch instrumentation

`run_toolset_main` has two mutually exclusive dispatch paths:

- **NATS mode** → `invoke_uncached_tool` (shared entrypoint)
- **MCP stdio mode** → `McpToolsetAdapter::dispatch_call_tool` (calls `toolset.invoke` directly)

Any cross-cutting concern (metrics, tracing, auth) added at one seam does **not** automatically cover the other. rmcp `--mcp-http` servers use their own `ServerHandler::call_tool` method, a third seam. When adding instrumentation, check all relevant paths.

### Float accumulators

The `metrics` facade has no `f64` counter type. Cumulative floating-point values (dollar cost, other currency) must use a gauge. Name such gauges without the `_total` suffix (Prometheus reserves that for counters). See `harnx_llm_cost_dollars` for the pattern.

## Runnable Examples

### Worker Token and Cost Metrics

Start `harnx-worker` with a metrics listener on loopback port `9109`:

```bash
harnx-worker --metrics-addr 127.0.0.1:9109
```

After executing agent turns, fetch the metrics:

```bash
curl -s http://127.0.0.1:9109/metrics | grep harnx_llm_
```

Example output:

```text
# HELP harnx_llm_tokens_total Chat-completion token count
# TYPE harnx_llm_tokens_total counter
harnx_llm_tokens_total{agent="coding",client="openai",provider="openai",model="gpt-6.2-sol",type="input"} 1420
harnx_llm_tokens_total{agent="coding",client="openai",provider="openai",model="gpt-6.2-sol",type="output"} 385
harnx_llm_tokens_total{agent="coding",client="openai",provider="openai",model="gpt-6.2-sol",type="cache_read"} 512
harnx_llm_tokens_total{agent="coding",client="openai",provider="openai",model="gpt-6.2-sol",type="cache_write"} 0
harnx_llm_tokens_total{agent="coding",client="openai",provider="openai",model="gpt-6.2-sol",type="cached"} 512

# HELP harnx_llm_cost_dollars Cumulative estimated LLM cost in USD
# TYPE harnx_llm_cost_dollars gauge
harnx_llm_cost_dollars{agent="coding",client="openai",provider="openai",model="gpt-6.2-sol"} 0.0067
```

### HTTP Server Metrics

Start `harnx-serve` binding the metrics listener to all network interfaces on port `8456`:

```bash
harnx-serve --metrics-addr :8456
```

Send requests to the server, then query the endpoint:

```bash
curl -s http://127.0.0.1:8456/metrics | grep harnx_http_
```

Example output:

```text
# HELP harnx_http_requests_total HTTP request count
# TYPE harnx_http_requests_total counter
harnx_http_requests_total{method="GET",route="/v1/models",status="200"} 12

# HELP harnx_http_request_duration_seconds HTTP request latency histogram
# TYPE harnx_http_request_duration_seconds histogram
harnx_http_request_duration_seconds_bucket{method="GET",route="/v1/models",le="0.5"} 10
harnx_http_request_duration_seconds_bucket{method="GET",route="/v1/models",le="1"} 12
harnx_http_request_duration_seconds_sum{method="GET",route="/v1/models"} 4.82
harnx_http_request_duration_seconds_count{method="GET",route="/v1/models"} 12
```

### Worker Activation and NATS Metrics

Start `harnx-worker` with a metrics listener:

```bash
harnx-worker --cluster prod --metrics-addr 127.0.0.1:9109
```

Query the activation and NATS metric families:

```bash
curl -s http://127.0.0.1:9109/metrics | grep -E "harnx_(activation|worker|nats)_"
```

Example output:

```text
# HELP harnx_activation_phase_seconds Worker activation phase duration in seconds
# TYPE harnx_activation_phase_seconds histogram
harnx_activation_phase_seconds_bucket{phase="publish_to_delivery",le="0.01"} 14
harnx_activation_phase_seconds_bucket{phase="publish_to_delivery",le="0.05"} 15
harnx_activation_phase_seconds_count{phase="publish_to_delivery"} 15
harnx_activation_phase_seconds_sum{phase="publish_to_delivery"} 0.124

# HELP harnx_activations_received_total Activation deliveries by attempt
# TYPE harnx_activations_received_total counter
harnx_activations_received_total{attempt="first"} 15
harnx_activations_received_total{attempt="redelivery"} 0

# HELP harnx_activation_claims_total Claim dispositions by bounded outcome
# TYPE harnx_activation_claims_total counter
harnx_activation_claims_total{outcome="claimed"} 15

# HELP harnx_activation_naks_total Successfully NAKed activation deliveries by bounded reason
# TYPE harnx_activation_naks_total counter
harnx_activation_naks_total{reason="busy"} 0
harnx_activation_naks_total{reason="shutdown"} 0

# HELP harnx_worker_admission_permits Admission permits currently available in this worker process
# TYPE harnx_worker_admission_permits gauge
harnx_worker_admission_permits 8

# HELP harnx_worker_activation_handlers Activation handlers currently in flight in this worker process
# TYPE harnx_worker_activation_handlers gauge
harnx_worker_activation_handlers 0

# HELP harnx_worker_activations_waiting Activations waiting for admission in this worker process
# TYPE harnx_worker_activations_waiting gauge
harnx_worker_activations_waiting 0

# HELP harnx_nats_operations_total JetStream/KV operation results by bounded operation and outcome
# TYPE harnx_nats_operations_total counter
harnx_nats_operations_total{op="lease_create",outcome="ok"} 15
harnx_nats_operations_total{op="lease_renew",outcome="ok"} 42
harnx_nats_operations_total{op="lease_release",outcome="ok"} 15
```

## Follow-ups

- **Canonical provider label** ([#1592](https://github.com/dobesv/harnx/issues/1592)): Added a distinct `provider` label alongside `client` to reflect the underlying provider backend.

## A2A coordination diagnostics

`harnx-a2a-server --metrics-addr :8456` exports `harnx_a2a_owner_lost_total`,
`harnx_a2a_pending_age_seconds{phase="admission|cancel|outbox"}`,
`harnx_a2a_sweep_lag_seconds`,
`harnx_a2a_events_purged_total{phase="checkpoint|terminal|deleted"}` and
`harnx_a2a_operations_total{op="publish|recovery|sweep",outcome="ok|error"}`. Ages are
observations during recovery/publication, not an exact pending-count gauge or
completion latency. Sweep lag measures elapsed time between completed registry
scan cycles. Owner loss counts successful takeover of unresolved retained work.
No dynamic identity labels are added. See [A2A operations](a2a-operations.md) for
backpressure diagnosis and capacity limits.

## Slack gateway

`harnx-slack-gateway --metrics-addr :8456` exports these metrics. No label has the
ID of a channel, person, team, session or thread.

| Metric Name | Type | Labels | Description |
|-------------|------|--------|-------------|
| `harnx_slack_events_total` | Counter | `result` | Slack messages by what came of them: `done`, `retry` (tried again later, so one message can count several times), `given_up` (failed for 15 minutes), `not_stored` (NATS didn't take it, and Slack sends it again), `unreadable` (removed, because it isn't in the gateway's format), `panicked` (a bug in the gateway). |
| `harnx_slack_events_waiting` | Gauge | none | Messages stored in NATS that aren't handled yet, with those being handled. All replicas report the same number, so use `max`, not `sum`. Each replica asks NATS for it every 30 seconds, with one request. |
| `harnx_slack_event_age_seconds` | Histogram | none | Time from storing a message until it was handled or given up. |
| `harnx_slack_threads_followed` | Gauge | none | Threads this replica keeps up to date at the moment. A thread counts once for each session it follows. |
| `harnx_slack_takeovers_total` | Counter | none | How often this replica went on with a thread in the middle of an answer, usually after another replica stopped or crashed. Going on after a failure of its own counts too. |
| `harnx_slack_api_errors_total` | Counter | `method`, `kind` | Failed calls to Slack. `method` is Slack's name for the call. `kind` is `rate_limited`, `stream_ended`, `stopped_by_user`, `too_long`, `thread_gone`, `temporary` or `refused`. |
| `harnx_slack_output_delay_seconds` | Histogram | none | Time from reading something in a session until Slack had taken all of it. |

A rise in `stream_ended` alone is no fault: Slack ends a streamed message after 10
minutes, and the gateway goes on in a new one. The histograms' largest bucket is 10
seconds, so longer times show only in `+Inf`, `_sum` and `_count`. See
[What to watch](deployment/slack-gateway.md#what-to-watch).
