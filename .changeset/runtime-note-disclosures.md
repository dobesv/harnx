---
harnx: minor
---

Render classified runtime notes as closed native `<details>` disclosures with compact labels in the Web main transcript and archived history modal, replacing raw inline `[Runtime note]` user bubbles while preserving full literal text on expand. Servers opt in via `x-harnx-snapshot-features: runtime-notes` to receive atomic snapshot units (`history_snapshot_start` followed by `MESSAGES_SNAPSHOT`, `session_compaction`, reasoning/coalescing companions, and `history_runtime_notes`) and matching maps on `session/get` and `session/history` responses.
