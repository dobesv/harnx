---
harnx: minor
---

Breaking change: harnx-review no longer serves the machine HTTP API. Agents read and answer review feedback through the `reviews` tools (`reviews_feedback`, `reviews_reply`, `reviews_resolve`). A hosted auth config that still has a `machines` key fails at startup with "the machine API was removed; remove machines from the auth config"; drop the key and the bearer keys it hashed.
