---
harnx: patch
---

`harnx-mcp-remote --mcp-stdio` now reconnects after the upstream MCP server restarts, expires the session or closes the connection, instead of failing requests until the proxy is restarted. The request that hits the loss returns an error and is no longer resent automatically, since the upstream may already have run it; the next request opens a new connection and fails if that takes more than 10 seconds. The first connection still has no time limit. Without `--oauth-token-url`, the error and log line for a failed connection attempt no longer include the username, password and query string of `--url`, and redact those and the `--bearer-token` and `--header` values if the upstream quotes them back. Quoted usernames and query values under 4 bytes are not redacted, and a `--header` without a colon is still shown in its configuration error. Tool calls that fail because the proxy can't connect count as errors in `harnx_tool_calls_total`.
