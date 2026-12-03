# Runtime guidance

Read the contract relevant to the path you are changing:

- Agent loop, middleware arguments, loop guards, deadlines, compaction:
  [runtime execution](../../docs/development/runtime.md).
- Config guards, blocking broker calls, and large async futures:
  [processes and locks](../../docs/development/processes-and-locks.md).
- Session log, replay, metadata, leases, and durable append fencing:
  [sessions](../../docs/development/sessions.md), [NATS](../../docs/development/nats.md).
- Caller identity, claims, deletion, and attachments:
  [identity and storage](../../docs/development/identity-and-storage.md).
- Sub-agent dispatch and observation: [delegation](../../docs/development/delegation.md).
- Tool execution and progress: [tool servers](../../docs/development/tool-servers.md),
  [script results](../../docs/development/script-tools.md), [progress](../../docs/development/progress.md).
- Compaction media sanitization and trace-safe transcripts (`walk_data_uris`, `is_mime_token`, `TraceInput::Redacted`):
  [tracing](../../docs/development/tracing.md).

Middleware documentation tests load the topic pages directly. Keep their readers
and `.config/affected.toml` aligned with any documentation moves.
