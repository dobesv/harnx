---
harnx: patch
---

Validate selected Bash output rows before rejecting malformed UTF-8 elsewhere in a fully captured stream. Strict foreground commands, retained-log reads, and running or finished command reports now accept clean positional windows while still rejecting malformed selected rows, ambiguous grep selections, unreadable captures, and retained sources above the independent input ceiling.
