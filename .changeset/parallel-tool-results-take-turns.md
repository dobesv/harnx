---
harnx: patch
---
A turn that runs many tool calls in parallel no longer fails with "session log tail kept moving while appending". The worker now records the round's results one at a time instead of letting them race for the end of the session log, and finds where the log ends with one read instead of reading the whole session for every result.
