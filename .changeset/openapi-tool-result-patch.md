---
harnx: minor
---

`harnx-openapi-tools` accepts repeatable `--tool-result-patch <JAQ>` expressions that drop or rewrite fields of new responses before results are sized, previewed, stored as attachments or journaled. Call arguments are still journaled as sent. While any is configured, the server withholds HTTP error bodies for every operation, and a failing patch returns a `patch_error` with the original status instead of the response.
