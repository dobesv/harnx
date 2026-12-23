---
harnx: patch
---

More AG-UI requests that a retry can fix now answer HTTP 503 instead of an error that looks final. Resuming a run returned 500 when the server never got an answer about the approval decision, and a prompt returned 409 when its session was deleted just before the prompt was admitted. When a request is refused because the server could not read the session, the server log now names the session and the cause.
