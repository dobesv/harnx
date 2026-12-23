---
harnx: patch
---
Running workers now recover when their NATS activation stream or consumer is deleted or recreated. Before, they retried a consumer that no longer existed until they were restarted, so sessions on that cluster stalled. Workers also detect a consumer left past the end of a recreated stream, which received nothing even after a restart, and replace it.
