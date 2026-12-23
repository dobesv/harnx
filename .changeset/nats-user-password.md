---
harnx: patch
---

harnx can log in to a NATS broker with a user and password: set `user` and `password` in `nats_servers/<cluster>.yaml`, or `HARNX_NATS_USER` and `HARNX_NATS_PASSWORD` for workers and tool servers. Credentials written in the URL (`nats://user:password@host` or `nats://token@host`) are now sent too. They were ignored before, so a broker that lets unauthenticated clients in accepted harnx as its default user. If a URL of yours holds credentials that were never used, check them before you upgrade. Harnx no longer prints a broker URL's credentials when a connection fails.
