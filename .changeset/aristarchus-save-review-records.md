---
pantheon: minor
---
Aristarchus reviews no longer copy review JSON through a model. The new script tools save each record themselves and return compact summaries: `review_save_snapshot` captures the checkout and saves the snapshot note, while `review_save_plan` and `review_save_validation` read the plan's notes and save the plan, group bundles, validation results and the final `.agent/reviews/<slug>.json`. Aristarchus calls them directly instead of having Pytheas re-type each result into a note, which had doubled review time since the review accounting tools arrived. A specialist with no findings note is listed under `missing_results`, a malformed record goes to an `invalid-results` note, and either counts as missing coverage.
