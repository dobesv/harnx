---
harnx: patch
---

Preserve legacy machine feedback JSON through the existing 64 KiB limit. HTTP callers can request bounded 32 KiB pages explicitly with generation, revision and thread filters. Native and local plan readers keep automatic pagination.
