---
harnx: patch
---

`harnx-review` now refuses a `--public-base` or `--attachment-base` whose path contains `:` (for example `https://reviews.example/:x/`) with a configuration error at startup, instead of panicking while it builds routes. The deployment guide (`docs/deployment/review.md`) now covers running harnx-review as a tool server on the shared harnx NATS account: the NATS permissions it needs (checked by a test against `crates/harnx-review/tests/it/data/nats-permissions.conf`), worker scope setup, a Kubernetes example, nginx access-log settings that keep review tokens and attachment credentials out of logs, and upgrade notes.
