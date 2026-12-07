---
harnx: patch
---
Keep session-wide server cancellation within its existing two-second budget by reading only the retained log tail initially and bounded newer rows after append conflicts. Unreadable historical entries no longer prevent stopping a session with a healthy tail.
