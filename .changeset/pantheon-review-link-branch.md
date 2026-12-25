---
pantheon: patch
---
Atlas and Sisyphus now pass the pushed branch name, not its commit id, as `head` when they call `reviews_link`, so the review page can offer GitHub's pull request link. They omit `base` when the pull request targets the repository's default branch, and otherwise pass the target branch's name.
