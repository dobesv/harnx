---
harnx: minor
---

`harnx-review --mcp-stdio --store files` serves the review tools to MCP clients such as Claude Code and Codex, with no NATS broker. Agents can link reviews of pushed branches and of plans held in local files, and answer the comments. Plan files must be in the directory the server was started in or one named with `--plan-dir`. `harnx-review wait` waits for the user to submit a review and prints the feedback.
