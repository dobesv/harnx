---
harnx: patch
---
harnx now raises the replica count of an existing cluster activation stream (`WORK_NOTIFY_<cluster>`) to the configured `replicas`. Before, a stream first created with one replica kept it, so no session on that cluster could be activated while the server holding the stream was down. harnx never lowers the count, and if the NATS server refuses the raise it logs a warning, keeps using the stream, and waits 10 minutes before trying again.
