---
harnx: patch
---
Bound strict retained command-log input reads to 4 MiB per stream and validate selected available stdout/stderr in running script wait/status reports. Keep ordinary script status-only output unchanged; strict output failures retain command status and log recovery references.
