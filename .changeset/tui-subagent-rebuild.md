---
harnx: patch
---

Keep sub-agents linked correctly when the TUI rebuilds a transcript, for example after opening a session or compacting it. A failed or interrupted sub-agent call keeps the row that opens its child session. When two prompts run on one child at once, the child's view stays on the newer prompt instead of moving to the older one.
