---
harnx: patch
---
Load session transcripts in the Web UI much faster on remote NATS clusters: harnx-serve now reads a session's log with one bulk read per pass instead of one request per entry, and no longer rechecks session metadata around every entry.
