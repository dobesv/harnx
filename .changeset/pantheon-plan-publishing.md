---
pantheon: minor
---

Clio now publishes a clean rendering of a stored plan to `refs/plans/<branch>` via the `bash_publish_plan` tool during a PR delivery, adding `Plan: <blob URL>` to the delivery commit next to `Plan-Id:`. The publisher (`scripts/publish_plan.py`) takes the rendered Markdown as a call parameter, scans it for secrets and email addresses, checks the GitHub destination and repository visibility, commits on top of the remote plan ref (reusing the commit when the content is unchanged), and pushes without force.
