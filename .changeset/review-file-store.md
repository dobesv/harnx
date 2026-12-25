---
harnx: minor
---
`harnx-review --store files` keeps review state in a local directory and runs without NATS (single user, local mode). Add `--mcp-stdio` to serve the review tools to an MCP client; without it, agents can't link reviews or read feedback in this mode.
