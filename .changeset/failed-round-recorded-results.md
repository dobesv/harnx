---
harnx: patch
---

When recording one call's result fails partway through a parallel tool round, the calls that already finished and were recorded keep their results. Before, the transcript reported every call in the round as failed, so the model could redo work that had already been done.
