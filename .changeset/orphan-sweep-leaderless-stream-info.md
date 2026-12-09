---
harnx: patch
---
Fix the orphan stream sweep (the hourly session GC and `harnx delete orphan-streams`) trusting a stream's age and message count from a reply sent while the stream had no leader. During an election any replica answers `STREAM.INFO` from its own store, so a lagging replica could make a recently written `SESSION_` stream look idle. The sweep now counts such a reply as an error and leaves the stream for a later pass.
