---
harnx: minor
---

Render classified runtime notes as closed native `<details>` disclosures with compact labels in the Web main transcript and archived history modal, replacing raw inline `[Runtime note]` user bubbles while preserving full literal text on expand. Clients opt in via `x-harnx-snapshot-features: runtime-notes` to receive atomic snapshot units (`history_snapshot_start` followed by `MESSAGES_SNAPSHOT`, `session_compaction`, enabled reasoning/coalescing companions, and `history_runtime_notes`), and `session/get`, `session/history`, and `GET .../history` responses include matching `history_runtime_notes` maps.
