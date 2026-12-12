---
harnx: patch
---

Distinguish GitHub primary and secondary rate limits from repository-access denial in review authorization, returning sanitized retryable errors and Retry-After hints without replaying writes or bypassing access checks.
