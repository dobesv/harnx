---
harnx: patch
---
Web UI transcripts appear faster: serve reuses its NATS connection to a configured cluster and skips repeated work when a session is opened.
