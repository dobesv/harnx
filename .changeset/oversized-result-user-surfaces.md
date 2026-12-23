---
harnx: patch
---

When a tool result is too large for the session log, the original saved for `attachment_read` no longer includes user-only data such as interactive surfaces, so the model can't read them there. The session still keeps the surfaces, and frontends show them as before.
