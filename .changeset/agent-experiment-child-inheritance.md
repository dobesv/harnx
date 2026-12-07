---
harnx: minor
---
New sub-agent sessions inherit their trusted parent's experiment cohort in their first metadata record. Existing sessions and creation retries keep their original cohort without rereading parent metadata; hidden parent arguments cannot select a cohort.
