---
harnx: minor
---

`harnx-mcp-remote` registers the remote server's tools directly on NATS by default.

This applies in every auth mode: no auth, `--bearer-token`, `--header`, mTLS and `--oauth-token-url` client credentials. Remote MCP servers no longer need `harnx-mcp-bridge` in front of them. The new default needs `--name` (or `HARNX_MCP_REMOTE_NAME`) and runs under a harnx worker, which supplies `HARNX_SERVER_SCOPE` and `HARNX_NATS_URL`. It keeps what the bridge gave you: `--enable-tool <glob>` filtering, attachment overflow for large results, and the upstream's `instructions_template`. The `--tools-list-patch`, `--tool-call-patch` and `--tool-result-patch` flags work here too. The tool catalog is read once at startup, and the worker abandons a launch that hasn't registered within 15 seconds, so a slow token endpoint or handshake can leave the server unavailable.

**Breaking:** `harnx-mcp-remote` no longer runs as a stdio proxy unless you pass `--mcp-stdio`. Add the flag to stdio MCP host configs such as Claude Desktop. Configs that wrap `harnx-mcp-remote` in `harnx-mcp-bridge` should drop the bridge, run `harnx-mcp-remote` directly with `--name`, and move any `--enable-tool` flags to it. `--mcp-stdio` can't be combined with `--credentials-key-file` or `--enable-tool`.

The startup log line of shared mode and the non-OAuth `--mcp-stdio` proxy shows only the `--url` origin instead of the full URL.

`harnx validate` now says that `harnx-mcp-remote` lists tools from a live remote server, which offline validation does not contact, instead of saying it needs user credentials.
