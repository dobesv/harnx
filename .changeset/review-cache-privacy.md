---
harnx: patch
---
Keep fetched review repositories behind an owner-private cache root on Unix, including during staging. Reject existing roots with unsafe permissions, ownership or symlink paths before using cached data. Existing insecure caches require a fresh private location; non-Unix deployments must provision equivalent inheritable filesystem ACLs.
