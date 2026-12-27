---
pantheon: minor
---

Daedalus, Sisyphus, Coeus and Techne now get context-size notes at 180,000 tokens and can compact their own context with `harnx_agent_session_compact`, as Atlas, Hephaestus, Iris and Pytheas do. Their automatic thresholds rise so that they can reach a natural break after the note: Daedalus from 200,000 to 600,000 tokens, Sisyphus from 200,000 to 300,000, and Coeus and Techne from the global default to 600,000. Longer sessions on these four agents send more context per request.

This targets a loop seen in Daedalus: an automatic compaction in the middle of planning, after which it fetched the same research again and soon compacted once more. These agents now compact at a point they choose, with notes that name the plan notes holding their research, and are told not to reload that research afterwards.
