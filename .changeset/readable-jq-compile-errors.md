---
harnx: patch
---

A jq filter that doesn't compile now reports what the parser expected, what it found, and the line and column, with a short excerpt, instead of a debug dump that printed the whole filter twice. This covers package patches, agent `patches`, client request patches and the session history `jaq` option. A failed tool server patch also names the package and its patch file.
