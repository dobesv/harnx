---
pantheon: minor
---
Remove the `wait_for_pr_stable` bash tool and its `wait-for-pr-stable.sh` script. After Clio pushes, Atlas and Sisyphus register a `github_pr` watch on the branch, give the user the delivery link (and the review link, when they made one), and end the turn instead of blocking until the pull request settles. The watch wakes them when the pull request is opened, gets comments, reviews or failed checks, stops merging cleanly, or is merged or closed. Passing checks send no message, so agents no longer report a pull request as stable.
