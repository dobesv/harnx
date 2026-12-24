---
harnx: patch
---
A worker that gives up on a session whose metadata record can't be read now hands the activation back at once. It used to retry reading the same record for 45 seconds on every attempt, holding the session's lease meanwhile.
