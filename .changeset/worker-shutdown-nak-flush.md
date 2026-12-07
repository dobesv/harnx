---
harnx: patch
---
Fix a worker stopped with SIGTERM sometimes leaving its session to wait out the 30-second activation ack wait before another worker picked it up. On a named NATS cluster, the worker flushed a different connection from the one that carried its activation NAK, so the process could exit with the NAK still unsent. Shutdown now flushes the activation consumer's own connection.
