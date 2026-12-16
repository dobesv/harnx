---
harnx: patch
---
Cut the GitHub and git work the review service does per file. Each file, snapshot, review open and machine url request now runs the backend GitHub authorization once instead of twice, and replicas remember verified managed comparisons so later file requests skip the merge-base and file-listing commands. A warm file request on a large pull request drops from 9 GitHub requests and 13 git commands to 6 and 8. Access is still checked on every request, and configured-local sources never use the cache. The viewed-state GET response also includes the review version it was read against, so the review page can skip a separate review request.
