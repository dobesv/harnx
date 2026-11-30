---
harnx: patch
---
Use provider-reported context tokens for automatic compaction and session context usage, estimating only newly added content. Keep the default threshold at 150,000 actual tokens, so long sessions compact earlier. Retain the latest context count across session reloads and improve fallback estimates for code, JSON and reasoning.
