---
harnx: patch
---
Discard cached server state when an observed session is deleted or recreated. A new owner reusing the same session ID no longer receives the previous owner's pending interaction or private URL challenge; stale attachments retire and a fresh attachment reads the new session.
