---
harnx: patch
---
Reject warm review-cache ref and binding growth before publishing it, including metadata-only pins, while keeping ready readers concurrent. Report terminal cache-capacity errors when corrupt or unbound directories require operator removal, without delaying recovery through clone-failure backoff. Add direct busy-handoff and Windows reparse-policy regressions.
