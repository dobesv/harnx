---
harnx: patch
---

`harnx call tool` and `harnx call bash` now start the tool servers that middleware helper tools need. Before, a call through middleware such as `aws-creds` failed with "middleware tool ... is not allowlisted" unless something else had already started the helper's server.
