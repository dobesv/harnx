---
harnx: patch
---
Bound completed synchronous session_new and session_prompt replies with shared async response fitting and child-history recovery. Preserve control metadata, reject impossible identities before dispatch, and report completed-turn metadata overflow without rerunning child work.
