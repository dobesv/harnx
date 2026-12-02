# Opt-in export of prompt, reply and tool content in harnx trace spans

Issue: https://github.com/dobesv/harnx/issues/3192 (part of #3107)

## Summary

Align harnx spans with OpenTelemetry GenAI semantic conventions and add opt-in, size-capped, JSON-valid content capture (LLM input/output, tool arguments/results) compatible with other harnesses and GenAI-aware backends.

## Context and Design

### Goals

- **G0 Standard span names and identifying attributes** (breaking rename of exported span names):
  - LLM request span (Rust `llm_request`): exported name `chat {gen_ai.request.model}` (bare `chat` if empty); adds `gen_ai.provider.name` from canonical client type (not configured alias). Keeps `gen_ai.operation.name="chat"`, `gen_ai.request.model`, `gen_ai.system`, and existing attributes.
  - Tool call span (Rust `tool_call`): exported name `execute_tool {tool name}` (bare `execute_tool` if empty); adds `gen_ai.operation.name="execute_tool"`, `gen_ai.tool.name`, `gen_ai.tool.call.id`. Keeps `harnx.tool.name`, `harnx.tool.arguments_bytes`.
  - Agent turn span (Rust `agent_turn`): exported name `invoke_agent {agent name}` (bare `invoke_agent` if empty); adds `gen_ai.operation.name="invoke_agent"`, `gen_ai.agent.name`, `gen_ai.conversation.id`. Keeps `harnx.session.id`, `harnx.agent.name`.
  - Unchanged exported names: `llm_call`, `agent_activation`, and `tool_exec` (toolset-server side).
- **G1 Off by default**: No content attributes are recorded or serialized unless capture switches enable them.
- **G2 Switches** (read from process environment):
  - Standard master switch: `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT` (precedence) then `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT`. Case-insensitive `SPAN_ONLY`, `SPAN_AND_EVENT`, and `true` enable all three content kinds; `NO_CONTENT`, `EVENT_ONLY`, `false`, or unrecognized values disable capture (fail closed). harnx emits no GenAI log events.
  - Per-kind overrides (override master switch when set to a recognized value): `HARNX_OTEL_CAPTURE_LLM_INPUT`, `HARNX_OTEL_CAPTURE_LLM_OUTPUT`, `HARNX_OTEL_CAPTURE_TOOL_CONTENT`.
  - `HARNX_OTEL_CAPTURE_MAX_BYTES`: per-attribute byte cap, default `65536`, clamped to `[1024, 262144]`.
  - `HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS`: comma-separated tool-name suffixes appended to the built-in exclusion list.
- **G3 Size without breaking JSON**: Content attributes export as valid JSON strings at most `max_bytes` bytes. Companion attributes report original pre-redaction serialized size (`harnx.<attr>.bytes`), truncation (`harnx.<attr>.truncated`), and omitted array elements (`harnx.<attr>.omitted`, when > 0). Inline binary data (`data:` URIs, base64 payloads, `ToolCall.thought_signature`) is replaced with byte-length placeholders before shrinking.
- **G4 Secrets and redaction**:
  - Built-in credential-tool suffix exclusions (`proxy_auth_environment`, `aws_creds_environment`, `k8s_creds_environment`, `_connect`, `_disconnect`, `_credential_status`) replace arguments and results with `"[excluded]"` on tool spans, LLM input messages, and LLM output tool calls.
  - Middleware `call_next` injections are omitted from `execute_tool` spans: `gen_ai.tool.call.arguments` records model-issued arguments and sets `harnx.tool.arguments_modified=true` when dispatched arguments differ.
  - Non-turn requests (e.g., compaction and title generation) withhold `gen_ai.input.messages` unless inside an explicit turn scope (`LlmCallPurpose::TURN`); compaction summaries sanitize and pre-redact transcripts before rendering (`TraceInput::Redacted`).
- **G5 Export safety**: When any content kind is enabled and `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` is unset or unparseable, batch export size defaults to `clamp(2 MiB / (4 * max_bytes), 1, 512)` (8 at default 64 KiB cap). Explicit positive `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` overrides win.
- **G6 Propagation**: `forward_otel_env` forwards all capture variables to trusted children; `forward_otel_env_without_credentials` explicitly removes them for untrusted children (`harnx-mcp-bridge`).
- **G7 Docs**: `docs/tracing.md`, `docs/environment-variables.md`, `docs/development/tracing.md`, and `.changeset/opt-in-trace-content-export.md`.

### Key Design Decisions

- **U1 / D6**: Model-facing content belongs on `chat` spans (`gen_ai.input.messages` reflects prepared history); `execute_tool` spans reflect leaf execution (model-issued args and materialized leaf result, or trace-only projection for lossless dispatches with user-audience A2UI stripped).
- **D1 / D2**: GenAI attributes are JSON-serialized strings matching the pinned `open-telemetry/semantic-conventions-genai` (`d253b87`) schemas for message arrays, system instructions, and tool definitions; provider-neutral replay projection handles consistent `rounds`, no-rounds, and legacy `sequence` shapes. `finish_reason` / `gen_ai.response.finish_reasons` deferred.
- **D9**: Reply capture runs only on successful completion (cancelled/errored requests omit `gen_ai.output.messages`).
- **D10**: Shape-preserving shrink preserves identity fields (`id`, `name`, `role`, `type`, `mime_type`, `modality`), truncates string payloads down to a 256-byte floor, then drops oldest `input.messages` (keeping `tool_call`/`tool_call_response` pairs together), trailing parts/definitions, or replaces whole tool values with `"[omitted N bytes]"`.

## Tasks

- [x] **T1: Standard span names and identifying attributes** — Exported names `chat {model}`, `execute_tool {tool}`, `invoke_agent {agent}` via `otel.name` at span creation; `gen_ai.provider.name` from canonical client type; `llm_call`, `agent_activation`, and `tool_exec` unchanged.
- [x] **T2: Capture configuration and JSON-shrinking helpers in `harnx-core`** — `TraceContentCapture`, linear `data:` URI and inline-binary redactors, shape-preserving shrinker, recorder helpers, and vendored semconv schema validation tests.
- [x] **T3: LLM request/reply content on the chat span** — `chat_content` projection and recording on `llm_request` spans for streaming and non-streaming requests; non-consuming `SseHandler::buffered_reply` accessors; fail-closed non-turn input withholding.
- [x] **T4: Tool argument/result content on the execute_tool span** — `ToolContentTrace` recording model-issued args, `harnx.tool.arguments_modified`, and materialized/lossless leaf results; middleware `call_next` credential exclusion.
- [x] **T5: Telemetry propagation and export safety** — Trusted vs. untrusted capture env var forwarding and content-safe `BatchConfig` sizing, verified end-to-end with `FakeGrpcCollector`.
- [x] **T6: Documentation and changeset** — User docs (`docs/tracing.md`, `docs/environment-variables.md`), contributor invariants (`docs/development/tracing.md`), and `.changeset/opt-in-trace-content-export.md`.

## Decisions and learnings

- **User-audience vs. model-visible content**: User-audience blocks are UI-only tool output (A2UI surfaces or display summaries), not secret data. `execute_tool` spans omit user-audience UI blocks per D6, while `chat` spans keep whatever blocks actually reached the model (including user-audience summaries when compaction falls back to them).
- **Simplified `data:` URI scanning**: After review round 4, user decision standardized `data:` URI detection to a linear scan from case-insensitive `data:` to the first literal `,`, with no `%XX` decoding anywhere. Escaped variants (`data%3A...`, `data\u003a...`) and raw base64 inside generic MCP `text`/`_meta` are documented as known redaction boundaries.
- **Shared redactor across traces and compaction**: `walk_data_uris` / `DataUriRules` and `is_mime_token` are shared between `harnx_core::trace_capture::redact` and `harnx_runtime::config::compaction::media`. Compaction redacts structured JSON values before rendering and marks pre-redacted strings with `TraceInput::Redacted` so valid JSON strings starting with `"data:..."` are not rewritten textually.
- **Upstream tool-call schema deviation**: At pinned semconv commit `d253b87`, `gen-ai-tool-call-arguments.json` and `gen-ai-tool-call-result.json` require JSON objects, whereas D1/D10 emit JSON strings for plain-text tool outputs and `"[omitted N bytes]"`. Documented in fixture README and `docs/tracing.md`.
- **Unfiltered title and compaction replies**: Replies to title-generation and compaction requests are recorded unfiltered when `HARNX_OTEL_CAPTURE_LLM_OUTPUT` is enabled (documented; open question for maintainer).
- **OpenObserve check**: OpenObserve LLM-view decoding remains unverified because no Docker daemon was available in the environment.
