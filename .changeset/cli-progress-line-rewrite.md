---
harnx: patch
---
`harnx prompt` (non-TUI) now updates long-running progress in place when stderr is an interactive terminal. Repeated `[sub-agent] running ... elapsed=…` heartbeats for one sub-agent, and repeated `⋯ <tool> still running (…)` notices for one tool call, overwrite the previous line instead of adding a new one each time, as long as nothing else was printed in between. Lines asking for input (`[sub-agent] awaiting ...`) and final `done`, `failed` or `cancelled` lines are never overwritten. Pipes, log files, `TERM=dumb` and Windows still get one line per update, unchanged.
