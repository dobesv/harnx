# Harnx: Your agents, your way

Harnx is a modular command-line LLM agent harness that lets you build your own agents
from the ground up, giving you total control over the prompt, tools, model, and sub-agents.

It uses and implements standard protocols, meaning that many of the components are also
usable with other harnesses.

[User guides](docs/README.md) · [Contributor guide](docs/development/README.md)

## Install

Harnx ships as a family of independently installable binaries. Each release
publishes a separate archive per binary per target, so you can install only
what you need:

| Binary                  | What it does                                                                    | Docs                                             |
|-------------------------|---------------------------------------------------------------------------------|--------------------------------------------------|
| `harnx`                 | Terminal interface, TUI or non-interactive                                      | [Command-Line Guide](docs/command-line-guide.md) |
| `harnx-serve`           | HTTP-only server, no TUI deps                                                   | [README](crates/harnx-serve/README.md)           |
| `harnx-worker`          | NATS worker daemon that executes agent turns                                    | [README](crates/harnx-worker/README.md)          |
| `harnx-pkg`             | Package manager for harnx agent configurations                                  | [Package System](docs/packages.md)               |
| `harnx-bash-tools`      | Native toolset server exposing bash/subprocess execution with safety guards     | [Bash Toolset Server](docs/bash-mcp-server.md)   |
| `harnx-fs-tools`        | Toolset server exposing filesystem operations with safety guards                 | [README](crates/harnx-fs-tools/README.md)       |
| `harnx-grep-tools`      | Toolset server for GitHub code search through grep.app                          | [README](crates/harnx-grep-tools/README.md)      |
| `harnx-fetch-tools`     | Native toolset server for URL fetching and content extraction                   | [README](crates/harnx-fetch-tools/README.md)     |
| `harnx-exa-tools`       | Toolset server for Exa web search and content fetching                          | [README](crates/harnx-exa-tools/README.md)       |
| `harnx-attachment-tools` | Toolset server that reads and creates NATS-backed attachments via `cid:` URLs   | [README](crates/harnx-attachment-tools/README.md) |
| `harnx-mcp-bridge`      | Bridges a stdio MCP server to NATS as a harnx tool server                       | [README](crates/harnx-mcp-bridge/README.md)      |
| `harnx-mcp-remote`      | Connects to a remote HTTP MCP server, over NATS or as a stdio proxy             | [README](crates/harnx-mcp-remote/README.md)      |
| `harnx-openapi-tools`   | Native toolset server exposing Swagger 2.0 / OpenAPI 3.0 operations as tools    | [README](crates/harnx-openapi-tools/README.md)   |
| `harnx-plans-tools`     | Native toolset server exposing NATS-backed plan/task/note management             | [README](crates/harnx-plans-tools/README.md)     |
| `harnx-time-tools`       | Native toolset server exposing time and timezone utilities                      | [README](crates/harnx-time-tools/README.md) |
| `harnx-claude-hook-tools` | Run Claude-protocol hook commands from trusted middleware                       | [Claude Hooks](docs/middleware-claude-hooks.md) |
| `harnx-sandbox-run`     | Run commands inside the birdcage sandbox with hook support                      | [Sandbox Run](docs/sandbox-run.md)               |
| `harnx-sandbox-exec`    | Low-level birdcage sandbox wrapper with explicit path allow-lists               | [README](crates/harnx-sandbox-common/README.md)  |
| `harnx-aws-creds`       | AWS container credential provider service and bash middleware tool              | [AWS Creds](docs/aws-creds.md)                   |
| `harnx-k8s-creds`       | Kubernetes credential provider service and bash middleware tool                 | [K8s Creds](docs/k8s-creds.md)                   |
| `harnx-k8s-sandbox-tools` | Native NATS gateway routing bash and filesystem tools into Kubernetes Agent Sandboxes | [Guide](docs/kubernetes-sandbox-tools.md)       |
| `harnx-proxy-auth`      | TLS-intercepting auth proxy that injects credentials for bash middleware       | [README](crates/harnx-proxy-auth/README.md)      |
| `harnx-credentials-keygen` | Generate a key file for encrypted tool credentials                           | [Tool Credentials](docs/tool-credentials.md#key-files) |
| `harnx-a2a-server`      | A2A server exposing harnx agents over JSON-RPC and SSE                          | [README](crates/harnx-a2a-server/README.md)      |
| `harnx-slack-gateway`   | Chat with agents in Slack direct messages                                       | [Guide](docs/slack-gateway.md)                   |
| `harnx-review`          | Tool server for GitHub diff and plan review, with a browser UI (`review-web`)    | [Deploying harnx-review](docs/deployment/review.md) |
| `harnx-github-pr-tools` | Native tool server that watches GitHub pull requests and messages the session on new feedback | [Guide](docs/github-pr-tools.md) |

Install whichever you need. Most users want `harnx` plus `harnx-worker`:
`harnx` runs agent turns by handing them to a worker over NATS, and it spawns
`harnx-worker` to do that. It looks for the worker at `HARNX_WORKER_BIN` first,
then next to itself, then on `PATH`. Headless server deployments can skip the
TUI deps by picking `harnx-serve` — it needs `harnx-worker` too.
`harnx-mcp-bridge` and `harnx-mcp-remote` are needed only when you connect
external MCP servers.

To review branches and plans from Claude Code or Codex without running harnx,
install the [harnx-review plugin](plugins/harnx-review/README.md).

Release archives don't include [`harnx-mcp-server`](crates/harnx-mcp-server/README.md),
which exports harnx tools and agents to external MCP clients, or
[`harnx-acp-server`](crates/harnx-acp-server/README.md), which serves agents to
ACP clients such as Zed. Build them from source:

```sh
cargo install --git https://github.com/dobesv/harnx harnx-mcp-server
cargo install --git https://github.com/dobesv/harnx harnx-acp-server
```

### Install using asdf

```sh
asdf plugin add harnx https://github.com/dobesv/asdf-plugins.git
asdf install harnx latest
asdf set -u harnx latest
```

Run these commands from a Harnx checkout to install the NATS CLI and server
versions pinned in `.tool-versions` for development.

```sh
asdf plugin add nats https://github.com/dobesv/asdf-plugins.git
asdf plugin add nats-server https://github.com/dobesv/asdf-plugins.git
asdf install nats
asdf install nats-server
```

Before running integration tests, put the pinned server binary on the test
shell's `PATH`. Some tests launch it from temporary directories where asdf
cannot see this checkout's `.tool-versions`.

```sh
export PATH="$(asdf where nats-server)/bin:$PATH"
```

### Install from Git (Rust developers)

```sh
cargo install --git https://github.com/dobesv/harnx harnx
cargo install --git https://github.com/dobesv/harnx harnx-serve
cargo install --git https://github.com/dobesv/harnx harnx-sandbox-run
```

The package name after `--git <url>` picks which workspace member to install.
Add `--tag v0.30.0` to pin a specific release, or `--branch monorepo` to
track an in-progress branch.

### Install from a local checkout

Clone the repo, then:

```sh
# Install all harnx binaries at once via cargo xtask:
cargo xtask install

# ...or pick one or more:
cargo xtask install harnx

# Raw cargo also works:
cargo install --path crates/harnx
cargo install --path crates/harnx-serve
```

The `cargo xtask install` helper accepts `--debug` (build unoptimized for
faster compile) and an optional list of bin names to restrict the install. It
always builds with the committed `Cargo.lock` for a reproducible result and
overwrites any existing bins.

It also builds the web UI (via `corepack install`, `corepack pnpm --version`,
`pnpm install`, and `pnpm build` in `web/`) and copies the compiled assets into the default
directory `harnx-serve` loads from (`<data_dir>/web-assets`, i.e.
`~/.local/share/harnx/web-assets` on Linux). This requires
[Corepack](https://github.com/nodejs/corepack) and its pnpm shim on your `PATH`.
The Corepack steps cache both the pinned package and pnpm's native executable
before invoking pnpm through any sandbox wrapper on your `PATH` (or in `PNPM`).
Pass `--skip-web` to install only the Rust binaries and skip the web UI.

### Pre-built Binaries

Download pre-built archives for macOS, Linux, and Windows from
[GitHub Releases](https://github.com/dobesv/harnx/releases). Each release
publishes a separate archive per binary per target (e.g.
`harnx-0.30.0-x86_64-unknown-linux-musl.tar.gz`). Extract and add to `$PATH`.

## Features

### Multi-Providers

Integrate seamlessly with over 20 leading LLM providers through a unified interface. Supported 
providers include OpenAI, Claude, Gemini (Google AI Studio), Ollama, llama-server, Groq, Azure-OpenAI, 
VertexAI, Bedrock, Github Models, Mistral, Deepseek, AI21, XAI Grok, Cohere, Perplexity, 
Cloudflare, OpenRouter, Ernie, Qianwen, Moonshot, ZhipuAI, MiniMax, Deepinfra, VoyageAI, 
any OpenAI-Compatible API provider.

### TUI Mode

Experience an interactive chat TUI with features like tab autocompletion of dot-commands, multi-line 
input support, history, and attachments.

### CLI Mode

Explore powerful command-line functionalities with Harnx's CMD mode.

### Multi-Form Input

Accept diverse input forms such as stdin, local files and directories, and remote URLs, allowing flexibility in data handling.

| Input             | CMD                                          | TUI                              |
| ----------------- | -------------------------------------------- | -------------------------------- |
| CMD               | `harnx prompt hello`                         |                                  |
| STDIN             | `cat data.txt \| harnx prompt`              |                                  |
| Last Reply        |                                              | `.file %%`                       |
| Local files       | `harnx prompt -f image.png -f data.txt`     | `.file image.png data.txt`       |
| Local directories | `harnx prompt -f dir/`                      | `.file dir/`                     |
| Remote URLs       | `harnx prompt -f https://example.com`       | `.file https://example.com`      |
| External commands | ```harnx prompt -f '`git diff`'```          | ```.file `git diff` ```          |
| Combine Inputs    | `harnx prompt -f dir/ -f data.txt explain` | `.file dir/ data.txt -- explain` |

harnx reads stdin only when no prompt arguments are given, so `cat data.txt | harnx prompt explain` sends just `explain`. Pass the data with `-f` instead.

### Agents

Customize agents to tailor LLM behavior, enhancing interaction efficiency and boosting productivity.

> An agent is a Markdown file combining a system prompt with model configuration, tools, variables, and documents.

### Session

Sessions preserve conversation history in a durable NATS log. Handoffs, sub-agent
activity, per-turn token usage, and tool approval requests and decisions are replayed
alongside messages, so clients recover state after reconnects or server restarts.

Human-in-the-loop (HITL) approvals are written by the worker holding the session
lease. Lease fencing and a compare-and-set check on the log tail ensure concurrent
decisions cannot apply the same approval twice. Cancel stops the active run and
clears queued prompts; an approval already being routed completes independently
and a committed decision is not revoked. See the
[server session and approval protocol](crates/harnx-serve/docs/interactions.md#tool-confirmation-and-interaction-interrupts).

When upgrading a cluster, deploy readers that understand new session-log entry
types before enabling writers that emit them; older readers reject unknown entries.

Manual compaction summarizes earlier history into a single entry while keeping recent context.
Trigger it via the CLI (`harnx compact session <agent> <session>`), TUI (`.compact session`),
or Web UI ("Compact session" in the session dropdown). See [Manual Compaction](docs/nats/retention.md#manual-compaction).

### Macro

Streamline repetitive tasks by combining a series of dot-commands into a custom macro.

### RAG

Integrate external documents into your LLM conversations for more accurate and contextually relevant responses.

### Tool Use

Tool use supercharges LLMs by connecting them to external tools and data sources. This unlocks a 
world of possibilities, enabling LLMs to go beyond their core capabilities and tackle a wider 
range of tasks.

#### AI Tools & MCP

Integrate external tools to automate tasks, retrieve information, and perform actions directly 
within your workflow.

#### Bundled tool servers

Harnx ships with native toolset servers and MCP servers ready to enable in your config. See
`example_config/tool_servers/` for ready-to-use templates.

*   **`harnx-fs-tools`** — Filesystem toolset (`read`, `write`, `edit`, `insert`, `re_replace`, `ls`, `grep`, `find`, `rollback_file`)
    *   Deny-all filesystem allowlist with separate read and write permissions; smart output truncation; binary detection.
    *   [Local history snapshots](docs/local-history-guide.md) before and after every mutation.
*   **`harnx-bash-tools`** — Bash command execution (`exec`, `spawn`, `wait`, `terminate`, `read_exec_log`, `rollback_file`)
    *   **Filesystem sandboxing via [birdcage](https://crates.io/crates/birdcage)** (Linux/macOS), with explicit `--allow-*` paths and opt-in common, development-tool, and repository batches.
    *   Process group management (kill-on-drop) and background `spawn` + `wait` pattern.
    *   Path validation and history snapshots around mutating commands.
*   **`harnx-time-tools`** — Time and timezone utilities (`get_current_time`, `convert_time`, `wait`, `wait_until`).
*   **`harnx-plans-tools`** — NATS-backed plan/task/note management (`list_plans`, `add_task`, `get_task`, etc.)
    *   Canonical `cid:plan:` URLs with YAML front-matter markdown documents in JetStream KV.

#### AI Agents (CLI version of OpenAI GPTs)

AI Agent = Instructions (Prompt) + Tools (Function Callings) + Documents (RAG).

<img width="1100" height="760" alt="Image" src="https://github.com/user-attachments/assets/a1cd8de9-b630-40d3-83d1-3ddc53a1bded" />


### Local LLM via llama-server

Harnx can spawn and manage local `llama-server` (from the [llama.cpp](https://github.com/ggml-org/llama.cpp) project) child processes. It communicates over high-performance **Unix domain sockets**, serving OpenAI-compatible chat completions. This allows you to run local GGUF models with streaming and tool use support without heavy in-process builds or external TCP services.

- **Installation**: Install `llama-server` via [GitHub Releases](https://github.com/ggml-org/llama.cpp/releases) or `brew install llama.cpp`.
- **Per-Model Config**: Each model entry in `models[]` specifies its own GGUF source and tuning knobs (`ctx_size`, `n_gpu_layers`, `threads`). One configuration file can serve multiple distinct models.
- **Model Sources (Precedence)**:
  1. `model_path`: Path to a local `.gguf` file (passes `-m`).
  2. `hf_repo`: HuggingFace repo spec (passes `-hf`, e.g. `ggml-org/gemma-3-1b-it-GGUF`).
  3. **Name as Source**: If both above are missing, the model `name` is used as the HuggingFace repo spec.
- **HuggingFace Auto-Download**: When using an `hf_repo` (or a name-based HF spec), `llama-server` automatically downloads the GGUF to the standard HuggingFace cache on first use. No manual download is required.
  - *Note*: Private or gated repos require the `HF_TOKEN` environment variable.
  - *Note*: Auto-download requires a `llama-server` binary built with OpenSSL (included in official releases and `brew` installations).
  - *Note*: First-run downloads can be large; initial readiness may take several minutes.
- **Multi-Process Lifecycle**: Harnx lazily spawns up to one `llama-server` process per distinct runtime configuration. A configuration's identity includes the model source (local path or HF repo) **plus** its tuning parameters (`ctx_size`, `n_gpu_layers`, `threads`, `extra_args`, `socket_path`), so two models that differ only in tuning — even with the same HF repo spec — run as separate processes and are not shared. Only models you actually use will run. Each process holds its own model in RAM/VRAM. All processes are reaped when Harnx exits.
- **Capability Matrix**: chat ✅, streaming ✅, tool calls ✅ (model-dependent), embeddings ❌, rerank ❌, vision ❌.
- **Binary Discovery**: Harnx searches for the `llama-server` binary in this order:
  1. Config `binary_path`
  2. `HARNX_LLAMA_SERVER_BIN` environment variable
  3. System `PATH`
- **Socket Path**: Defaults to `~/.local/share/harnx/llama-server-<pid>-<hash>.sock` (override with the per-model `socket_path` field).
- **Platform**: Unix-only (uses AF_UNIX sockets); not supported on Windows.

See `example_config/clients/llama-server.yaml` for a configuration template.
### Local Server Capabilities

Use standalone `harnx-serve` binary for HTTP deployment:

```sh
$ harnx-serve --addr 127.0.0.1:8000
Web UI:                http://127.0.0.1:8000/
Embeddings API (POST): http://127.0.0.1:8000/v1/embeddings
Rerank API (POST):     http://127.0.0.1:8000/v1/rerank
```

Open the Web UI URL in a browser (requires the web-ui assets — installed by
`cargo xtask install`, or pass `--web-assets <dir>`). The API lines are POST-only
endpoints for programmatic use. When binding to a wildcard host (e.g. `0.0.0.0`),
the printed URL uses loopback (`127.0.0.1`) so it's directly clickable.

Pass `--model <MODEL>` or `--dry-run` as needed.
For interactive agent sessions, use AG-UI control plane exposed by `harnx-serve` under `/v1/agents`. See [crates/harnx-serve/README.md](crates/harnx-serve/README.md).

## Custom Themes

Harnx supports custom dark and light themes, which highlight response text and code blocks.

<p align="center">
  <img width="49%" alt="harnx-themes Dracula (dark)" src="https://github.com/user-attachments/assets/f0755154-a406-416f-8e4f-8462ed9d0d01" />
  <img width="49%" alt="harnx-themes Alucard (light)" src="https://github.com/user-attachments/assets/d0d91b12-ec6b-40b3-82c8-1bb83ab97d1f" />
  <br>
  <em>Dracula (dark) / Alucard (light)</em>
</p>

<!--
  To re-render these GIFs (needs VHS in an environment that allows headless Chromium):
    ./demos/render.sh themes-dark && ./demos/render.sh themes-light
  They land in the gitignored demos/out/. Upload both to GitHub user-attachments
  (drag-and-drop in a PR/issue) and replace the src URLs above.
-->

## Documentation

Start with the [documentation index](docs/README.md) to find a guide by task.

- [Use the CLI](docs/command-line-guide.md) or [TUI](docs/tui-guide.md).
- [Use harnx in the Orca IDE](docs/orca.md), as a stand-in for an agent Orca supports.
- [Define agents](docs/agent-guide.md) and [configure tools and access](docs/configuration-guide.md).
- [Deploy with NATS](docs/nats-ha.md) or [Kubernetes](docs/kubernetes-deployment.md).
- [Develop Harnx](docs/development/README.md): architecture, tests, and implementation contracts.

## Contributing

Follow the [contributor guide](docs/development/README.md) and run the
[required verification](docs/development/verification.md) before committing.

### Conventional Commits

Use [Conventional Commits](docs/development/releases.md#commit-conventions).

### Changeset Files

For release-note entries, follow [the changeset rules](docs/development/releases.md#changeset-files)
and run `python3 scripts/check_changesets.py`.

### Releasing

See [release steps](docs/development/releases.md#releasing).

## License

Copyright (c) 2023-2025 harnx-developers.

Harnx is made available under the terms of either the MIT License or the 
Apache License 2.0, at your option.

See the LICENSE-APACHE and LICENSE-MIT files for license details.

## Lineage

Harnx began as an independently continued derivative of [aichat](https://github.com/sigoden/aichat).
