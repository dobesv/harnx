# OpenTelemetry Tracing

Harnx supports OpenTelemetry distributed tracing across agent turns, LLM API calls, and cross-process tool executions.

## Overview

Tracing is **off by default**. When no OTLP endpoint environment variable is set, tracing is fully inert: zero exporter overhead, no network traffic, and no changes to standard terminal or log output.

When enabled, Harnx exports spans over OTLP using either HTTP (`http/protobuf`) or gRPC (`grpc`) to a collector such as Jaeger or the OpenTelemetry Collector. The transport is selected via `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` or `OTEL_EXPORTER_OTLP_PROTOCOL` (defaulting to `http/protobuf`).

Tracing is orthogonal to Harnx's existing logging system (`HARNX_LOG_LEVEL` and `HarnxLogger`). Terminal and log file output remain unchanged regardless of telemetry settings.

## Configuration & Environment Variables

Tracing is enabled by setting `OTEL_EXPORTER_OTLP_ENDPOINT` or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`. These OpenTelemetry environment variables describe the available configuration:

- `OTEL_EXPORTER_OTLP_ENDPOINT`: Base collector URL (`http://localhost:4318` for HTTP, `http://localhost:4317` for gRPC).
- `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`: Direct URL for trace export (e.g. `http://localhost:4318/v1/traces` or `http://localhost:4317`). Overrides `OTEL_EXPORTER_OTLP_ENDPOINT` and is used as-is without appending a signal path.
- `OTEL_EXPORTER_OTLP_PROTOCOL`: Transport protocol for OTLP export. Valid values are `http/protobuf` (default) and `grpc`. Unrecognized or unsupported values log a warning and disable trace export for that run.
- `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL`: Signal-specific protocol override. Takes precedence over `OTEL_EXPORTER_OTLP_PROTOCOL`.
- `OTEL_SERVICE_NAME`: Service identifier for the root process (default `harnx`). Child tool servers set their own service name (e.g. `harnx-fs-tools-server`).
- `OTEL_RESOURCE_ATTRIBUTES`: Key-value resource attributes added to traces (e.g. `service.version=0.30.0,environment=production`).
- `OTEL_EXPORTER_OTLP_HEADERS`: Key-value header pairs for authentication or routing, sent as HTTP headers or gRPC metadata.
- `OTEL_EXPORTER_OTLP_TRACES_HEADERS`: Signal-specific header pairs. Takes precedence over `OTEL_EXPORTER_OTLP_HEADERS`.
- `OTEL_TRACES_SAMPLER`: Sampling strategy (e.g. `always_on`, `always_off`, `traceidratio`, `parentbased_always_on`).
- `OTEL_TRACES_SAMPLER_ARG`: Argument for sampler ratio (e.g. `0.1` for 10% sampling).

Spawned child processes (such as tool servers and sub-agents) inherit `OTEL_*` environment variables automatically, allowing downstream components to self-configure. `OTEL_SERVICE_NAME` is not forced on child processes so each tool server names itself independently (e.g., `harnx-bash-tools-server`).

### Protocol Selection

Harnx supports two OTLP export protocols:
- `http/protobuf`: Exports spans over HTTP POST using protobuf payloads.
- `grpc`: Exports spans over gRPC using HTTP/2.

Protocol selection follows these rules:
1. `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` takes precedence if set.
2. `OTEL_EXPORTER_OTLP_PROTOCOL` is used if the traces-specific variable is unset.
3. If neither variable is set, Harnx defaults to `http/protobuf`.

If an unrecognized or unsupported protocol value is provided (such as `http/json` or an invalid string), Harnx logs a warning and disables trace export for that run. The telemetry initialization succeeds as an inert no-op, preventing crashes or aborted commands.

> **Divergence from OpenTelemetry specification**: The OpenTelemetry specification states that an unrecognized protocol value should log a warning and fall back to the default transport (`http/protobuf`). Harnx deliberately disables trace export instead. Falling back to an unintended transport could send traffic to an incompatible collector endpoint or silently mask configuration errors.

### Endpoint and Port Resolution

Endpoints resolve differently based on the chosen transport:

- **HTTP (`http/protobuf`)**:
  - The generic `OTEL_EXPORTER_OTLP_ENDPOINT` acts as a base URL (default: `http://localhost:4318`). Harnx appends `/v1/traces` to base endpoints.
  - The signal-specific `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` (e.g. `http://localhost:4318/v1/traces`) is used as-is without appending any path.
- **gRPC (`grpc`)**:
  - The generic `OTEL_EXPORTER_OTLP_ENDPOINT` acts as a base URL (default: `http://localhost:4317`). No path is appended.
  - The signal-specific `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` (e.g. `http://localhost:4317`) is used as-is without appending any path.

A base endpoint such as `http://collector:4318` (for HTTP) or `http://collector:4317` (for gRPC) sends spans to the expected port for that transport.

### TLS and Credential Protection

- **gRPC TLS**: Endpoints using `https://` use server TLS verified against bundled Mozilla root certificates (`webpki-roots`). Cleartext endpoints (`http://`) connect using HTTP/2 prior knowledge (h2c). Client certificate authentication (mTLS) is not supported.
- **Credential Stripping on Cleartext Networks**: When exporting to a cleartext (`http://`) endpoint on a non-loopback host (any host other than `localhost`, `127.0.0.0/8`, or `::1`), Harnx logs a warning and strips credential headers (`OTEL_EXPORTER_OTLP_HEADERS` and `OTEL_EXPORTER_OTLP_TRACES_HEADERS`). This protection applies to both HTTP headers and gRPC metadata to prevent leaking secrets over unencrypted networks. Configure an `https://` endpoint to send credentials to a remote collector. Loopback destinations allow cleartext credentials for local development.
- **Payload target exclusion (opt-in)**: `RUST_LOG` directives select what is interesting; they are not deny rules. A more specific directive (e.g. `rmcp::service=trace`) or tracing inside a dynamically enabled span lets a target through an `=off` rule, so an `EnvFilter` alone is not a payload-secrecy boundary. For binaries that need one, `harnx-telemetry` offers `init_telemetry_with_options` with `TelemetryOptions::exclude_targets`: a subscriber-level veto that drops spans and events from an exact target and its `::` descendants regardless of `RUST_LOG`, while every other target keeps the user's filter. `harnx-mcp-remote` uses this in client-credentials OAuth mode to keep `rmcp`, `reqwest`, `hyper`, and `hyper_util` payload logs out of OTLP while app-owned spans still export (see [Tool Credentials](tool-credentials.md)).

## Spans & Attributes

Harnx emits six main span types across an execution trace:

- `agent_turn` (Kind: `INTERNAL`): Root span covering a single agent turn.
- `llm_call` (Kind: `INTERNAL`): One logical model call, such as a turn's next reply, a title or a compaction summary. It covers every retry and fallback for that call, including backoff waits.
- `llm_request` (Kind: `CLIENT`): One provider request. A call that is retried or falls back to another model has one `llm_request` per attempt, all children of the same `llm_call`.
- `tool_call` (Kind: `CLIENT`): Agent-side span covering a tool execution request.
- `tool_exec` (Kind: `SERVER`): Server-side span emitted by a tool server during tool execution.
- `agent_activation` (Kind: `CONSUMER`): Worker-side span when a sub-agent turn is picked up over NATS.

### Model call attributes

`llm_request` is the accounting unit: each provider request appears exactly once, with its own usage and cost, whether it succeeded or not. Sum `llm_request` rows to total usage; don't add `llm_call` rows to them.

Identity, on both `llm_call` and every `llm_request` inside it, so a backend can group requests without joining spans:

- `harnx.llm.call.id`: UUID of the logical call.
- `harnx.llm.call.purpose`: `turn`, `title` or `compaction`.
- `harnx.session.id`, `harnx.agent.name`: The session's local ID and the agent that made the call, when there is one.

On `llm_request`:

- `harnx.llm.attempt`: 1-based attempt number within the call. Retries, the retry after repetitive output and fallback models all count.
- `gen_ai.system`, `gen_ai.request.model`: Client name and model name of the model actually called, so a fallback request names the fallback.
- `harnx.gen_ai.model.id`: The same model as `client:model`.
- `gen_ai.operation.name`: `chat`.
- `harnx.llm.stream`: Whether the response was streamed.
- `harnx.llm.outcome`: `ok`, `error`, or `cancelled` (aborted, or dropped before it finished). A failed request also gets the span status `ERROR` with the outer error message; the provider's response body isn't exported.
- `harnx.llm.time_to_first_output_ms`: Milliseconds from the start of the request to the first streamed text, thought or tool call. Streaming only.
- `harnx.gen_ai.usage.reported`: Whether the provider reported any usage. `false` means unknown, not zero.
- `gen_ai.usage.input_tokens`: Prompt input tokens, including cache reads and writes.
- `gen_ai.usage.output_tokens`: Completion output tokens.
- `gen_ai.usage.cache_read.input_tokens`: Input tokens read from the provider's prompt cache.
- `gen_ai.usage.cache_write.input_tokens`: Input tokens written to the cache.
- `harnx.gen_ai.usage.cached_tokens`: Legacy alias for cache reads; not an extra bucket.
- `harnx.gen_ai.cost.status`: `priced`; `partial` (input or output was never reported, typically because the request failed or was cancelled mid-stream, so the cost covers only the counts that were); `unpriced` (usage reported, but the model catalog lacks a price the usage needs); or `no_usage`.
- `harnx.gen_ai.cost.usd`: Estimated cost of this request in dollars, present when the status is `priced` or `partial`. A `partial` cost is built from the reported counts only: a missing output count makes it too low, and a missing cache-read count prices cached tokens at the uncached rate, which makes it too high.

Each token attribute is present only when the provider reported that count. A request that failed or was cancelled keeps the usage reported before it ended, because the provider may bill for it. Reasoning tokens aren't reported separately; providers that count them include them in the output tokens.

On `llm_call`, when it ends:

- `harnx.llm.call.attempts`: How many provider requests the call sent.
- `harnx.llm.outcome`: `ok`, `error`, or `cancelled` (aborted, or dropped before it finished; a dropped call has no `harnx.gen_ai.model.id`).
- `harnx.gen_ai.model.id`: The model that produced the reply, after any fallback.

## Cross-Process Context Propagation

Harnx propagates W3C `traceparent` context across process boundaries to construct a single connected trace:

- **HTTP Requests**: W3C `traceparent` headers are injected into outbound HTTP requests during LLM API calls.
- **NATS Transport**: `traceparent` is injected into NATS message headers for agent tool calls and sub-agent handoffs.
- **MCP Bridge**: `traceparent` is injected into the `_meta` object (`CallToolRequestParams._meta`) when invoking tools through `harnx-mcp-bridge`. Native Harnx tool servers running in stdio mode extract context from `request.meta`.

## Binary Coverage Tiers

Tracing support across workspace binaries falls into four tiers:

- **Full instrumentation** (tracer initialization and custom spans): `harnx`, `harnx-worker`, `harnx-serve`, `harnx-mcp-bridge`.
- **Tool servers** (tracer initialization and inbound `tool_exec` server spans): all toolset-server binaries using the shared bootstrap (`harnx-fs-tools`, `harnx-bash-tools`, `harnx-plans-tools`, `harnx-aws-creds`, `harnx-k8s-creds`, `harnx-proxy-auth`, `harnx-claude-hook-tools`, etc.).
- **Init-only** (tracer initialization to export telemetry if `OTEL_*` is set, without custom spans): `harnx-pkg`, `harnx-mcp-remote` (`harnx-mcp-remote` additionally emits one safe startup span in OAuth client-credentials mode, as the positive control for its exclusion policy).
- **Out of scope (untraced)**:
  - `harnx-sandbox-exec`: Short-lived command execution helper without a persistent Tokio runtime required by the batch log exporter.
  - `harnx_tty_probe`: Brief terminal probe utility without a Tokio runtime.
  - `harnx-sandbox-run`: Executed on request-scoped invocation paths without a persistent Tokio runtime.

## Non-Goals & Limitations

- **Cost estimates**: `harnx.gen_ai.cost.usd` comes from the model catalog's prices (OpenTelemetry semantic conventions currently lack a standard cost attribute, per semconv-genai #101). It is an estimate, not an invoice. Cumulative process cost and token metrics remain available via the Prometheus endpoint (see [Prometheus Metrics](metrics.md)).
- **Sampling**: Usage totals built from spans are complete only when every span is kept. A sampler (`OTEL_TRACES_SAMPLER`) or a backend that drops or ages out spans makes them partial.
- **Third-party MCP servers**: External MCP servers that do not process rmcp `_meta` context will complete tool requests normally, but will not attach downstream child spans. The trace degrades gracefully by ending at the `harnx-mcp-bridge` boundary.

## Runnable Example

To export traces to a local collector (such as Jaeger or the OpenTelemetry Collector) listening for OTLP HTTP on port 4318:

1. Start an OTLP-compatible collector on `http://localhost:4318`.
2. Run Harnx with tracing enabled:

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318
export OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
export OTEL_SERVICE_NAME=harnx

harnx prompt "list the files in the current directory"
```

The protocol setting defaults to `http/protobuf` when unset. To export over gRPC instead, set `OTEL_EXPORTER_OTLP_PROTOCOL=grpc` and point `OTEL_EXPORTER_OTLP_ENDPOINT` to the gRPC collector port (4317):

```bash
export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317
export OTEL_EXPORTER_OTLP_PROTOCOL=grpc
export OTEL_SERVICE_NAME=harnx

harnx prompt "list the files in the current directory"
```

The resulting trace in your collector UI shows a connected hierarchy:
`agent_turn` → `llm_call` → `llm_request` (with usage and cost) → `tool_call` → `harnx-fs-tools-server` `tool_exec`.

## Where to set the variables

The CLI and TUI run each turn in a local `harnx-worker` they start, and the worker starts the tool servers. All of them read the same OTLP variables: `harnx` and `harnx-worker` load `.env` from the harnx data directory (`~/.local/share/harnx/.env` on Linux, or `HARNX_ENV_FILE`) before they set up tracing, and child processes inherit the environment. Putting the `OTEL_*` lines in that `.env` therefore configures every local process. Variables already set in the environment win over the file.

A worker reads them when it starts. A worker that is already running, such as the one behind an open TUI or a remote `harnx-worker` deployment, keeps its old settings until it restarts; setting the variables on a frontend doesn't reach it.

When OTLP export is on and a frontend exits, it gives its local worker up to 3 seconds to shut down and flush buffered spans before killing it. Without that, a one-shot `harnx prompt` would lose every span from its turn.

## Local profile: OpenObserve

[OpenObserve](https://openobserve.ai/docs/ingestion/traces/opentelemetry/) accepts OTLP directly, so no collector is needed. With a local instance on its default port and the default organization:

```bash
# ~/.local/share/harnx/.env
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:5080/api/default
OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
OTEL_EXPORTER_OTLP_HEADERS=Authorization=Basic%20<base64 of email:password>
```

Harnx appends `/v1/traces` to the endpoint. Header values are URL-encoded, hence `%20`. Credentials go over cleartext only because the endpoint is loopback; harnx drops them for a cleartext non-loopback endpoint (see [TLS and Credential Protection](#tls-and-credential-protection)).

Spans land in the `default` traces stream. OpenObserve replaces the dots in attribute names with underscores and stores most `harnx_*` attributes as strings, so cast them in SQL. It also derives its own `gen_ai_usage_cost` from its price table, which knows nothing about harnx's model catalog; use `harnx_gen_ai_cost_usd` instead.

Usage and estimated spend per agent and session:

```sql
SELECT harnx_agent_name, harnx_session_id,
       count(*) AS requests,
       sum(gen_ai_usage_input_tokens) AS input_tokens,
       sum(gen_ai_usage_cache_read_input_tokens) AS cache_read_tokens,
       sum(gen_ai_usage_output_tokens) AS output_tokens,
       sum(CAST(harnx_gen_ai_cost_usd AS DOUBLE)) AS cost_usd,
       sum(CASE WHEN harnx_gen_ai_cost_status = 'priced' THEN 0 ELSE 1 END) AS requests_without_cost
FROM "default"
WHERE operation_name = 'llm_request'
GROUP BY harnx_agent_name, harnx_session_id
ORDER BY cost_usd DESC
```

A non-zero `requests_without_cost` means `cost_usd` is incomplete: it counts `partial` requests, whose cost is approximate, along with those that have none.

Requests, retries, failures and latency per model and purpose (`duration` is in microseconds):

```sql
SELECT harnx_gen_ai_model_id, harnx_llm_call_purpose,
       count(*) AS requests,
       sum(CASE WHEN CAST(harnx_llm_attempt AS INT) > 1 THEN 1 ELSE 0 END) AS retries,
       sum(CASE WHEN harnx_llm_outcome = 'ok' THEN 0 ELSE 1 END) AS failed,
       avg(duration) / 1000 AS avg_ms,
       approx_percentile_cont(CAST(harnx_llm_time_to_first_output_ms AS DOUBLE), 0.5) AS p50_first_output_ms
FROM "default"
WHERE operation_name = 'llm_request'
GROUP BY harnx_gen_ai_model_id, harnx_llm_call_purpose
```

Calls that needed more than one request:

```sql
SELECT harnx_llm_call_id, harnx_llm_call_purpose, harnx_gen_ai_model_id,
       harnx_llm_call_attempts, harnx_llm_outcome, duration / 1000 AS ms
FROM "default"
WHERE operation_name = 'llm_call' AND CAST(harnx_llm_call_attempts AS INT) > 1
```

Session IDs are local to an agent, so group by agent and session together. Usage from sub-agents appears under the sub-agent's own session; attributing it to the session that delegated the work isn't supported yet.

## Follow-ups

- **Scaffold instrumentation**: `Engine::run_turn` in `harnx-engine` is inactive scaffold code and will be instrumented when activated.
- **Short-lived helpers**: Tracing can be extended to short-lived helper binaries (`harnx-sandbox-exec`, `harnx-sandbox-run`, `harnx_tty_probe`) if persistent runtime wrappers or custom flush logic are added in the future.
