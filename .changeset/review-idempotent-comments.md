---
harnx: patch
---
Stop review comments and replies from posting twice after a GitHub rate-limit cooldown. A read `429` no longer cancels a comment or reply that was already sent, and the review UI sends an `Idempotency-Key` header with each draft so a retried create or reply returns the original instead of adding a duplicate. Clients that omit the header keep the old behavior.
