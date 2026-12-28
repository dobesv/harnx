---
harnx: patch
---

Claude Code and Codex can install a `harnx-review` plugin from this repository, to review pushed branches and plan files in a browser without harnx or NATS. In Claude Code, run `/plugin marketplace add dobesv/harnx` and `/plugin install harnx-review@harnx`; in Codex, run `codex plugin marketplace add dobesv/harnx` and `codex plugin add harnx-review@harnx`. Then ask the agent to set up harnx-review. In local mode, `harnx-review` now reads the GitHub token from `harnx-review/github-token` in your config directory (`~/.config` on Linux) when neither `--github-token-file` nor `HARNX_REVIEW_GITHUB_TOKEN_FILE` is set. A `--plan-dir` that doesn't exist is now skipped with a warning instead of stopping startup.
