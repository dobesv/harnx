---
pantheon: patch
---
Aristarchus no longer counts a specialist's findings note saved before the current review snapshot. When a review is re-planned after its inputs change, a reviewer that wasn't run again could leave an old "no findings" record, and its files counted as reviewed. `review_save_validation` now lists such a note under `invalid-results` as written before the current snapshot, so its assignment shows as a coverage gap until the reviewer reviews again. `review_save_snapshot` no longer rewrites an unchanged snapshot note, so capturing the same snapshot twice doesn't invalidate every record.
