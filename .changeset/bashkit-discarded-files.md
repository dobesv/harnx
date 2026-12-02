---
harnx: patch
---

The `bash` tool report now lists files a script left in its in-memory filesystem under a `discarded_files` header (first five, long names shortened, plus a `discarded_files_omitted` count), and the tool description says that filesystem is discarded when the script exits.
