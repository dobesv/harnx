---
harnx: minor
pantheon: minor
---
Pantheon agents can now read pull requests through the `github_pr` tool server instead of the `gh` CLI. Aristarchus, Atlas, Sisyphus and Pytheas get the eight read tools (pull request details, files, diffs, comments, reviews, checks and stored artifacts). Atlas also gets `comment_on_pull_request` and `update_pull_request` and answers PR feedback with them when they're registered. When it has the write tools (the local Pantheon spec grants it only the read tools) and is asked to post its review on a pull request, Aristarchus publishes it as an "Aristarchus review" artifact tied to the reviewed head commit plus a short linking comment, falling back to a bounded summary comment only when the artifact write is definitely rejected; it still stores the review-result note and replies to its caller either way. Prompts fall back to the `gh` CLI where the tools aren't registered. See docs/github-pr-tools.md.
