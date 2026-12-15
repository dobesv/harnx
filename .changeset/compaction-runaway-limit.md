---
harnx: minor
pantheon: minor
coding: minor
---

Stop a turn that keeps compacting without new input. A new `max_compactions_without_input` setting (global, per agent front matter, or `HARNX_MAX_COMPACTIONS_WITHOUT_INPUT`) ends the turn with the new termination kind `compaction_limit` after that many compactions since the last user prompt or steering message; one-shot runs exit with code 2, and sending another message to the session resumes it from the saved summary. Compaction summaries now also include a progress check that says whether the agent is progressing, stalled or looping. The shipped Pantheon agents, `coder` and the example agent set the limit (10 for `iris`, `hephaestus`, `sisyphus`, `atlas` and `coder`, 5 for the rest).
