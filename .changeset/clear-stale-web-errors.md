---
harnx: patch
---

The web UI error banner now clears request, run and compaction errors once the session recovers. A request or stream error, such as an HTTP 503 while attaching, clears when a later request starts successfully. A run error stays visible across idle refreshes and clears when a later run starts producing output. A compaction error clears when another compaction starts or completes. Session history warnings stay until you act or switch sessions, and no longer hide other errors. If a later run finishes before the web UI attaches, the earlier run error stays visible until new output arrives, you act, or you switch sessions.
