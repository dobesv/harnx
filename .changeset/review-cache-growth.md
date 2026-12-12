---
harnx: patch
---
Enforce disk quotas when refreshing warm review caches or fetching exact commits. Rejected updates no longer leave oversized Git objects or refs available on subsequent requests. The next request rebuilds the discarded replica cache from verified GitHub objects; saved review feedback is unchanged.
