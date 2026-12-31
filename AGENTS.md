# AGENTS.md — Harnx

Harnx is a Rust workspace for a modular CLI agent harness. Tokio drives I/O;
NATS connects frontends, workers, and tool servers. The toolchain is pinned in
`rust-toolchain.toml`; shared dependency versions live in `Cargo.toml`.

## Start here

- [Documentation index](docs/README.md): user guides by task.
- [Contributor guide](docs/development/README.md): implementation contracts by topic.
- [Architecture and repository layout](docs/development/architecture.md): crate roles and shared patterns.

Read the scoped `AGENTS.md` for the area you change, then only the linked topics
relevant to the task. For work spanning crates, use the routing table below.

## Shared rules

- Use `anyhow::Result` / `anyhow::bail!` and async Tokio I/O. Preserve license headers (MIT OR Apache-2.0).
- Keep dependency versions in the workspace manifest and follow existing crate boundaries.
- Before hashing JSON for semantic comparison, call `Value::sort_all_objects()`;
  the workspace enables `serde_json/preserve_order`.
- Durable `SessionLogEntry` variants are protocol changes: deploy readers before writers.
  See [session protocol](docs/development/sessions.md). Advisory events and TUI-local items have different contracts.
- Add a [changeset](docs/development/releases.md#changeset-files) for user-visible behavior changes;
  never edit released `CHANGELOG.md` entries. Use Conventional Commits.

## Verifying Changes

Before committing, run the full [required verification pipeline](docs/development/verification.md)
(build, format, Clippy, affected tests, stress any changed timing-sensitive tests,
quality gate, and changeset check). Do not ignore warnings or worsen rustqual findings.
Use `cargo xtask test` for routine local verification. It runs nextest for affected
packages and reuses passing results. Use `cargo nextest run` directly for targeted
or stress runs, never `cargo test`. Select a crate with
`--workspace -E 'package(=<name>)'` rather than `-p <name>`, which usually
[recompiles its dependencies](docs/development/verification.md#verifying-changes). An empty selection needs no test run.

Skip tests that mirror static configuration, hardcode inventory counts without
a behavioral requirement, or pin human-facing prompt prose. For agent specs,
exercise a concrete contract such as package loading, variable
resolution, rendered branches under different tool inventories, tool
selection, or a machine-consumed format. Use stable tokens for assertions
about rendered branches and review editorial changes in the prompt itself.

For test infrastructure details, read [test sandbox](docs/development/test-sandbox.md)
and [writing tests](docs/development/testing.md). For frontend changes, use the
[Web verification commands](docs/development/web.md#webfrontend-verification) from `web/` (or `review-web/` for the standalone diff-review UI).

## Find guidance for your change

| Area | Read before changing it |
| --- | --- |
| Runtime, worker, CLI execution | [Runtime](docs/development/runtime.md), [processes and locks](docs/development/processes-and-locks.md) |
| Session log, replay, metadata, compaction | [Sessions](docs/development/sessions.md), [rendering](docs/development/rendering.md) |
| Identity, access rules, attachments, cleanup | [Identity and storage](docs/development/identity-and-storage.md) |
| NATS connections, leases, consumers, routing | [NATS](docs/development/nats.md), [recovery](docs/nats/recovery.md) |
| Tool servers, MCP, schemas, script results | [Tool servers](docs/development/tool-servers.md), [script tools](docs/development/script-tools.md), [schemas](docs/development/providers.md#tool-parameter-schemas) |
| Providers, reasoning, model catalog | [Providers](docs/development/providers.md), [catalog maintenance](docs/development/model-catalog.md) |
| Sub-agents, send, wait, load | [Delegation](docs/development/delegation.md) |
| Tool progress and protocol projections | [Progress](docs/development/progress.md) |
| TUI, terminal status, transcript actions | [TUI](docs/development/tui.md), [rendering](docs/development/rendering.md) |
| Web, HTTP session state, modals | [Web](docs/development/web.md) |
| Slack gateway | [Slack gateway guidance](crates/harnx-slack-gateway/AGENTS.md), [user guide](docs/slack-gateway.md) |
| Tracing, GenAI spans, content capture | [Tracing](docs/development/tracing.md) |
| CI, test selection, quality, releases | [Verification](docs/development/verification.md), [quality](docs/development/quality.md), [releases](docs/development/releases.md) |

## Issue tracker

GitHub Issues is the issue/task tracker for this project.
