---
harnx: patch
---

A worker starts work on a long session faster. The checks it makes before calling the model each read the session's whole log again; they now share one copy, and each later read fetches only the entries written since.
