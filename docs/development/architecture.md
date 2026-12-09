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

```
├── Cargo.toml                  # [workspace] manifest — shared dep versions live here
├── crates/
│   ├── harnx/                  # Main CLI crate (entry point, CLI parsing, session/runtime glue)
│   │   ├── Cargo.toml
│   │   ├── models.yaml         # Model catalog (providers, pricing, capabilities)
│   │   └── tests/              # Integration tests
│   ├── harnx-tui/              # Interactive TUI (ratatui) — src/markdown_render.rs, src/render.rs, src/tests.rs
│   ├── harnx-render/           # CLI terminal rendering (markdown + ANSI), bundled syntax/theme assets
│   ├── harnx-plans-tools/        # Toolset server: NATS-backed plan and todo management (standalone crate)
│   ├── harnx-attachment-tools/   # Toolset server: NATS-backed attachment and media management (standalone crate)
│   ├── harnx-blob-store/        # NATS-backed blob storage for attachments and plans (standalone crate)
│   ├── harnx-script/             # In-process BashKit script backend for the `bash` tool; no runtime/NATS dependency (standalone crate)
│   ├── harnx-jaq-patch/          # Hardened jaq evaluator for operator patches; no harnx-* dependencies (standalone crate)
│   ├── harnx-mcp-server/        # MCP server: exports harnx tools and agents-as-tools over stdio or Streamable HTTP (standalone crate)
│   ├── harnx-a2a-server/        # A2A server: exports harnx agents over JSON-RPC and SSE (standalone crate)
│   └── harnx-test-bins/        # Internal dev/test binaries (publish = false)
├── example_config/             # Example user configuration
├── docs/                       # User-facing documentation
├── scripts/                    # Shell completions and shell-integration scripts
├── Argcfile.sh                 # Developer helper commands (argc-based; install moved to xtask)
├── xtask/                      # Rust task runner (`cargo xtask install`, `affected`, `quality`) for local automation
├── rustqual.toml               # Settings for the code quality gate (`cargo xtask quality`)
├── .changeset/                 # Changeset files for release notes
├── knope.toml                  # Release automation config
├── renovate.json               # Dependency update bot config
└── .github/workflows/          # CI (ci.yaml) and release (release.yaml) workflows
```

## Key Patterns

- **Error handling:** Use `anyhow::Result` / `anyhow::bail!` throughout.
- **Async:** All I/O is async via Tokio. Use `async fn` and `.await`.
- **Client modules:** Provider clients live in `crates/harnx-client/src/` and follow the patterns in `macros.rs`. Config structs live in `crates/harnx-core/src/provider_config/`.
- **Configuration:** `config.yaml` holds global settings. Clients and MCP servers use individual YAML files; agents are Markdown files with YAML front matter in `agents/`.
- **Config validation:** `harnx validate` (`crates/harnx-runtime/src/config_check/`) parses each file with the type its runtime loader uses and calls the loader's own functions for cross-checks, so a new field needs nothing extra. A new config file kind does: add it to `ConfigLayout`/`PackageLayout` (`layout.rs`) and to `file_checks` (`unknown_keys.rs`), or the check skips it without saying so. When a loader drops something on failure instead of erroring, report the drop in `silent_drops.rs`.
- **Dual license:** MIT OR Apache-2.0. Preserve license headers where present.
