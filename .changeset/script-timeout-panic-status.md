---
harnx: patch
---

A script that reaches its time limit is now always reported as timed out. Before, if a tool panicked while the timeout was stopping it, the script could be reported as failed, with no mention of the time limit.
