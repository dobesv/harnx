---
harnx: patch
---
For sessions using the cohort log layout, when the server refreshes a session's history before answering a history request or subscription and finds that an entry the history needs has been purged from the session's log, it now treats this as a lost session identity rather than a history read warning: it retires the session's actor, and the next request for the session attaches a fresh one. When the session's record has also changed or been deleted, that change is reported instead.
