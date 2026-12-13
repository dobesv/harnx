---
harnx: patch
---
Include generation-fenced review and viewed revisions in periodic review SSE reconciliation events, so browsers can avoid redundant authorized rereads when both revisions match applied state. Keep periodic leader reads, forced watch recovery and uncached authorization rechecks unchanged.
