---
harnx: minor
pantheon: minor
coding: minor
---
Add an attribution footer to GitHub comments that agents post through dedicated tools. Middleware `tool_input()` now includes the current `model` (as `client:model`). The example `github-token.yaml` gains a `github-mcp-attribution` middleware for the GitHub MCP comment and review tools. Pantheon adds `bash_gh_issue_comment`, `bash_gh_pr_comment` and `bash_gh_pr_reply`, grants them to Atlas and tells it to use them instead of `gh`. Pantheon and Coding declare the `github-attribution` middleware, and their prompts no longer forbid footers that tools add. Raw `gh` and `curl` posts get no footer.
