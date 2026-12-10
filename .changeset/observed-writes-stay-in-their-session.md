---
harnx: patch
---

Fix a prompt, interrupt, compaction request or surface action sent through `harnx serve` being accepted for a session that was deleted and created again under the same ID in the instant before the write. The write is now refused, and a write to a session that was already deleted no longer creates a log for it.
