---
harnx: patch
---
A `timeout_secs` that a client sends to `harnx-serve` no longer extends an agent's shorter `run_limits.timeout_secs` when only the workers have the agent files. The worker now uses the shorter of the two. A client timeout longer than `harnx-serve`'s own global limit is also no longer ignored when the agent's limit is longer still. Update workers before `harnx-serve`: an older worker still lets the client's value replace the agent's limit.
