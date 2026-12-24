---
harnx: patch
---

`harnx-review` keeps serving a comparison it already has when corrupt cache directories leave no room to refresh it. Before, the request failed with HTTP 413 as soon as the refresh was due. A cleanup that finishes while another repository is being admitted also no longer produces a false "unbound repositories require operator removal" error. The cached clone's own `committer.name` and `committer.email` settings can no longer push its reflogs past the size the cache reserved.
