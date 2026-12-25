---
harnx: patch
---
`harnx-review` infers the head branch for reviews linked by commit id when exactly one eligible remote branch points at the reviewed commit. A pull request link additionally requires a base branch label. With an inferred head, the review page shows its name in the header, and "Open PR" (or the existing pull request) appears as it does for reviews linked by branch name.
