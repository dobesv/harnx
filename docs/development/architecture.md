# Architecture and repository layout

[Documentation](../README.md) · [Contributor guide](README.md)

Locate crates, shared dependencies, and configuration loaders.

## Project Overview

Harnx is a modular command-line LLM agent harness written in **Rust**. It lets users build custom agents from the ground up with full control over prompts, tools, models, and sub-agents. It integrates with 20+ LLM providers (OpenAI, Claude, Gemini, Ollama, Bedrock, etc.) and supports MCP (Model Context Protocol) servers.

## Technology Stack

- **Language:** Rust (edition 2021, toolchain pinned in `rust-toolchain.toml` — rustup and CI both read this file automatically)
- **Async runtime:** Tokio (multi-threaded)
- **Test Runner:** Nextest
- **HTTP client:** reqwest (rustls-tls)
- **CLI framework:** clap (derive)
- **Serialization:** serde + serde_json + serde_yaml
- **TUI:** ratatui + crossterm
- **RAG:** hnsw_rs + bm25
- **MCP SDK:** rmcp
- **CI:** GitHub Actions (see `.github/workflows/ci.yaml`)
- **Release tooling:** [knope](https://knope.tech) (see `knope.toml`)
- **Dependency management:** Renovate (see `renovate.json`)

The workspace enables `serde_json/preserve_order`, so `serde_json::to_string` produces
JSON with keys in their original insertion order. When hashing JSON for deduplication or
comparison, call `Value::sort_all_objects()` first. Omitting this produces different
hashes for semantically-identical payloads with different key ordering.

## Repository Layout

Crates live under `crates/`, listed here by role.

### Frontends

| Crate | Contents |
| --- | --- |
| `harnx` | Main CLI binary: CLI parsing, one-shot runs, session and admin commands |
| `harnx-tui` | Interactive terminal UI (ratatui) |
| `harnx-serve` | HTTP server: Web UI, AG-UI, JSON-RPC, embeddings and rerank APIs |
| `harnx-a2a-server` | Exposes agents over A2A (JSON-RPC and SSE) |
| `harnx-slack-gateway` | Lets people chat with agents in Slack direct messages |
| `harnx-acp-server` | Exposes agents over ACP on stdio |
| `harnx-mcp-server` | Exports tools and agents-as-tools over MCP (stdio or Streamable HTTP) |
| `harnx-session` | Per-session state shared by server frontends |

### Agent execution

| Crate | Contents |
| --- | --- |
| `harnx-worker` | NATS worker daemon that executes agent turns |
| `harnx-runtime` | Config, sessions, agents, dot-commands and agent loop orchestration |
| `harnx-engine` | LLM and tool-call loop, emitting agent events |
| `harnx-client` | LLM provider clients |
| `harnx-core` | Shared domain types, event model and pure utilities |
| `harnx-rag` | Retrieval-augmented generation engine |
| `harnx-fetch` | Web fetching and document loading library |
| `harnx-script` | In-process script backend with a virtual filesystem |

### Tool server framework

| Crate | Contents |
| --- | --- |
| `harnx-toolset` | Toolset contract and wire types |
| `harnx-toolset-server` | Hosts a toolset over NATS or MCP |
| `harnx-session-delivery` | Delivers prompts into existing sessions on behalf of tool servers |
| `harnx-jaq-patch` | Hardened jaq evaluator for operator JSON patches |

### Tool servers

| Crate | Contents |
| --- | --- |
| `harnx-bash-tools` | Sandboxed shell command execution |
| `harnx-fs-tools` | Filesystem operations |
| `harnx-grep-tools` | GitHub code search through grep.app |
| `harnx-fetch-tools` | URL fetching and content extraction |
| `harnx-exa-tools` | Exa web search and content fetching |
| `harnx-time-tools` | Time and timezone utilities |
| `harnx-plans-tools` | NATS-backed plan, task and note management |
| `harnx-attachment-tools` | Reads and creates NATS-backed attachments |
| `harnx-openapi-tools` | Exposes Swagger / OpenAPI operations as tools |
| `harnx-claude-hook-tools` | Runs Claude-protocol hooks from middleware |
| `harnx-github-pr-tools` | Watches GitHub pull requests for a session |
| `harnx-review` | GitHub diff and plan review service with a browser UI |
| `harnx-k8s-sandbox-tools` | Routes bash and fs tools into Kubernetes Agent Sandboxes |
| `harnx-mcp-bridge` | Bridges a stdio MCP server to NATS |
| `harnx-mcp-remote` | Connects to a remote HTTP MCP server |

### Sandboxing and credentials

| Crate | Contents |
| --- | --- |
| `harnx-sandbox-common` | Sandbox configuration and defaults; `harnx-sandbox-exec` binary |
| `harnx-sandbox-run` | Runs a command in the sandbox with hook support |
| `harnx-tool-allow` | Filesystem allowlist resolution and validation |
| `harnx-credentials` | Encrypted tool credentials over NATS; `harnx-credentials-keygen` |
| `harnx-proxy-auth` | TLS-intercepting proxy that injects credentials |
| `harnx-aws-creds` | AWS container credential provider for sandboxed tools |
| `harnx-k8s-creds` | Kubernetes token service for sandboxed tools |
| `harnx-http-auth` | OAuth service-account, TLS and credential handling for HTTP |

### Storage and integrations

| Crate | Contents |
| --- | --- |
| `harnx-nats-common` | NATS connection, KV and RPC plumbing |
| `harnx-blob-store` | NATS-backed storage for attachments and plans |
| `harnx-git-history` | Git-backed file history and rollback for tool servers |
| `harnx-github` | GitHub REST client and App / PAT credentials |
| `harnx-structure` | Tree-sitter indexing and source navigation for text tools |

### Terminal and observability

| Crate | Contents |
| --- | --- |
| `harnx-render` | Markdown and ANSI terminal rendering, bundled syntax and theme assets |
| `ratatui-widget-scrolling` | Scrolling log widget for ratatui |
| `harnx-spinner` | Terminal spinner and abortable-run helpers |
| `harnx-telemetry` | OpenTelemetry tracing setup |
| `harnx-metrics` | Prometheus metrics setup and names |
| `harnx-healthz` | Opt-in readiness endpoint |

### Packaging and testing

| Crate | Contents |
| --- | --- |
| `harnx-pkg` | Package manager for agent configurations |
| `harnx-test-bins` | Internal test binaries and support (not published) |

### Other top-level paths

| Path | Contents |
| --- | --- |
| `Cargo.toml` | Workspace manifest; shared dependency versions live here |
| `crates/harnx/models.yaml` | Model catalog (providers, pricing, capabilities) |
| `xtask/` | Rust task runner (`cargo xtask install`, `test`, `affected`, `quality`) |
| `web/` | Web UI served by `harnx-serve` |
| `review-web/` | Browser UI for `harnx-review` |
| `packages/` | Agent packages (`coding`, `pantheon`) installable with `harnx-pkg` |
| `example_config/` | Example user configuration |
| `docs/` | User and contributor documentation |
| `scripts/` | Shell completions, shell integration and maintenance scripts |
| `docker/` | Dockerfiles for the published images |
| `demos/` | VHS tapes for the README recordings |
| `rustqual.toml` | Settings for the code quality gate (`cargo xtask quality`) |
| `.changeset/` | Changeset files for release notes |
| `knope.toml` | Release automation config |
| `renovate.json` | Dependency update bot config |
| `.github/workflows/` | CI (`ci.yaml`) and release (`release.yaml`) workflows |

## Key Patterns

- **Error handling:** Use `anyhow::Result` / `anyhow::bail!` throughout.
- **Async:** All I/O is async via Tokio. Use `async fn` and `.await`.
- **Client modules:** Provider clients live in `crates/harnx-client/src/` and follow the patterns in `macros.rs`. Config structs live in `crates/harnx-core/src/provider_config/`.
- **Configuration:** `config.yaml` holds global settings. Clients and MCP servers use individual YAML files; agents are Markdown files with YAML front matter in `agents/`.
- **Config validation:** `harnx validate` (`crates/harnx-runtime/src/config_check/`) parses each file with the type its runtime loader uses and calls the loader's own functions for cross-checks, so a new field needs nothing extra. A new config file kind does: add it to `ConfigLayout`/`PackageLayout` (`layout.rs`) and to `file_checks` (`unknown_keys.rs`), or the check skips it without saying so. When a loader drops something on failure instead of erroring, report the drop in `silent_drops.rs`.
- **Dual license:** MIT OR Apache-2.0. Preserve license headers where present.
