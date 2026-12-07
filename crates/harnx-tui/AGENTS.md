# TUI guidance

- Terminal status, transcript links, live tool rows, agent/session pickers,
  confirmation modals, and printable-character bindings:
  [TUI contracts](../../docs/development/tui.md).
- Think tags, transcript identity, compaction views, and usage:
  [rendering](../../docs/development/rendering.md).
- Progress patches and terminal-state ownership:
  [progress protocol](../../docs/development/progress.md).
- Async future size and config-lock boundaries:
  [processes and locks](../../docs/development/processes-and-locks.md).

Any change to visible TUI output must add or update a full-screen snapshot with
realistic, long data so overflow shows in the PR diff; see
[snapshot tests for visible output](../../docs/development/tui.md#snapshot-tests-for-visible-output).

Use [isolated broker fixtures and capability probes](../../docs/development/testing.md).
Portable decision tests must remain separate from platform-specific escape-byte assertions.
