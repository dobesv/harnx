---
harnx: patch
---

Load review diff file contents lazily in `review-web` through a bounded scheduler (max 4 concurrent `/api/file` requests, viewport + 400px `IntersectionObserver` prefetching, priority queue for expand/retry, and drop-on-exit before dispatch), and reuse the embedded `review` payload on `GET .../viewed` to skip redundant reconcile review fetches. While the initial viewed-state read is still pending, each card offers a "Load diff" button; a file 429 keeps already-queued retries and runs them when the cooldown ends; and a transient failure of the old generation's viewed read no longer hides a successor review generation during reconcile.
