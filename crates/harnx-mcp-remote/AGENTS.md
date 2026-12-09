# harnx-mcp-remote guidance

- Read [tool server implementation](../../docs/development/tool-servers.md#harnx-mcp-remote-modes-and-secrecy-invariants)
  for mode dispatch, shared-mode startup order and 10 s/15 s timing budgets,
  no-replay session loss, single-flight reconnect, and client-credentials
  secrecy parity.
- Read [writing and debugging tests](../../docs/development/testing.md) for
  `tests/it/` `#[cfg(unix)]` gating (Windows CI archive), preserving
  `SystemRoot` after `env_clear()`, and rejecting `server/discover` in mocks
  that need `mcp-session-id` or `initialize` hooks.
- Read [required verification](../../docs/development/verification.md) and
  [code quality gate](../../docs/development/quality.md) before committing
  (`PROTOC=/usr/bin/protoc` when vendored protoc cannot execute; `cargo xtask
  quality` matches call names workspace-wide).

Drive new call-path, MRTR, and secrecy branches through a real
`UpstreamConnection` (e.g., `src/fake_mrtr_upstream.rs` or `tests/it/shared_nats/`)
rather than only unit-testing pure redaction or error-mapping helpers: wrapper
layers (`SharedToolset`, `serialize_result`, `dispatch_call`) affect `_meta`,
structured content, and error classification.
