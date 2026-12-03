# Tracing and opt-in content capture

[Documentation](../README.md) · [Contributor guide](README.md) · [User tracing guide](../tracing.md)

Implement OpenTelemetry GenAI spans, opt-in content capture, and shared binary/media redaction safely. User-facing switches, attribute schemas, and limitations live in [the tracing guide](../tracing.md).

## `data:` URI scanning and MIME validation

`harnx_core::trace_capture::data_uri` (`crates/harnx-core/src/trace_capture/data_uri.rs`) is the single authoritative scanner for `data:` URIs in both trace capture and compaction media sanitization:

- **Match literal `data:` to the first literal `,`:** The scheme matches case-insensitively (`data:`), metadata runs to the first literal `,`, and the payload is the run immediately after it: `[A-Za-z0-9+/_=%-]` when the metadata ends in `;base64`, otherwise those plus `.~!$&*,;:?#@` with trailing `.,;:!?` trimmed (`payload_end`). A string that is one URI apart from surrounding whitespace (`is_standalone`) has no prose around it, so a non-base64 payload there takes every non-whitespace byte with no trimming. A later `data:` scheme ends a base64 payload, but ends a text payload only when it starts a URI of its own (`ends_payload_at`); otherwise its bytes would escape redaction (`data:,leftdata:sample`). Keep `[` out of both alphabets: placeholders start with `[`, which is what makes `redact_data_uris` idempotent.
- **No `%XX` decoding and no quote-stopping:** `ends_metadata` stops only on ASCII whitespace, ASCII control bytes, or another `data:` scheme. Quotes, apostrophes, backslashes, and `<`/`>` stay inside metadata (`O'Brien.png`, `charset="utf-8"`). Do not re-introduce percent-decoding or candidate backtracking: `%XX` decoding caused redaction bypasses, and restarting failed candidates produced quadratic scans. Linearity is pinned by `scanning_examines_each_byte_a_bounded_number_of_times`.
- **Untrusted MIME text goes through `is_mime_token`:** Media types parsed from `data:` URIs and `mimeType`/`mime_type` fields on MCP `image`/`audio` blocks are untrusted input (a block's `mimeType` can hold a `data:` URI or control characters). Validate with `is_mime_token` (`MAX_MIME_LEN = 64`) before embedding in placeholders or compaction markers (`media_data_marker` in `crates/harnx-runtime/src/config/compaction/media.rs`), falling back to `UNKNOWN_MIME` (`application/octet-stream`) or the block's `type` (`image`/`audio`).

## Structured redaction before serialization

- **Never run text scanners over serialized JSON:** Because quotes do not terminate `data:` metadata, scanning serialized JSON as plain text can jump across string boundaries (turning `["data:foo","x,QUJD"]` into a single false URI) and corrupt JSON syntax. Redact structured `serde_json::Value` trees (including object keys and JSON held inside strings) before serializing.
- **Share `walk_data_uris` and `DataUriRules`:** Both trace redaction (`Placeholders` in `crates/harnx-core/src/trace_capture/redact/binary.rs`) and compaction media sanitization (`Summarizer` in `crates/harnx-runtime/src/config/compaction/media.rs`) use `walk_data_uris` so embedded JSON parsing, object-key rewriting, and duplicate-key handling stay aligned.
- **Embedded and duplicate-key JSON:** Strings holding a well-formed JSON object or array are parsed at every depth, walked, and re-serialized only when changed (`walk_data_uri_text`, `redact_embedded_json`). When `has_unique_keys` (`crates/harnx-core/src/trace_capture/redact/unique_keys.rs`) detects duplicate object keys, `serde_json::Value` drops earlier entries: `Placeholders::ambiguous` replaces the string whole with `[omitted N bytes]`, while `Summarizer::ambiguous` walks and re-serializes the parsed value so dropped duplicates cannot leak payloads.

## Non-turn requests and `TraceInput::Redacted`

- **Fail closed on non-turn `llm_request` inputs:** `chat_content::record_input` (`crates/harnx-engine/src/chat_content.rs`) checks `explicit_purpose() == Some(LlmCallPurpose::TURN)`, never `current_purpose()` (which defaults to `TURN` for span labeling). Compaction, title generation, unscoped calls, and future purposes withhold `gen_ai.system_instructions` and `gen_ai.input.messages` unless the caller supplies an explicit `TraceInput` via `with_trace_input`.
- **Never rescan already-redacted compaction text:** Compaction flattens tool calls and results into XML-like `<transcript>` text. Its trace rendering (`Transcript::traced_for_capture` in `crates/harnx-runtime/src/config/compaction/transcript.rs` and `render_redacted_tool_output` in `compaction.rs`) pre-redacts structured tool values with `redact_model_value` before rendering, then passes `TraceInput::Redacted { messages, redacted }` (`compaction/request.rs`). `Projector::redact_text` (`crates/harnx-engine/src/chat_content/project.rs`) keeps the `redacted` substring verbatim and scans only text outside it: rescanning pre-rendered JSON inside `<transcript>` would scan across quotes (`["data:foo",123]`), and rescanning redacted tiers in compaction would rewrite `data:<mime>;base64,[omitted N bytes]` into a second marker (`redacted_tiers_are_not_sanitized_again` in `compaction/media_tests.rs`).

## Audience and A2UI visibility

`crates/harnx-core/src/trace_capture/redact.rs` and `redact/audience.rs` implement span-faithful visibility, not a privacy guarantee:

- **`execute_tool` spans (`redact_tool_value`, `visible_len`):** Remove all user-only blocks (`annotations.audience` naming `"user"` without `"assistant"`, and any user-addressed `application/a2ui+json` resource) held as array entries at any depth, including inside JSON held in strings (`strip_user_only_in_strings`). A block held as a plain object field, outside any array, stays.
- **Model/chat spans (`redact_model_value`, `model_visible_len`):** Keep plain user-audience blocks (providers serialize the full tool output into the request) and strip only user-addressed A2UI resources held as array entries (moved to `ToolResult::user_surfaces` before the model sees the output).

## Keys, URLs and tool definitions

- **Object keys (`rewrite_keys`, `distinct_key` in `redact/binary.rs`):** Every `walk_data_uris` caller rewrites keys. Keys that collide after redaction get ` #N` suffixes, and generated suffixes are reserved, so no value is dropped.
- **Image reference URLs (`redact_url_data_uris` in `redact/uri_payloads.rs`):** When a query or fragment value starts with a `data:` URI, that URI's payload is replaced up to the next `&` or `#`; the rest of the URL uses the normal boundary. Payloads that overlap an extended one are merged with it, so every byte `redact_data_uris` would replace is still replaced. The value end comes from a forward-only cursor driven by the sorted URI matches, so nothing is allocated per delimiter and the scan stays linear.
- **Tool definitions (`redact_definition` in `harnx-engine/src/chat_content/project.rs`, `gen_ai.tool.definitions` only):** Names, descriptions and schema prose (`visit_schema_text`: `description`, `title`, `default`, `examples`) are redacted in place. If a payload remains in a property name or a structural literal such as `required`, `enum` or `const`, `parameters` becomes `null` rather than renaming properties or making literals equal.

## Known redaction boundaries

These gaps are deliberate scope limits documented in `redact.rs`, `data_uri.rs`, and [the tracing guide](../tracing.md#what-is-never-exported):

- Percent-encoded schemes (`data%3A...`) and raw whitespace before the comma.
- Raw base64 in unstructured text outside recognized binary fields (`blob`, `base64`, `image`/`audio` `data`, `encoding: base64` `content`/`data`), such as MCP `text` blocks or `_meta`.

Do not plug these with `%XX` decoding or heuristic base64 regexes without re-verifying false-positive rates and linear scan bounds.

## Span declaration, child env forwarding, and batch sizing

- **Declare every field up front as `tracing::field::Empty`:** `tracing` silently drops `span.record(...)` calls for undeclared fields. Keep `RequestSpan::open_span` (`crates/harnx-engine/src/request_span.rs`) and `call_tool_with_tracing` (`crates/harnx-engine/src/tool.rs`) aligned with `trace_capture::attr` and its `harnx.<attr>.{bytes,truncated,omitted}` companions, and record integer counters (`bytes`, `omitted`, attempts) as `i64` (`tracing-opentelemetry` exports `u32`/`u64` as strings).
- **Explicitly strip `HARNX_OTEL_CAPTURE_*` for untrusted children:** `strip_inherited_otel_env` (`crates/harnx-telemetry/src/lib.rs`) only removes `OTEL_*` variables. `forward_capture_env` forwards `harnx_core::trace_capture::env::ALL` to trusted children and calls `env_remove` on every entry for untrusted children (including `harnx-mcp-bridge` external MCP servers).
- **Content-safe batch sizing:** When any capture kind is enabled and `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` is unset, unparseable, or `0`, `batch_config` (`crates/harnx-telemetry/src/lib.rs`) sets `max_export_batch_size` to `clamp(2 MiB / (4 * max_bytes), 1, 512)` to keep export requests below the 4 MiB default gRPC limit.
