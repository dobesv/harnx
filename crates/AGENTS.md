# Rust workspace guidance

Follow the root rules and [required verification](../docs/development/verification.md).
Use the crate's own `AGENTS.md` when present. For other crates, read the contract
that matches the change:

| Work | Reference |
| --- | --- |
| Native toolsets, MCP adapters, registration, error mapping | [Tool servers](../docs/development/tool-servers.md) |
| Script mode, structured results, tool output schemas | [Script tools](../docs/development/script-tools.md), [provider schemas](../docs/development/providers.md#tool-parameter-schemas) |
| Engine loop, retry, overflow, worker/CLI execution, flags, run limits | [Runtime](../docs/development/runtime.md), [providers and schemas](../docs/development/providers.md), [processes and locks](../docs/development/processes-and-locks.md) |
| Model catalog (`crates/harnx/models.yaml`) and variants | [Model catalog maintenance](../docs/development/model-catalog.md) |
| NATS clients, blob storage, leases, cleanup | [NATS](../docs/development/nats.md), [identity and storage](../docs/development/identity-and-storage.md) |
| HTTP, A2A, ACP, or MCP session frontends | [Sessions](../docs/development/sessions.md), [Web and HTTP](../docs/development/web.md), [progress](../docs/development/progress.md) |
| GitHub diff and plan review tool server (`harnx-review`) | [harnx-review](harnx-review/README.md), [review state API](harnx-review/docs/state-api.md), [Deploying harnx-review](../docs/deployment/review.md) |
| Terminal and transcript rendering | [Rendering](../docs/development/rendering.md) |
| OpenTelemetry GenAI spans, content capture, binary placeholders | [Tracing](../docs/development/tracing.md) |

New integration tests belong in `tests/it/`, declared by its `main.rs`.
Read [testing guidance](../docs/development/testing.md) for cross-crate test
dependencies, broker isolation, capability probes, and timing margins.
