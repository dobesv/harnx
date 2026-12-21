---
harnx: minor
---
Add an optional GitHub webhook receiver to `harnx-github-pr-tools` (`--webhook-addr` / `HARNX_GITHUB_PR_WEBHOOK_ADDR`) so watched pull requests poll soon after GitHub reports activity (best-effort, typically within about a minute and a quarter) instead of waiting for the next regular poll (every 15 minutes for active watches, hourly once idle).
