---
harnx: patch
---
A starting worker now creates the cluster activation stream (`WORK_NOTIFY_<cluster>`) with the configured `replicas`, or raises an existing stream to that count. Before, it always asked for one replica, so the stream had no failover until something published an activation.
