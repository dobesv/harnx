---
harnx: patch
---
On Windows, the local `nats-server`, workers and tool servers that harnx starts now stop when harnx exits, including after a crash or a forced stop. Before, a `harnx-serve` that had started the local `nats-server` left it running.
