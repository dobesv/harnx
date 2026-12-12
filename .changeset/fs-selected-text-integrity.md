---
harnx: patch
---

Allow strict filesystem text reads to return valid positional windows when malformed UTF-8 is confined to excluded rows. Keep full-source validation for grep-dependent selection, reject malformed selected rows, and validate grep syntax on empty files in both Model and Script results.
