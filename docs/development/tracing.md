# Tracing and opt-in content capture

[Documentation](../README.md) · [Contributor guide](README.md) · [User tracing guide](../tracing.md)

Implement GenAI spans and bounded opt-in content capture. Switches, shapes and operator limits live in [the tracing guide](../tracing.md).

## Storage-focused projection

`harnx_core::trace_capture::redact` replaces known binary fields and whole-value inline image URIs. `chat_content::Projector` handles typed message images and thought signatures. This saves telemetry storage, not secrets: don't scan ordinary prose/reasoning, remote URLs, map keys, names or schema literals. Don't interpret arbitrary JSON inside strings. Only root string-form tool arguments may be parsed once for recognizable media fields. Keep unused scanner machinery out of this path.

Size caps are independent of placeholders. `trace_capture::{shrink,leaves,omit}` shrink payload strings on UTF-8 boundaries, preserve identity fields, keys and structural schema literals, then omit whole collections/tool values as needed. `data:` text never causes schema withholding. `.bytes` measures pre-placeholder/pre-exclusion serialized size after the span's actual visibility projection; `.truncated` describes size shrinking, not placeholder replacement.

## Visibility at actual result carriage

`redact_tool_arguments` has no UI filtering. `redact_tool_value` is for actual execution results: omit top-level `user_surfaces` and user-only blocks in top-level `content[]` via `harnx_core::tool_audience::is_user_only_block` (shared with result-limit and script-tool bounding, never nested lookalikes or JSON held in text). When malformed image handling wraps the provider reply, transient engine provenance applies the same policy to that original result carriage; tool-authored `original_output` keys stay ordinary data. Chat projection (`chat_content::Projector`) and surface actions still preserve model-visible plain user-audience summaries and reuse `harnx_engine::a2ui::strip_user_audience_resources` for actual top-level A2UI carriage; don't broaden that engine filtering to match telemetry.

## Flattened transcripts

Credential-tool exclusions are name-based and happen before flattening tool arguments/results. Compaction supplies a trace-only message copy via `TraceInput::Messages`; live summarizer requests keep their pre-existing media handling regardless of capture settings. Do not share telemetry preprocessing with live compaction or add a second prose scan over rendered JSON. Title generation explicitly withholds its flattened input; other purposes aren't blanket-withheld. Successful title and compaction replies have ordinary output capture, without echo detection or special filtering.

No general secret guarantee: unstructured echoes and non-excluded tool output remain ordinary content. Preserve issued arguments for `call_next` dispatches, never injected effective arguments. Keep excluded tools' images out of chat as well as their arguments/results.

## Spans and the log

With no subscriber installed, `tracing` (its `log` feature is enabled by a dependency) writes a log line for every span and every `span.record(...)`, and `HarnxLogger` can't tell those from events. When export is off and the log level is `info`, `init_telemetry` therefore installs `log_events` (`crates/harnx-telemetry/src/log_events.rs`), which forwards events to the log and leaves spans disabled. A failure recorded only as a span field is invisible in the log, so log it too, with `log::` rather than `tracing::`: a `tracing` event inside a span is also exported as a span event.

## Span declaration, child env forwarding, and batch sizing

- **Declare every field up front as `tracing::field::Empty`:** `tracing` silently drops `span.record(...)` calls for undeclared fields. Keep `RequestSpan::open_span` (`crates/harnx-engine/src/request_span.rs`), `LlmCallScope::new_with_experiment` (`crates/harnx-engine/src/llm_call.rs`), `agent_turn_span` (`crates/harnx-runtime/src/agent_loop.rs`), and `call_tool_with_tracing` (`crates/harnx-engine/src/tool.rs`) aligned with `trace_capture::attr`, its `harnx.<attr>.{bytes,truncated,omitted}` companions, and `harnx.experiment.{label,arm,applied}` (`open_llm_call` in `crates/harnx-runtime/src/client/retry.rs` reads session experiment telemetry even for helper calls without changing `input.agent().name()`). Record integer counters (`bytes`, `omitted`, attempts) as `i64` (`tracing-opentelemetry` exports `u32`/`u64` as strings).
- **Explicitly strip `HARNX_OTEL_CAPTURE_*` for untrusted children:** `strip_inherited_otel_env` (`crates/harnx-telemetry/src/lib.rs`) only removes `OTEL_*` variables. `forward_capture_env` forwards `harnx_core::trace_capture::env::ALL` to trusted children and calls `env_remove` on every entry for untrusted children (including `harnx-mcp-bridge` external MCP servers).
- **Content-safe batch sizing:** When any capture kind is enabled and `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` is unset, unparseable, or `0`, `batch_config` (`crates/harnx-telemetry/src/lib.rs`) sets `max_export_batch_size` to `clamp(2 MiB / (4 * max_bytes), 1, 512)` to keep export requests below the 4 MiB default gRPC limit.
