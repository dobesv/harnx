---
harnx: minor
pantheon: patch
coding: patch
---
Add a per-server `linger` setting to worker-managed tool servers. In a `tool_servers/*.yaml` file, `linger: <seconds>` overrides the worker-wide 60-second idle window for that server, and `linger: never` prevents idle shutdown until the worker shuts down. A crashed `never` server stays down until the worker restarts. Leaving `linger` unset keeps today's behavior. Edits to `linger` take effect after a worker restart. A server whose first start was abandoned, for example by a timed-out tool reservation, is now started by the next request instead of staying unavailable.
