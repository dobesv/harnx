---
harnx: patch
---

`harnx-review` with `--store files` reads plan files through the allowed directories as they were when the server started, so a directory later put at the same path isn't read; restart the server after moving or recreating one. `--plan-dir` now needs only `--store files`, not `--mcp-stdio`. With `--mcp-stdio`, many small writes to stdin can no longer hold more memory than the request limit allows.
