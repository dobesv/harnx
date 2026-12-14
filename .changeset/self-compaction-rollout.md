---
pantheon: minor
---

Pytheas and Atlas now get context-size notes at 180,000 tokens and can compact their own context with `harnx_agent_session_compact`, as Iris and Hephaestus do. Pytheas's automatic threshold stays at 800,000 tokens. Atlas's rises from 200,000 to 300,000 so that it has room to reach a task boundary after the first note.

Iris's automatic compaction threshold drops from 600,000 to 300,000 tokens. Iris often kept working past the first note, so its requests grew larger than before self-compaction was added.
