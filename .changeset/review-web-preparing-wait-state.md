---
harnx: patch
---

Add waiting and retry handling in `review-web` for `503 preparing` responses while the server clones or fetches a repository. Comparison loads and snapshot reopens (including `POST /api/reviews/open`) show a cloning status message and retry with capped backoff honoring `retry_after_seconds` up to 35 minutes, cancelling cleanly on navigation or non-`preparing` errors. File diff fetches retry `preparing` across repeated quick responses without holding a concurrency slot during backoff while preserving the 60-second per-attempt timeout, and comment creation displays a retryable message without auto-replaying.
