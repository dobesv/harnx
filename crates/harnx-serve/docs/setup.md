# HTTP server setup and quickstart

[Documentation](../../../docs/README.md) · [harnx-serve](../README.md)

Install the server, configure its cluster, and serve Web UI assets.

## Overview

The server allows external clients (such as IDE plugins or web interfaces) to interact with `harnx` agents over HTTP. It supports agent execution, session management, and MCP tool orchestration.

## AG-UI Runs

When a prompted AG-UI run is rejected by its session, the request fails with HTTP 409 and the rejection reason before any stream opens.

## Remote Agents

harnx-serve supports remote `agent@cluster` agents via the same mechanism as CLI/TUI. Agent resolution uses `AgentRef::parse` and `Config::use_agent`, which validates the cluster via `nats_servers/<cluster>.yaml` and records `remote_agent` state.

**URL encoding:** The `@` in agent names is percent-encoded. Example:
- `sisyphus@shared` → `/v1/agents/sisyphus%40shared`
- Package-qualified remote: `coding/coder@shared` → `/v1/agents/coding%2Fcoder%40shared`

**Cluster-client mode:** When `HARNX_NATS_SERVER=<cluster>` is set, the server connects as a client to that cluster. Agents on the default cluster are displayed without the `@cluster` suffix in the web UI (e.g., `sisyphus` instead of `sisyphus@shared`), since the cluster is implied by the routing. Agents on other clusters retain their suffix. This applies to agent listings, detail pages, and handoff events.

A session targeting a remote agent runs its turns on a worker in that cluster. A server addressing only remote agents never starts a local broker or worker. Per-cluster JetStream namespaces isolate storage; session storage keys use only the bare agent name plus session ID. See [`docs/nats-ha.md`](../../../docs/nats-ha.md) for the `agent@cluster` convention and catalog discovery.

## Installation

To install `harnx-serve` from the `harnx` workspace:

```sh
cargo install --path crates/harnx-serve
```

## CLI Options

| Option | Short | Description |
| :--- | :--- | :--- |
| `--addr <ADDRESS>` | `-a` | Listen address (default from `config.yaml` or `127.0.0.1:8000`). |
| `--user-id-source <SOURCE>` | | Identity source (`header:NAME`, `header-csv:NAME`, `cookie:NAME`, or bare `NAME`); repeat in priority order. Replaces `serve_user_id_sources` from config when supplied. |
| `--group-header <NAME>` | | Trusted group header spec (`header:NAME`/bare `NAME` for one opaque item per field; `header-csv:NAME` for quoted lists); repeat to collect all items. Replaces `serve_group_headers` from config/environment when supplied. |
| `--role-header <NAME>` | | Trusted role header spec (same syntax as `--group-header`); repeat to collect all items. Replaces `serve_role_headers` from config/environment when supplied. |
| `--access-rules <PATH>` | | Access rules file (default: `access.yaml` in the harnx config directory; env `HARNX_ACCESS_RULES`). Enables identity-based access control. |
| `--public-url <URL>` | | URL a browser uses to reach the Web UI (default from `config.yaml`; inferred from request when unset; required with `--attachment-base`). |
| `--attachment-base <URL>` | | Root URL of a separate origin for attachment previews, such as `https://harnx-files.example/` (default from `config.yaml` or `HARNX_SERVE_ATTACHMENT_BASE`; needs `--public-url` and a secret). |
| `--attachment-addr <ADDRESS>` | | Address the attachment origin listens on (default from `config.yaml`, `HARNX_SERVE_ATTACHMENT_ADDR`, or `127.0.0.1:8001`; needs `--attachment-base`). |
| `--attachment-secret-file <PATH>` | | File holding the attachment signing secret (overrides `HARNX_SERVE_ATTACHMENT_SECRET_FILE`; `HARNX_SERVE_ATTACHMENT_SECRET` sets it directly). |
| `--model <MODEL>` | `-m` | Select a specific LLM model to use. |
| `--dry-run` | | Echo prompts instead of sending them to the LLM. |
| `--web-assets <PATH>` | | Directory of web-ui static assets to serve (default: `~/.local/share/harnx/web-assets`, XDG-aware). |

## Web UI assets

The `--web-assets` option specifies the directory where the server looks for the Web UI's static files (HTML, JS, CSS).

- **Default path**: `~/.local/share/harnx/web-assets` (XDG-aware; honors `HARNX_DATA_DIR` and `XDG_DATA_HOME`).
- **Behavior**: Assets are optional. If the directory or a requested file is missing, the server returns 404 for those paths but continues to function. `/v1/*` API routes take precedence.
- **Obtaining assets**: Each release publishes prebuilt `harnx-web-assets-<version>.tar.gz` and `harnx-web-assets-<version>.zip` archives on the [GitHub Releases page](https://github.com/dobesv/harnx/releases). Download one, extract it into `~/.local/share/harnx/web-assets`, or point `--web-assets` at the extracted directory.
- **Build from source**: If you prefer, build the UI yourself and copy it into the assets directory:

```sh
# From the repository root
cd web
pnpm install
pnpm build
mkdir -p ~/.local/share/harnx/web-assets
cp -r dist/* ~/.local/share/harnx/web-assets/
```

Alternatively, point the server directly at the build output:
```sh
harnx-serve --web-assets ./web/dist
```

## Quickstart

1. **Start server:**
   ```sh
   harnx-serve --addr 127.0.0.1:8000
   ```

2. **Subscribe to a session (SSE):**
   ```bash
   curl -N -X POST http://127.0.0.1:8000/v1/agents/my-agent/sessions/my-session \
     -H "Accept: text/event-stream" \
     -H "Content-Type: application/json" \
     -d '{"messages":[]}'
   ```

3. **Send a prompt via JSON-RPC:**
   ```bash
   curl -X POST http://127.0.0.1:8000/v1/agents/my-agent/sessions/my-session \
     -H "Content-Type: application/json" \
     -d '{
       "jsonrpc": "2.0",
       "id": 1,
       "method": "session/prompt",
       "params": { "text": "Hello, agent!" }
     }'
   ```

### Roadmap

- **Phase 1:** Text streaming, content negotiation, session enumeration, and history. (Done)
- **Phase 2:** Two-plane model (SSE + JSON-RPC), multi-subscriber broadcast, session cancellation. (Current)
- **NATS sessions:** Shared state and durable session persistence are NATS-backed.
