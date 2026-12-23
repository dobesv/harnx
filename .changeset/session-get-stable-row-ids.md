---
harnx: patch
---

`session/get` returns the same row IDs each time it reads an unchanged session. Tool rounds, tool results, runtime notes and other rows with no stored ID used to get a new random ID on every read, so a client couldn't look up a row it had saved earlier. `session/history` now also keeps the IDs of cancel and sub-agent notes.
