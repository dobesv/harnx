---
harnx: patch
---

Fix the orphan stream sweep (the hourly session GC and `harnx delete orphan-streams`) deleting a session that was created in the instant between the sweep's last check and its deletion. The deletion now checks the session's record as its first step and leaves a session that has one.
