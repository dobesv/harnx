---
harnx: patch
---
Loop detection now counts a call that keeps failing with the same error when each attempt records a different partial result, such as a sub-agent call that starts a new child session and times out every time.
