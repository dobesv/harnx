# Opt-in export of prompt, reply and tool content in harnx trace spans

Align harnx spans with OTel GenAI semconv names/attributes and add opt-in, size-capped, JSON-valid content capture (LLM input/output, tool arguments/results) compatible with other harnesses and GenAI-aware backends.

## Summary
harnx trace spans previously carried metadata only and used harnx-specific names (`llm_request`, `tool_call`, `agent_turn`). Studying context composition, repeated tool output, or prompt wording in a trace backend such as OpenObserve required a separate `harnx dump session` per span, and tools built for other agent harnesses' traces did not recognize harnx spans.

This work does two things (PR #3235 merged the initial implementation; this follow-up branch delivers the user-approved scope correction):
1. **Parity with the OpenTelemetry GenAI semantic conventions**: exported span names become `chat {model}`, `execute_tool {tool}`, and `invoke_agent {agent}`, with standard identifying attributes.
2. **Opt-in content capture**, off by default, using standard GenAI content attributes (`gen_ai.input.messages`, `gen_ai.output.messages`, `gen_ai.system_instructions`, `gen_ai.tool.definitions`, `gen_ai.tool.call.arguments`, `gen_ai.tool.call.result`), enabled by `OTEL_INSTRUMENTATION_GENAI_CAPTURE_*` or `HARNX_OTEL_CAPTURE_*` switches. Values remain valid JSON when size-capped, carry original size and truncation metadata, exclude credential tools, omit middleware-injected arguments, replace known binary/media payloads with byte-count placeholders for storage efficiency, and size exporter batches to stay within gRPC limits.

## Issue
https://github.com/dobesv/harnx/issues/3192 (part of #3107's context-composition work).

## Context and Goals
- **G0 Standard span names and identifying attributes** (breaking rename of exported names):
  - `llm_request` -> `chat {gen_ai.request.model}` (or `chat`), adding `gen_ai.provider.name`.
  - `tool_call` -> `execute_tool {tool name}`, adding `gen_ai.operation.name="execute_tool"`, `gen_ai.tool.name`, `gen_ai.tool.call.id`.
  - `agent_turn` -> `invoke_agent {agent name}` (or `invoke_agent`), adding `gen_ai.operation.name="invoke_agent"`, `gen_ai.agent.name`, `gen_ai.conversation.id`.
  - Unchanged: `llm_call`, `agent_activation`, and `tool_exec`.
- **G1 Off by default**: no content attributes or serialization when capture is disabled.
- **G2 Switches**: `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT` > `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT` (`SPAN_ONLY`, `SPAN_AND_EVENT`, `true` = on; `NO_CONTENT`, `EVENT_ONLY`, `false` or unrecognized = off). Per-kind overrides: `HARNX_OTEL_CAPTURE_LLM_INPUT`, `HARNX_OTEL_CAPTURE_LLM_OUTPUT`, `HARNX_OTEL_CAPTURE_TOOL_CONTENT`. `HARNX_OTEL_CAPTURE_MAX_BYTES` defaults to `65536` and clamps to `[1024, 262144]`. `HARNX_OTEL_CAPTURE_EXCLUDE_TOOLS` appends comma-separated tool suffixes.
- **G3 Size and valid JSON**: every content attribute is valid JSON <= `max_bytes` with companion `harnx.<attr>.bytes`, `harnx.<attr>.truncated`, and optional `harnx.<attr>.omitted`. Known binary/media fields and whole inline image values become placeholders with byte lengths before shrinking.
- **G4 Named credential-tool exclusions and issued args**: built-in suffixes (`proxy_auth_environment`, `aws_creds_environment`, `k8s_creds_environment`, `_connect`, `_disconnect`, `_credential_status`) plus configured suffixes record `"[excluded]"` on tool spans and in chat input/output tool calls. Middleware `call_next` records model-issued arguments with `harnx.tool.arguments_modified=true` when effective args differ. No general secret scanning.
- **G5 Export safety**: when any capture kind is on and `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` is unset/unparseable, batch size is `clamp(2 MiB / (4 * max_bytes), 1, 512)`.
- **G6 Propagation**: trusted children receive all capture env vars; untrusted children (`harnx-mcp-bridge`) explicitly `env_remove` all of them.
- **G7 Docs**: `docs/tracing.md`, `docs/development/tracing.md`, `docs/environment-variables.md`, and routing guides reflect storage-focused capture, switches, shapes, limitations, and privacy warning.

## Scope correction approved by user (2026-12-03)

User confirmed continuing with storage-focused capture following scope audit. This section supersedes earlier agent-added broad sanitization requirements and privacy-oriented review notes: keep opt-in capture, named credential-tool exclusions, model-issued arguments rather than middleware-injected arguments, known binary/media placeholders, valid size-capped JSON and exporter sizing. Do not scan ordinary prose/reasoning, arbitrary JSON-in-strings, map keys, tool definitions or remote URL query/fragment values for payloads; do not rewrite keys/names or withhold schemas because they contain `data:`. Keep UI omission at actual tool-result structures, not arbitrary nested strings or arguments. Restore pre-existing live compaction behavior; telemetry must not change summarizer requests. No new title/compaction reply filtering. Trace-only treatment needed to preserve named tool exclusions may remain narrow and documented. Tests/docs/review criteria must reflect this scope, not blanket privacy guarantees.

## Tasks

| Status | Task | Dependencies |
|---|---|---|
| completed | T1: Standard span names and identifying attributes | - |
| completed | T2: Capture configuration and JSON-shrinking helpers in harnx-core | - |
| completed | T3: LLM request/reply content on the chat span | T1, T2 |
| completed | T4: Tool argument/result content on the execute_tool span | T1, T2 |
| completed | T5: Telemetry propagation and export safety | T2 |
| completed | T6: Documentation and changeset | T1, T3, T4, T5 |
| COMPLETED | Remove sanitization scope creep; retain bounded faithful telemetry | - |

## Decisions and learnings

- **User decisions**:
  - Model-facing content belongs on `chat` (`llm_request`), while `execute_tool` (`tool_call`) records the leaf dispatch arguments (model-issued for `call_next`) and materialized leaf result.
  - Exported span names switch to GenAI semantic conventions (`chat {model}`, `execute_tool {tool}`, `invoke_agent {agent}`).
  - User-audience (`user-only`) content represents tool-emitted UI carriage (`user_surfaces`, top-level user-only `content[]` blocks), not secrets; keep omitting it on tool spans while preserving what the model received on chat spans.
  - Following the 2026-12-03 scope audit, binary omission is strictly for telemetry storage efficiency, not a confidentiality boundary. Broad prose/URI/key/schema/JSON-in-string sanitization and live compaction coupling were removed in this follow-up.
- **Scope-correction architecture and boundaries**:
  - Removed `data_uri.rs`, `redact/{embedded,unique_keys,uri_payloads}.rs`, and `compaction/media_tests.rs`, cutting ~2,260 net lines across 36 files.
  - Narrowed `harnx_core::trace_capture::redact` to known binary/media fields (`blob`, typed `image`/`audio`/`resource`, `content_encoding: "base64"`) and whole-value inline image `data:` URIs (rejecting raw whitespace/control characters so prefix prose is not replaced).
  - Root string-form tool arguments are parsed once only when starting with `{`/`[` to catch known media fields; nested JSON-looking strings, map keys, schema literals, remote URLs, and root result strings are preserved verbatim.
  - UI omission applies only to actual top-level tool-result carriage (`user_surfaces`, user-only `content[]` blocks) and engine-flagged malformed-image `original_output` wrappers (`MaterializedToolResult.image_error_wrapped`), leaving arguments and nested lookalikes intact.
  - Live compaction media handling is decoupled from trace capture and restored to baseline; trace-only compaction rendering prepares typed inline-image placeholders before flattening and excerpting while preserving named credential-tool exclusions (`TraceInput::Messages`), and title generation withholds flattened transcript input (`TraceInput::Withheld`).
  - Added follow-up changeset `.changeset/simplify-trace-content-projection.md` (`harnx: minor`) while leaving the merged `.changeset/opt-in-trace-content-export.md` untouched.
  - Updated contributor routing docs (`docs/development/README.md`, `crates/AGENTS.md`, `docs/development/tracing.md`, `docs/tracing.md`, `docs/development/runtime.md`, `crates/harnx-core/AGENTS.md`, `crates/harnx-runtime/AGENTS.md`) to reflect storage-focused capture and binary placeholders.
- **Verification and open caveats**:
  - Workspace build, formatting, `clippy --workspace --all-targets -- -D warnings`, affected nextest (10,032 passed, 12 skipped), `tracing_e2e` (7 passed, 1 skipped), quality gate, changeset check, and `git diff --check` passed on the final code/test state, with docs-only routing updates verified for links, diff cleanliness, and changesets.
  - OpenObserve live LLM/trace view decoding remains unverified because Docker is unavailable in this environment; fake-collector OTLP gRPC export tests passed.
  - Deferred non-blocking items: prose-range excerpt selection divergence on trace-only compaction copies and extra cloning when capture is enabled (documented in review notes).
