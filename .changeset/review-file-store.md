---
harnx: minor
---
`harnx-review --store files` keeps review state in a local directory and runs without NATS (single user, local mode). The `reviews` tools are not served in this mode yet, so agents can't link reviews or read feedback. Linking, feedback and review of plans held in local files arrive with the MCP mode.
