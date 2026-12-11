---
harnx: minor
---

Add the standalone `review-web` React and Pierre diff-review browser UI, packaged under `review-web-assets` with release, `cargo xtask`, and Docker image wiring for `harnx-review`. Supports OAuth login with draft preservation, split and unified diffs with context expansion, file and line annotations, shared comments with explicit author Submit readiness, replies and completion, per-user viewed state, live SSE invalidations, and retained annotations when snapshots expire.
