---
harnx: patch
---
Startup and worker log lines report the release version without a git commit: the `harnx start` line drops `build=`, and worker lines show `version=` in its place. Building from source no longer recompiles `harnx-runtime` and the crates that depend on it after every commit.
