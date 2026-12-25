---
harnx: patch
---
`harnx-review` now shows the pull request link next to the submit button once your approval (with 0 selected comments) is saved. It shows a secondary link to an existing PR (`PR #<n> (<state>)`), a primary "Open pull request" link when no PR exists and the remote branch still matches the pinned commit, or a "Branch moved past pin" badge if the branch has moved. When a PR link or badge is shown beside it, the "Already ready (0)" button uses the secondary style while staying clickable. Nothing is shown for plan or worktree reviews, when the PR lookup fails, or when the comparison has no branch labels.
