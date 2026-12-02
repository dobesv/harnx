---
harnx: minor
---
Add repeatable `--tools-list-patch`, `--tool-call-patch`, and `--tool-result-patch` CLI flags to `harnx-mcp-bridge` and `harnx-mcp-remote` (native NATS and stdio proxy modes) so operators can rewrite MCP tool listings, calls, and results per message using hardened `jaq` expressions.

Patches compile at startup with host-effect builtins, global variables, and imports disabled, enforce bounded expression/document sizes and depth, and report sanitized errors without quoting expressions or message values. Credential protections (native redaction and client-credentials proxy safe error replacement) run on the original upstream result before `--tool-result-patch`.
