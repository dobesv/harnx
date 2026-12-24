---
harnx: patch
---
Tool servers started with `--mcp-http --port 0` now log the address they are listening on. Before, the "serving MCP HTTP at" line showed port 0, so there was no way to tell which port the system had picked.
