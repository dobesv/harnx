---
harnx: patch
---

A compaction's summary no longer appears as if it were the agent's reply. When a session was compacted during a turn, clients showed the summary live as it was written, and the CLI could print it with the reply. They now show only that the session is being compacted. The web UI and the TUI still show the finished summary in the session's history.
