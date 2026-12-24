---
harnx: patch
---
Structural reads recover after an outline runs out of time. Indexing a large document stops after about 2 seconds, which a busy machine can exceed, and the partial result was cached. Every later outline or `select` of the same content then failed in that process, even once the machine was idle. The next read now indexes the document again.
