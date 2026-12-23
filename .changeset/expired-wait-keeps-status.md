---
harnx: patch
---

A sub-agent `session_wait`, or a `session_send` with `wait`, whose time ran out while it was re-reading the child's log reported `unknown` for a child it had already seen running. It now reports `pending`, as other expired waits do.
