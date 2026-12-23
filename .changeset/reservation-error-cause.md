---
harnx: patch
---

Starting a session on the local broker reports why it failed. An error that retrying can't fix, such as a refused write or a bucket that can't be created, is shown at once instead of after 15 seconds as a bare "Timed out reserving a new NATS session ID". When the reservation does time out, the message includes the last failure.
