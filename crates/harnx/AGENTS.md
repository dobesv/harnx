# CLI binary (`harnx`) guidance

- CLI execution, one-shot select loop, and global `-f` reservation:
  [runtime execution](../../docs/development/runtime.md#cli-flag-constraints).
- Non-TUI stdout/stderr rendering, think tags, and stderr progress-line rewriting:
  [rendering](../../docs/development/rendering.md#non-tui-stderr-progress-line-rewriting).
- Tool progress throttling and sub-agent progress projection:
  [progress protocol](../../docs/development/progress.md).
- 8 MiB worker/CLI stack bootstrap and `HeapGuard` allocator:
  [processes and locks](../../docs/development/processes-and-locks.md).
- `dup2` output capture (`nextest`-only) and PTY/tmux tests:
  [verification](../../docs/development/verification.md) and [testing](../../docs/development/testing.md).

During a one-shot turn, write to stderr through `CliAgentEventSink`, or wrap a
direct write in `stderr_guard::write_external_stderr` (as
`broker_notice_stderr` does) so progress-line rewrites don't erase it. The
closure runs under a process-wide, non-reentrant lock: one short raw stderr
write only, never the sink or a nested `write_external_stderr`. Any new
printing event in `cli_event_sink.rs` must break the progress-line rewrite
chain.
