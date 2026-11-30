# Core guidance

- Session and event types: [durable transcript protocol](../../docs/development/sessions.md).
- Tool schemas and reasoning provenance: [providers and schemas](../../docs/development/providers.md).
- Tool display state and patches: [progress protocol](../../docs/development/progress.md).
- Think tags, runtime notes, and token accounting: [rendering](../../docs/development/rendering.md).
- Loop guards: [runtime execution](../../docs/development/runtime.md#loop-protection).
- Child processes, allocator, and locks: [processes](../../docs/development/processes-and-locks.md).

Durable wire types must remain compatible with older readers. `TranscriptItem`
is TUI-local and has a different change cost from `SessionLogEntry`.
