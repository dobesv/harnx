---
harnx: minor
---

Breaking change: harnx-review now uses one cache root in both modes, `--cache-root` or else `<user cache dir>/harnx-review`, and no longer takes an exclusive startup lock on it. Hosted deployments that relied on the old `.harnx-review-cache` default in the working directory start with an empty cache at the new location, which costs one cold re-clone per repository; set `--cache-root` to keep a specific path, and in Kubernetes point it at a volume inside the pod. `--local-cache-base` (`HARNX_REVIEW_LOCAL_CACHE_BASE`) is removed: use `--cache-root` (`HARNX_REVIEW_CACHE_ROOT`). When the OS reports no user cache dir, the Unix fallback `<temp dir>/harnx-review-<uid>` is now created `0700` and refused unless it's a real directory owned by the current user and not group- or world-writable.
