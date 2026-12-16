---
harnx: patch
---
For sessions using the cohort log layout, the server now also treats an entry missing from the middle of a session's history as a lost session identity: it retires the session's actor, and the next request attaches a fresh one. Before reporting any such loss, including a history page that ends early, it rechecks the session's record, so a changed or deleted record is reported instead.
