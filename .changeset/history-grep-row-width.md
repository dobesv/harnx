---
harnx: patch
---

Searching an earlier tool result with `grep` in the session history tool shows as much of a long matching line as `max_output_bytes` allows. A row could come out narrower than necessary when a slightly wider one reached the start or end of the line and fit.
