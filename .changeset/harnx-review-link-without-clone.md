---
harnx: patch
---
`reviews_link` no longer clones or diffs the repository before answering. It resolves the head and base and their merge base through the GitHub API and returns the same pinned review URL, so linking a large repository no longer runs into the tool's 60-second timeout. `head` and `base` now resolve as branch names or full commit ids only: a name that's only a tag returns `ref_unavailable`. If GitHub doesn't answer within 40 seconds, the call fails with `github_timeout` and no review or link is recorded. Comparing commits with unrelated histories through GitHub now reports `invalid_request: commits have no merge base`, as the local path does, instead of looking like a missing repository.
