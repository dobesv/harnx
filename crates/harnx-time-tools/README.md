# harnx-time-tools

`harnx-time-tools` is a native toolset server providing time and timezone utilities. It runs in NATS mode by default and supports `--mcp-stdio` for MCP backward compatibility.

## Installation

From the repo root:

```bash
cargo install --path crates/harnx-time-tools
```

## Tools

| Tool | Description |
| :--- | :--- |
| `get_current_time` | Get the current time in a specified timezone (default: local). |
| `wait` | Wait for a specified duration (max 3600 seconds). Returns `message`, `started_at` and `ended_at`, in the server's local timezone. |
| `wait_until` | Wait until a specified timestamp. Returns `target`, `waited_seconds`, `started_at` and `ended_at`, in the requested timezone (the server's local timezone by default). |
| `convert_time` | Convert a timestamp between timezones. |

Both waits can end early with `stopped_by: "new_message"` when a message arrives for the caller. `stopped_by: "caller_deadline"` means your own run deadline is near: report now instead of waiting again. Without a caller run context (such as in MCP mode), there is no caller deadline bound.

The start and end times make every wait's result different, so loop protection does not mistake a patient poll for a repeated call.

## CLI Options

| Option | Description |
| :--- | :--- |
| `--name <NAME>` | Override the registered toolset name. |
| `--enable-tool <GLOB>` | Publish only tools matching the glob. Repeatable. |
| `--mcp-http` | Serve MCP over Streamable HTTP at `/mcp`. |
| `--host <ADDR>` | Bind address for HTTP mode (default: `0.0.0.0`). |
| `--port <N>` | Bind port for HTTP mode (default: `3001`). |
| `--mcp-stdio` | Run in stdio MCP mode instead of NATS. Required when launching behind `harnx-mcp-bridge`. |
| `--list-tools [--format text\|json]` | Print the tools this server publishes and exit without connecting to NATS. See [Listing a Server's Tools](../../docs/configuration/tool-servers.md#listing-a-servers-tools---list-tools). |
| `--metrics-addr <ADDR>` | Serve Prometheus metrics at http://ADDR/metrics. |
| `--healthz-addr <ADDR>` | Serve readiness checks at http://ADDR/healthz. |
| `--help`, `-h` | Show help. |

## Native configuration

Run the server directly from a `tool_servers/time.yaml` configuration:

```yaml
command: harnx-time-tools
description: Time and timezone utilities
```

## Stdio MCP mode

To run behind `harnx-mcp-bridge` for stdio MCP compatibility, the wrapped server must pass `--mcp-stdio`:

```yaml
command: harnx-mcp-bridge
args:
  - --name
  - time
  - --
  - harnx-time-tools
  - --mcp-stdio
```

Without `--mcp-stdio`, the native server defaults to NATS mode and the bridge handshake times out.
