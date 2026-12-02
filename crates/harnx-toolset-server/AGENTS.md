# Toolset server guidance

- Read [tool server implementation](../../docs/development/tool-servers.md) for
  transport modes, registration shutdown, recoverable errors, and result limits.
- Read [NATS pitfalls](../../docs/development/nats.md) for typed error causes,
  leader reads, fresh stream limits, and consumer updates.
- Read [progress protocol](../../docs/development/progress.md) when changing
  progress handles, publication, bounds, or final snapshots.
- Read [script results](../../docs/development/script-tools.md) for output mappings
  and structured-result capabilities.
- For strict-compatible `{name, value}` list parameters with legacy map
  compatibility and value-free errors, use `src/name_value.rs`
  ([tool parameter schemas](../../docs/development/providers.md#tool-parameter-schemas)).

Keep shared tool infrastructure lightweight; storage operations belong in
`harnx-blob-store`, without introducing a runtime dependency.
