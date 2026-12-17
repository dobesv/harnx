---
harnx: patch
---
harnx-review no longer refuses to start because of the permissions or ownership of its repository cache directory or that directory's parents: an existing cache root (such as one at mode 0775 under umask 0002, or one in a sandbox or CI temp dir) is used as it is and never chmodded, and the cache roots and local-mode instance directories harnx-review creates still get mode 0700. On a shared multi-user host, provision the cache root as described in the deployment guide.
