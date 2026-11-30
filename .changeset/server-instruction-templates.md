---
harnx: minor
pantheon: patch
---
Render shared tool-server instructions once per model request and reduce repeated subagent tool documentation.

Native tool servers can register a Jinja instruction template, rendered when their tools are selected directly or through Bash code mode. Subagent session tools share one delegation guide across all targets while retaining full CLI/MCP help, parameter contracts and target deadline guidance. Bash code mode uses the same mechanism for its language guide, and compaction estimates account for the compact definitions plus shared instructions.
