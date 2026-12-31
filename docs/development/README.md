# Contributor guide

[Documentation](../README.md) · [Agent entry point](../../AGENTS.md)

Read the topic needed for the code you are changing. Start with [required verification](verification.md) before committing. Paths in backticks are relative to the repository root unless stated otherwise.

## Find the relevant contract

| When working on… | Read |
| --- | --- |
| Locate crates, shared dependencies, and configuration loaders | [Architecture and repository layout](architecture.md) |
| Run the mandatory pipeline and select affected tests | [Required verification](verification.md) |
| Understand rustqual findings, suppressions, and cross-file interactions | [Code quality gate](quality.md) |
| Run isolated tests and diagnose sandbox restrictions | [Test sandbox](test-sandbox.md) |
| Add integration tests, broker fixtures, and capability probes | [Writing and debugging tests](testing.md) |
| Write commits and changesets or maintain release automation | [Commits, changesets, and releases](releases.md) |
| Maintain weekly model refresh rules and curated exceptions | [Model catalog maintenance](model-catalog.md) |
| Add native or MCP tools, map errors, and preserve result limits | [Tool server implementation](tool-servers.md) |
| Add providers and preserve reasoning signatures, TLS, and schemas | [Provider implementation and schemas](providers.md) |
| Declare script schemas, structured output, and usage traces | [Script tool result contracts](script-tools.md) |
| Change tool admission, loop guards, invocation deadlines, interruption, compaction, or CLI flags | [Runtime execution and cancellation](runtime.md) |
| Manage child processes and avoid stack overflows or config-lock deadlocks | [Processes, stacks, futures, and locks](processes-and-locks.md) |
| Classify broker errors, read leaders, and update consumers or routing | [NATS implementation pitfalls](nats.md) |
| Extend durable entries, metadata, and follow-mode readers safely | [Durable sessions and transcript protocol](sessions.md) |
| Preserve session ownership, claim safety, CID access, and deletion order | [Identity, authorization, and storage cleanup](identity-and-storage.md) |
| Change prompt-scoped send, wait, bounded reads, or progress watchers | [Async delegation implementation](delegation.md) |
| Preserve think tags, compaction views, transcript identity, and token accounting | [Transcript rendering and usage accounting](rendering.md) |
| Implement patch merges, progress publication, and ACP or Web projection | [Tool progress protocol](progress.md) |
| Change terminal status, transcript links, live rows, agent/session pickers, or confirmation modals | [TUI implementation contracts](tui.md) |
| Verify the Web UI and preserve live state, modal, and tool-update behavior | [Web and HTTP frontend contracts](web.md) |
| Work on GitHub diff and plan review (`harnx-review`, `review-web`) | [Standalone review UI](web.md#standalone-review-ui-review-web), [harnx-review](../../crates/harnx-review/README.md) |
| Change how Slack messages, sessions and threads stay in step (`harnx-slack-gateway`) | [Slack gateway guidance](../../crates/harnx-slack-gateway/AGENTS.md) |
| Bound HTTP attach/follow memory, stream snapshots, or run observer benchmarks | [HTTP observer memory](observer-memory.md) |
| Change OpenTelemetry spans, opt-in content capture, or binary placeholders | [Tracing and content capture](tracing.md) |

## Maintaining this documentation

Keep the root and scoped `AGENTS.md` files short: mandatory shared rules and links to the relevant topics. Put detailed invariants and troubleshooting in the owning topic page, and link to it from the applicable scoped instructions. User-facing configuration and operations belong in the [user guides](../README.md). Keep one authoritative explanation and link to it from other entry points.

When moving a section, update inbound links and retain its old landing-page anchor. Some guides contain executable examples; update their test readers and `.config/affected.toml` together when moving them.
