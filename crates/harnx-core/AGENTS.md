# Core guidance

- Session and event types: [durable transcript protocol](../../docs/development/sessions.md).
- Tool schemas and reasoning provenance: [providers and schemas](../../docs/development/providers.md).
- Tool display state and patches: [progress protocol](../../docs/development/progress.md).
- Think tags, runtime notes, and token accounting: [rendering](../../docs/development/rendering.md).
- Loop guards: [runtime execution](../../docs/development/runtime.md#loop-protection).
- Child processes, allocator, and locks: [processes](../../docs/development/processes-and-locks.md).
- Hardened jaq patches (sanitized errors, depth bounds, no host effects): use `harnx-jaq-patch` instead of `harnx_core::jaq`; see [tool servers](../../docs/development/tool-servers.md#mcp-message-patches-and-hardened-jaq).
- Trace content capture and storage-focused binary placeholders (`trace_capture`): [tracing](../../docs/development/tracing.md).
- Top-level user-only tool block filtering (`tool_audience`, shared by `trace_capture`, `result_limits`, and `script_tool_provider`): [tool servers](../../docs/development/tool-servers.md#mcp-bridge-result-limits) and [tracing](../../docs/development/tracing.md#visibility-at-actual-result-carriage).

Durable wire types must remain compatible with older readers. `TranscriptItem`
is TUI-local and has a different change cost from `SessionLogEntry`.
