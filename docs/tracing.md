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

Spawned child processes inherit allowlisted `OTEL_*` variables and content-capture switches according to trust. Trusted children (such as native NATS tool servers) receive allowlisted `OTEL_*` variables, credential headers, and all `OTEL_INSTRUMENTATION_GENAI_CAPTURE_*` / `HARNX_OTEL_CAPTURE_*` switches; `OTEL_SERVICE_NAME` is stripped so each tool server names itself independently (e.g., `harnx-bash-tools-server`). Untrusted children (external MCP servers launched through `harnx-mcp-bridge`) have OTLP credential headers and all content-capture switches explicitly removed, even if inherited from the parent environment.

See [Opt-In Content Capture](#opt-in-content-capture) for prompt, reply, and tool content switches, byte caps, credential exclusions, and batch sizing.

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

Harnx emits six main span types across an execution trace. The agent-turn, provider-request, and agent-side tool-call spans follow the OpenTelemetry GenAI semantic conventions:

- `invoke_agent {agent}` (or bare `invoke_agent` when no agent is resolved; Kind: `INTERNAL`): Root span covering a single agent turn.
- `llm_call` (Kind: `INTERNAL`): One logical model call, such as a turn's next reply, a title or a compaction summary. It covers every retry and fallback for that call, including backoff waits. Kept as `llm_call` because it is an internal retry wrapper with no GenAI semantic-convention equivalent.
- `chat {model}` (or bare `chat` when the model name is empty; Kind: `CLIENT`): One provider request. A call that is retried or falls back to another model has one `chat {model}` span per attempt, all children of the same `llm_call`.
- `execute_tool {tool}` (or bare `execute_tool` when the tool name is empty; Kind: `CLIENT`): Agent-side leaf span covering a tool execution dispatch.
- `tool_exec` (Kind: `SERVER`): Server-side span emitted by a tool server during tool execution. Kept as `tool_exec` because renaming it to `execute_tool` would double-count tool executions in GenAI trace analyzers alongside the agent-side `execute_tool {tool}` client span.
- `agent_activation` (Kind: `CONSUMER`): Worker-side span when a sub-agent turn is picked up over NATS. Kept as `agent_activation` because there is no GenAI semantic-convention equivalent.

> **Migration note (exported span names):** Earlier releases exported spans as `agent_turn`, `llm_request`, and `tool_call`. They are now exported as `invoke_agent {agent}`, `chat {model}`, and `execute_tool {tool}` (bare operation name when the agent, model, or tool is empty). Update existing trace queries and dashboards to match. Inside `harnx` itself, the underlying Rust `tracing` span names (`agent_turn`, `llm_request`, `tool_call`) remain unchanged so `RUST_LOG` filters and `harnx.log` output keep working.

### Model call attributes

`chat {model}` is the accounting unit: each provider request appears exactly once, with its own usage and cost, whether it succeeded or not. Sum `chat` rows to total usage; don't add `llm_call` rows to them.

Identity, on both `llm_call` and every `chat {model}` span inside it, so a backend can group requests without joining spans:

- `harnx.llm.call.id`: UUID of the logical call.
- `harnx.llm.call.purpose`: `turn`, `title` or `compaction`.
- `harnx.session.id`, `harnx.agent.name`: The session's local ID and the agent that made the call, when there is one.

On `chat {model}`:

- `gen_ai.operation.name`: `chat`.
- `gen_ai.provider.name`: Standard provider identifier mapped from the client's type (`ClientConfig::type_name()`), never from the user-configured client alias (`gen_ai.system`). For example, a Bedrock client named `aws-prod` reports `aws.bedrock`. Mappings: `openai` and `codex` → `openai`, `claude` → `anthropic`, `gemini` → `gcp.gemini`, `vertexai` → `gcp.vertex_ai`, `bedrock` → `aws.bedrock`, `azure-openai` → `azure.ai.openai`, `cohere` → `cohere`; other client types (such as `llama-server` and OpenAI-compatible providers) report their harnx client type name. Custom clients using the trait default omit this attribute.
- `gen_ai.system`: User-configured client name (alias) for backward compatibility.
- `gen_ai.request.model`: Model name actually called, so a fallback request names the fallback.
- `harnx.gen_ai.model.id`: The same model as `client:model`.
- `harnx.llm.attempt`: 1-based attempt number within the call. Retries, the retry after repetitive output and fallback models all count.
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

When content capture is enabled, `chat {model}` also carries `gen_ai.system_instructions`, `gen_ai.input.messages`, `gen_ai.tool.definitions`, and (on `ok` outcomes) `gen_ai.output.messages` with their `harnx.<attr>.*` companion attributes. See [Opt-In Content Capture](#opt-in-content-capture).

On `llm_call`, when it ends:

- `harnx.llm.call.attempts`: How many provider requests the call sent.
- `harnx.llm.outcome`: `ok`, `error`, or `cancelled` (aborted, or dropped before it finished; a dropped call has no `harnx.gen_ai.model.id`).
- `harnx.gen_ai.model.id`: The model that produced the reply, after any fallback.

### Agent turn and tool attributes

On `invoke_agent {agent}`:

- `gen_ai.operation.name`: `invoke_agent`.
- `gen_ai.agent.name`: Resolved agent name, when known.
- `gen_ai.conversation.id`: Harnx session ID, when running in a session.
- `harnx.session.id`, `harnx.agent.name`: Legacy harnx identity attributes (kept for compatibility).

On `execute_tool {tool}`:

- `gen_ai.operation.name`: `execute_tool`.
- `gen_ai.tool.name`, `harnx.tool.name`: Tool name.
- `gen_ai.tool.call.id`: Tool call ID, when present and non-empty.
- `harnx.tool.arguments_bytes`: Serialized byte length of the arguments dispatched to the tool provider.
- `harnx.tool.arguments_modified`: `true` when tool content capture is enabled and middleware modified the dispatched arguments away from the caller-issued arguments. Omitted otherwise.
- `otel.status_code`: `ERROR` if the tool provider dispatch returned an error.

When tool content capture is enabled, `execute_tool {tool}` also carries `gen_ai.tool.call.arguments` and (for completed dispatches) `gen_ai.tool.call.result` with their `harnx.<attr>.*` companion attributes. See [Opt-In Content Capture](#opt-in-content-capture).

## Opt-In Content Capture

Content capture is **off by default**: when no capture variable is set, spans carry metadata only and no prompt, reply, or tool payload is projected or serialized.

> **Privacy warning:** Enabling content capture writes prompts, system instructions, tool schemas, model replies, tool arguments, and tool results — everything the model saw and produced, minus the excluded credential paths described below — into your trace backend. Keep capture off unless your trace backend's access controls, retention, and network transport match the sensitivity of your sessions.

> **Cleartext transport:** Captured content goes to the collector exactly as the endpoint says. With an `http://` endpoint it crosses the network unencrypted. Harnx strips credential headers for cleartext non-loopback endpoints (see [TLS and Credential Protection](#tls-and-credential-protection)), but it doesn't hold back span content. Use an `https://` endpoint for any collector that isn't on the same host.

### Capture Switches & Precedence

All capture variables are read from the process environment (including `~/.local/share/harnx/.env` or `HARNX_ENV_FILE`) once at process startup:

- **`OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT`**: Standard OpenTelemetry GenAI master switch. Case-insensitive values:
  - `SPAN_ONLY`, `SPAN_AND_EVENT`, `true`: Enable all three content kinds (`llm_input`, `llm_output`, `tool_content`).
  - `NO_CONTENT`, `EVENT_ONLY`, `false`: Keep all three kinds off.
  - Any other non-empty value: Logs a warning and keeps capture off (fail closed).
- **`OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT`**: Legacy standard switch, consulted only when `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT` is unset or empty/whitespace. Accepts the same values.
- **`HARNX_OTEL_CAPTURE_LLM_INPUT`**: Per-kind override for `gen_ai.system_instructions`, `gen_ai.input.messages`, and `gen_ai.tool.definitions` on `chat` spans.
- **`HARNX_OTEL_CAPTURE_LLM_OUTPUT`**: Per-kind override for `gen_ai.output.messages` on `chat` spans.
- **`HARNX_OTEL_CAPTURE_TOOL_CONTENT`**: Per-kind override for `gen_ai.tool.call.arguments`, `gen_ai.tool.call.result`, and `harnx.tool.arguments_modified` on `execute_tool` spans.
- **`HARNX_OTEL_CAPTURE_MAX_BYTES`**: Per-attribute cap on the serialized JSON string in bytes. Default: `65536` (64 KiB). Clamped to `[1024, 262144]` (1 KiB to 256 KiB). Non-numeric, negative, or `0` values log a warning and fall back to `65536`; out-of-range values log a warning and clamp to the nearest bound.
- **`HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS`**: Comma-separated list of tool-name suffixes added to the built-in credential exclusion list (entries are trimmed; empty entries are ignored).

A capture variable whose value isn't valid Unicode counts as set to an unrecognized value: it logs a warning and fails closed (the master switch or that kind stays off, and the byte cap falls back to `65536`). An exclusion list that isn't valid Unicode, or that contains the replacement character U+FFFD, can't be matched reliably, so it turns off all content capture and logs a warning.

**Precedence and log events:**
- `HARNX_OTEL_CAPTURE_LLM_INPUT`, `HARNX_OTEL_CAPTURE_LLM_OUTPUT`, and `HARNX_OTEL_CAPTURE_TOOL_CONTENT` accept `1`/`true`/`yes`/`on` (on) and `0`/`false`/`no`/`off` (off), case-insensitive. When set to a recognized value, a per-kind switch overrides the master switch (for example, `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT=SPAN_ONLY` with `HARNX_OTEL_CAPTURE_LLM_INPUT=0` captures only replies and tool content; leaving the master unset and setting `HARNX_OTEL_CAPTURE_TOOL_CONTENT=1` captures only tool content). When unset or empty, a kind inherits the master switch; any unrecognized value logs a warning and disables that kind.
- Harnx emits span attributes only and does not emit OpenTelemetry GenAI log events (`gen_ai.client.inference.operation.details`). As a result, `EVENT_ONLY` captures nothing, and `SPAN_AND_EVENT` behaves identically to `SPAN_ONLY`.

### Captured Attributes & Shapes

Because the Rust `tracing`-to-OpenTelemetry bridge exports string attributes rather than structured `AnyValue`s, harnx serializes each GenAI content attribute as a compact **JSON string** (matching Gemini CLI, GitHub Copilot CLI, and Goose, and decoded as structured JSON by OpenObserve, Langfuse, Grafana, Datadog, and Arize AX).

**Model-facing vs. leaf-tool semantics:**
- **`chat {model}` spans represent what the model saw and replied.** `gen_ai.input.messages` is a provider-neutral projection of the prepared request history (after tool middleware, result materialization/finalization, and session compaction/reshaping). It does not reproduce provider-specific wire quirks from individual provider adapters.
- **`execute_tool {tool}` spans represent leaf execution**, not a single wrapper around the model-facing tool call. Without middleware, one model call produces one `execute_tool` span. With middleware, each `call_next` dispatch and each `tools.*` inner call emits its own leaf `execute_tool` span.

On `chat {model}`:
- `gen_ai.system_instructions` (`HARNX_OTEL_CAPTURE_LLM_INPUT`): JSON array of `text`, `blob`, or `uri` parts extracted from leading system messages (omitted when there are no leading system messages).
- `gen_ai.input.messages` (`HARNX_OTEL_CAPTURE_LLM_INPUT`): JSON array of `{role, parts}` objects for non-system messages (`user`, `assistant`, `tool`):
  - Text parts: `{"type": "text", "content": "..."}`.
  - A plain `tool`-role message (text rather than tool-call rounds) names no tool to check against the exclusion list, so its content reads `[excluded]`.
  - Reasoning parts: `{"type": "reasoning", "content": "..."}`.
  - Text and reasoning parts: the payload run of every `data:` URI inside the text becomes `[omitted N bytes]`. Only the payload run right after the comma is replaced, so text after it stays (see [What is never exported](#what-is-never-exported) for what counts as a URI and its payload).
  - Image parts: inline `data:` URIs (scheme matched in any case, so `DATA:` too) become `{"type": "blob", "modality": "image", "mime_type": "...", "content": "[omitted N bytes]"}` (`mime_type` omitted if absent); non-`data:` URLs become `{"type": "uri", "modality": "image", "uri": "..."}`, with the payload of any `data:` URI inside the URL (in its query string, for example) replaced. A query or fragment value that starts with a `data:` URI is taken to be that URI whole, so its payload is replaced up to the next `&` or `#` whatever it holds: `?image=data:,one(two)three` becomes `?image=data:,[omitted 13 bytes]`. Elsewhere in the URL, including a URI that starts partway into a value, the usual payload boundary below applies; where such a payload overlaps a value's replaced payload, the two are replaced together, so nothing either would replace is kept.
  - Tool-call rounds: when per-round counts match the stored results, each round becomes an `assistant` message (optional `reasoning`/`text` parts plus `tool_call` parts `{"type": "tool_call", "id"?, "name", "arguments", "thought_signature"?}`) followed by a `tool` message (`tool_call_response` parts `{"type": "tool_call_response", "id"?, "response"}` and any tool-result images; an excluded tool's images are left out). Otherwise, all calls appear in one `assistant` message followed by one `tool` message with all responses in stored order. A `thought_signature` is replaced by `"[omitted N bytes]"`.
- `gen_ai.tool.definitions` (`HARNX_OTEL_CAPTURE_LLM_INPUT`): JSON array of `{"type": "function", "name", "description", "parameters"}` (omitted when no tools are offered). The payload of any `data:` URI in a tool's name or description, or in a prose string of its schema (a `description`, `title`, `default` or `examples` value, for example), becomes `"[omitted N bytes]"`; schema fields named `blob` or `base64` are kept. A payload anywhere else in the schema, such as a property name or a `required`, `enum` or `const` literal, can't be replaced without renaming a property or making two literals equal, so that tool's `parameters` is recorded as `null` instead.
- `gen_ai.output.messages` (`HARNX_OTEL_CAPTURE_LLM_OUTPUT`): JSON array containing one `assistant` message (`{"role": "assistant", "parts": [...]}`) with `reasoning`, `text`, and `tool_call` parts.
  - **Success only:** `gen_ai.output.messages` is recorded only when `harnx.llm.outcome = "ok"`. Errored or cancelled requests (including streaming requests aborted mid-stream with buffered text) never emit `gen_ai.output.messages`.
  - **Tool values on the chat span** (`arguments` and `response` above, in input and output) go through the same inline-binary redaction as `execute_tool` spans; see [What is never exported](#what-is-never-exported). The two differ in which user-audience blocks they keep: the chat span keeps whatever the provider request carried, as described there.
  - **Compaction requests:** a compaction summary request sends the model one flattened transcript in which tool calls and results are plain text. Its `chat` span doesn't record that text. Instead, `gen_ai.input.messages` carries a rendering of the same transcript, fitted the same way, in which an excluded tool's arguments and result read `[excluded]`, a plain `tool`-role message's text also reads `[excluded]`, since it names no tool to check against the exclusion list, and every other tool call's arguments and result are rendered from values passed through the chat span's redaction in [What is never exported](#what-is-never-exported). Those values are redacted as structured JSON before the transcript is rendered, so inline binary fields and `data:` URL payloads read `[omitted N bytes]`. The summarizer's own copy is not passed through this redaction: it gets the transcript with `data:` URLs and MCP `image`/`audio` `data` fields replaced by `[<mime> data: N bytes]` (including those inside JSON held in a string, such as string-form tool arguments), but with credential tools, `blob`/`base64`/`encoding: base64` fields and A2UI resources as the model saw them. Tool content with no redacted rendering (the transcript was built while input capture was off) reads `[content omitted]`, and if harnx can't produce the rendering at all, the span records no input content for that request. The transcript is a single text part, so its `harnx.gen_ai.input.messages.bytes` measures the redacted rendering, not the original tool payloads.
  - **Other non-turn requests record no input:** only a turn's own requests (`harnx.llm.call.purpose = turn`) record their request messages directly. Any other purpose, including session title generation (`title`) and any purpose added later, records `gen_ai.system_instructions` and `gen_ai.input.messages` only when its caller supplies a redacted copy, as compaction does. Title requests don't, so their `chat` spans withhold `gen_ai.system_instructions` and `gen_ai.input.messages`; they still carry the reply (`gen_ai.output.messages`) and, when the request offers tools, `gen_ai.tool.definitions`. Title and compaction replies are recorded as the model returned them, with only `data:` URI payloads replaced, so a generated title or summary can repeat sensitive text from the conversation even while input capture is off. A model call made outside any purpose scope is treated the same way: only a call explicitly marked as a turn records its input directly.
  - **No finish reasons yet:** Neither per-message `finish_reason` nor `gen_ai.response.finish_reasons` is emitted yet (deferred until provider client outputs expose finish reasons).

On `execute_tool {tool}` (`HARNX_OTEL_CAPTURE_TOOL_CONTENT`):
- `gen_ai.tool.call.arguments`: JSON-serialized **caller-issued** arguments (model-issued arguments for direct dispatches and middleware `call_next` dispatches; script-supplied arguments for `tools.*` inner calls). Arguments added or rewritten by middleware before `call_next` are never exported here; when the dispatched arguments differ from the recorded ones, `harnx.tool.arguments_modified = true` is set.
- `gen_ai.tool.call.result`: JSON-serialized materialized leaf result for completed dispatches:
  - Standard dispatches record the materialized output (`user_surfaces` stripped, empty `Null` turned into `"DONE"`, and recoverable failures recorded as `{"is_error": true, "error": ..., "partial_result"?: ...}`).
  - Lossless dispatches (`tools.*` inner and operator calls) keep their raw output at runtime and JSON `null` stays `null`; `user_surfaces` is never recorded.
  - Both kinds, and the arguments, go through the redaction described in [What is never exported](#what-is-never-exported).
  - Fatal errors and suspended (`InputRequired`) dispatches record arguments only and omit `gen_ai.tool.call.result`.
- **Schema deviation for tool arguments/results:** Upstream GenAI schemas (`open-telemetry/semantic-conventions-genai` at commit `d253b87`) type `gen_ai.tool.call.arguments` and `gen_ai.tool.call.result` as JSON objects (`{"type": "object"}`), whereas harnx records plain-text tool output as a JSON string, lossless null output as `null`, excluded tools as `"[excluded]"`, and unshrinkable oversized tool values as `"[omitted N bytes]"`.

### Size Caps, Shrinking & Companion Attributes

Every captured attribute `<attr>` is bounded to `HARNX_OTEL_CAPTURE_MAX_BYTES` bytes of valid JSON and accompanied by:

- **`harnx.<attr>.bytes`** (`i64`): Original compact-JSON byte size **before** inline binary placeholders, credential exclusion, and shrinking. Size is measured after removing the blocks that span leaves out (see [What is never exported](#what-is-never-exported)) and `user_surfaces`, so it describes the value the span represents; this holds for an excluded tool's value too. A compaction request's `gen_ai.input.messages` is the exception: it is already a redacted text rendering, so its size counts the placeholders (see *Compaction requests* above).
- **`harnx.<attr>.truncated`** (`bool`): `true` when shrinking cut a string, dropped an array element, or replaced an oversized tool value with `"[omitted N bytes]"`; `false` otherwise. Replacing inline binary data with placeholders or replacing a credential tool's payload with `"[excluded]"` does **not** by itself set `truncated` to `true`.
- **`harnx.<attr>.omitted`** (`i64`, present only when `> 0`): Number of array elements dropped during shrinking — `messages` for `gen_ai.input.messages`, `parts` for `gen_ai.system_instructions` and `gen_ai.output.messages`, and definitions for `gen_ai.tool.definitions`. Never emitted for `gen_ai.tool.call.arguments` or `gen_ai.tool.call.result`.

When a serialized value exceeds the byte cap, harnx shrinks it while preserving valid JSON and identity fields (`role`, `type`, `id`, `name`, `mime_type`, `modality`, plus JSON Schema structural keywords `type`, `$ref`, `$id`, `$schema`, `pattern`, `format`, `required`, and `enum`/`const` literals of any type inside tool `parameters`):

1. **String cutting first:** Payload strings (`content` in `text`/`reasoning` parts, string leaves inside `tool_call.arguments` and `tool_call_response.response`, tool definition `description` and non-keyword string leaves in `parameters`, and all string leaves in tool arguments/results) are cut on a UTF-8 character boundary to a common per-string budget, appending `…[truncated N bytes]` (`N` = bytes removed from that string), with a minimum kept floor of `256` bytes before the marker.
2. **Attribute-specific omission if cutting at the 256-byte floor still exceeds the cap:**
   - `gen_ai.input.messages`: Drops whole messages from the **oldest** end, keeping an assistant `tool_call` message and its immediately following `tool` response message(s) together as a unit.
   - `gen_ai.system_instructions`, `gen_ai.tool.definitions`, `gen_ai.output.messages`: Drops trailing elements (parts from the end, last message first for `gen_ai.output.messages`; trailing parts/definitions otherwise), falling back to `[]` if identity fields alone exceed the budget.
   - `gen_ai.tool.call.arguments` / `gen_ai.tool.call.result`: Replaces the whole value with the JSON string `"[omitted N bytes]"` (where `N` is the serialized byte size before replacement), setting `truncated = true` (`omitted` stays `0` and is not emitted).

### What is never exported

The `chat` span's tool-call `arguments` and `response` values and the `execute_tool` span's `gen_ai.tool.call.arguments` and `gen_ai.tool.call.result` pass through the same redaction step, with one difference in which user-addressed blocks are left out:

- **UI content the model doesn't receive is left out.** These rules keep spans faithful to what each side saw; they aren't a privacy filter, so don't rely on an audience annotation to keep data out of traces.
  - On `chat` spans, which show what the model received: a plain block whose `annotations.audience` lists `"user"` (for example the summary text `harnx-fetch-tools` and `harnx-attachment-tools` attach for the client) stays, because providers serialize the whole tool output into the request and the model reads it. Only A2UI resources (`application/a2ui+json`) addressed to the user are removed. The engine moves such resource blocks from the top level of the tool output's `content` array into `user_surfaces` before the request is built, so the model never gets those. The span also removes user-addressed A2UI blocks held as array entries elsewhere in the output, which the engine leaves in place and the provider request still carries. One held as a plain object field, outside any array, is kept.
  - On `execute_tool` spans: every block meant only for the client is removed, at any depth: any object held as an array entry whose `annotations.audience` lists `"user"` without `"assistant"`, and any A2UI resource held as an array entry whose audience lists `"user"`. That includes such blocks inside JSON held in a string (an MCP `text` block that is itself a tool result, for example); the string is recorded again without them.
- **Inline binary data becomes `"[omitted N bytes]"`**: MCP `image`/`audio` `data` (including the materialized image description on standard dispatches), any `blob` or `base64` string field, the `content` or `data` string of an object whose `encoding` is `base64` (the `attachment_create` argument shape), and the payload run of every `data:` URI inside any string or object key. When two keys in one object differ only in a payload, so they'd become the same key, the later ones get a ` #2`, ` #3`, ... suffix and every value is kept. A URI is the scheme `data:` in any case, then metadata up to the first literal `,`, then the payload. The URI doesn't have to declare `;base64`. The metadata may hold quotes, apostrophes, backslashes and `<`, `>` (`data:image/png;name=O'Brien.png;base64,...` and `data:text/plain;charset="utf-8",...` both count); whitespace or a control byte before the comma means it isn't a URI, so one written with a raw space in its parameters isn't recognized. Nothing is percent-decoded, so `%2C` in the metadata doesn't end it. Each string is searched on its own, and a string holding well-formed JSON is searched through its parsed strings, so a JSON quote can't join two strings into one URI. The one exception is text that looks like JSON but doesn't parse (cut short, or nested deeper than the parser allows): it's searched as plain text, where a URI's metadata can run past a closing quote to the next comma. That can replace text after the URI, and a URI whose comma is written as a JSON escape (`\u002c`) isn't found there.
- **Only the payload run is replaced**: the run of URI characters right after the comma. For a URI whose metadata ends in `;base64` that's `[A-Za-z0-9+/_=%-]` (base64, base64url, padding and percent escapes). For any other URI it also includes `.~!$&*,;:?#@`, the other characters a URI may hold unescaped, except quotes, parentheses and brackets, which often surround a URI in prose or JSON; trailing `.`, `,`, `;`, `:`, `!` and `?` are treated as sentence punctuation and left out. So `data:image/svg+xml,%3Csvg%3Eprivate.diagram%3C%2Fsvg%3E` is replaced whole, while in `data:image/png;base64,QUJD.extra` only `QUJD` is. Any other byte ends the run, and whatever follows is exported. In `data:text/plain,hello world` only `hello` is replaced and ` world` stays. Another `data:` scheme ends a base64 run; it ends any other run only when it starts a URI of its own (its metadata reaches a comma), so in `data:,leftdata:sample` the whole of `leftdata:sample` is replaced. A string that is just one URI, apart from whitespace around it, has no prose to leave alone: there a non-base64 payload runs over every byte up to the trailing whitespace (or the next URI), quotes, parentheses and trailing punctuation included, so all of `one(two)three` in `data:text/plain,one(two)three` is replaced. Base64 wrapped across lines is replaced up to its first line break only.
- **JSON held in a string is redacted as JSON**: some providers deliver tool arguments as a JSON string rather than an object. A string that parses as a JSON object or array gets the rules above applied to its parsed value (its `data:` URIs are found in its parsed strings and keys) and is recorded as a string again; it's kept as written when nothing in it changed. If that JSON repeats a key in any object, the whole string becomes `"[omitted N bytes]"`, since the parsed copy keeps only one of the values. A JSON string nested inside another value, such as JSON in an MCP `text` block, gets the same treatment as a root string: its binary fields and `data:` URIs are replaced (it's replaced whole if it repeats a key), and it's kept as written when nothing in it changed. A string that doesn't parse keeps the `data:` URI rule only.
- **What isn't recognized:** binary data held as text outside the fields above is exported as is unless it's written as a `data:` URI. That includes base64 embedded in the `text` of an MCP `content[]` block or in a `_meta` string (unless that text is JSON with the base64 in one of the fields above), raw base64 pasted into a message, other encodings (hex, base32), percent-encoded URIs (`data%3Aimage%2Fpng%3Bbase64%2C...`, as found in another URL's query string), whose escaped scheme isn't recognized.

### Credential Exclusion & Security Guarantees

Tools whose names match a built-in credential suffix (`proxy_auth_environment`, `aws_creds_environment`, `k8s_creds_environment`, `_connect`, `_disconnect`, `_credential_status`), the exact built-in name `environment`, or any suffix in `HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS` have their arguments and results replaced with `"[excluded]"` across every capture path: on their own `execute_tool` span, inside `gen_ai.input.messages` (including the transcript of a compaction request), and inside `gen_ai.output.messages`. Title requests don't record their system instructions or input messages, so no tool content appears there; their tool definitions and reply are recorded as on other requests. An excluded tool's result images are left out of the `chat` span. On `execute_tool` spans and in the structured `chat` span messages, the `.bytes` attribute still records the pre-exclusion size, measured without the blocks that span leaves out; in a compaction transcript the excluded value counts as the `[excluded]` placeholder.

- **The `environment` alias:** credential tool servers (`harnx-aws-creds` and similar) also register their tool under the raw NATS name `environment`, which carries none of the credential suffixes. Harnx excludes that exact name. It doesn't exclude names that merely contain or end in `environment` (such as `deploy_environment`), so an unrelated tool literally named `environment` is also excluded; rename it if you need its content in traces.
- **Suffix-matching limitation:** Matching by suffix catches package- and config-prefixed names such as `pkg__aws_creds_environment`. However, if a credential tool or MCP server is renamed or aliased so that the suffix is lost, built-in exclusion will not match it; add its suffix or full name to `HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS`.
- **Scope of the security guarantee:**
  - **Enforced:** (a) excluded tools' arguments and results are replaced with `"[excluded]"` across all capture paths, and (b) effective `call_next` arguments injected by tool middleware (such as credentials merged by `aws-creds`, `k8s-creds`, or `proxy-auth` middleware) are omitted from `execute_tool` spans.
  - **Not protected:** Credentials that a middleware script passes as arguments to other, non-excluded `tools.*` inner calls, and secrets that a non-excluded tool echoes in its result (for example, `env` output from `bash_exec` run with injected credentials, which the model also sees). Harnx performs no general secret scanning across prompts, replies, or tool output.

### Export Batch Sizing & Propagation

- **Automatic batch sizing:** When any content capture kind is enabled and `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` is unset, unparseable (as the SDK parses it: a plain non-negative integer, no surrounding spaces), or `0`, harnx sets the OpenTelemetry SDK's `max_export_batch_size` to `clamp(2 MiB / (4 × max_bytes), 1, 512)` (with the default `65536`-byte cap, batch size is `8`). Budgeting `4 × max_bytes` per span (the worst case on a `chat` span with four content attributes) keeps each export batch well under the 4 MiB default gRPC message limit. Other `OTEL_BSP_*` settings (such as `OTEL_BSP_MAX_QUEUE_SIZE` and `OTEL_BSP_SCHEDULE_DELAY`) retain the SDK's defaults and env overrides, including clamping batch size to queue size.
- **User overrides:** Only `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` set to a positive integer bypasses harnx's safety sizing; keeping batches within your collector's payload limit is then your responsibility. Other `OTEL_BSP_*` variables don't affect it.
- **Queue memory:** Spans wait in the SDK's export queue (`OTEL_BSP_MAX_QUEUE_SIZE`, default 2048 spans) until exported. With capture on, each queued span can hold up to four content attributes of `HARNX_OTEL_CAPTURE_MAX_BYTES` each, so a full queue can approach 2048 × 4 × the cap: about 512 MiB at the default 64 KiB cap and 2 GiB at the 256 KiB maximum. The queue only fills when the collector is slow or unreachable; lower `OTEL_BSP_MAX_QUEUE_SIZE` or the cap if that matters on your host.
- **Child process propagation:** All seven capture variables (`OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT`, `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT`, `HARNX_OTEL_CAPTURE_LLM_INPUT`, `HARNX_OTEL_CAPTURE_LLM_OUTPUT`, `HARNX_OTEL_CAPTURE_TOOL_CONTENT`, `HARNX_OTEL_CAPTURE_MAX_BYTES`, `HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS`) are forwarded to trusted children (native NATS tool servers) when set, and explicitly removed from untrusted children (external MCP servers launched via `harnx-mcp-bridge`), even when already present in the environment. Tool servers' `tool_exec` spans do not currently read these switches or capture content.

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

The resulting trace in your collector UI shows a connected hierarchy. Model calls and tool calls are siblings under the turn:

- `invoke_agent <agent>` → `llm_call` → `chat <model>` (with usage and cost)
- `invoke_agent <agent>` → `execute_tool <tool>` → `harnx-fs-tools-server` `tool_exec`

Tool middleware spans (`tool_middleware_chain`, `tool_middleware`) can sit between `invoke_agent` and `execute_tool`.

## Where to set the variables

The CLI and TUI run each turn in a local `harnx-worker` they start, and the worker starts the tool servers. All of them read the same OTLP variables: `harnx` and `harnx-worker` load `.env` from the harnx data directory (`~/.local/share/harnx/.env` on Linux, or `HARNX_ENV_FILE`) before they set up tracing, and trusted child processes receive allowlisted `OTEL_*` and content-capture settings. Putting the `OTEL_*` and `HARNX_OTEL_CAPTURE_*` lines in that `.env` therefore configures every local process. Variables already set in the environment win over the file.

A worker reads them when it starts. A worker that is already running, such as the one behind an open TUI or a remote `harnx-worker` deployment, keeps its old settings until it restarts; setting the variables on a frontend doesn't reach it.

When OTLP export is on and a frontend exits, it gives its local worker up to 3 seconds to shut down and flush buffered spans before killing it. Without that, a one-shot `harnx prompt` would lose every span from its turn.

## Local profile: OpenObserve

[OpenObserve](https://openobserve.ai/docs/ingestion/traces/opentelemetry/) accepts OTLP directly, so no collector is needed. With a local instance on its default port and the default organization:

```bash
# ~/.local/share/harnx/.env
OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:5080/api/default
OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf
OTEL_EXPORTER_OTLP_HEADERS=Authorization=Basic%20<base64 of email:password>
# Optional: also export prompts, replies and tool payloads on spans
# OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT=SPAN_ONLY
```

Harnx appends `/v1/traces` to the endpoint. Header values are URL-encoded, hence `%20`. Credentials go over cleartext only because the endpoint is loopback; harnx drops them for a cleartext non-loopback endpoint (see [TLS and Credential Protection](#tls-and-credential-protection)).

Spans land in the `default` traces stream. OpenObserve replaces the dots in attribute names with underscores. GenAI content attributes (`gen_ai_input_messages`, `gen_ai_output_messages`, `gen_ai_system_instructions`, `gen_ai_tool_definitions`) are JSON strings, but OpenObserve's handling of them in its LLM view hasn't been verified. OpenObserve stores most `harnx_*` attributes as strings, so cast them in SQL. It also derives its own `gen_ai_usage_cost` from its price table, which knows nothing about harnx's model catalog; use `harnx_gen_ai_cost_usd` instead.

Exported `chat` spans carry the model name (`chat <model>`), or are named just `chat` when the model name is empty, so match both: `(operation_name = 'chat' OR operation_name LIKE 'chat %')`. Spans exported by harnx versions before the GenAI span names were called `llm_request`; while a stream still holds both, add `OR operation_name = 'llm_request'` to the queries below.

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
WHERE (operation_name = 'chat' OR operation_name LIKE 'chat %')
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
WHERE (operation_name = 'chat' OR operation_name LIKE 'chat %')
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
