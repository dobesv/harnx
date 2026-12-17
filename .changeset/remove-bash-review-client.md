---
pantheon: minor
---
Remove the bash `review_url`, `review_comments`, `review_reply` and `review_resolve` tools, the `harnx-review-client.py` machine client behind them, and `REVIEW-CLIENT.md`. Atlas and Sisyphus now collect review feedback only through the `reviews` tool server (`reviews_link`, `reviews_reply`, `reviews_resolve`), which delivers submitted reviews to the session as messages. `wait_for_pr_stable` no longer polls a review service: the `expected_sha` parameter, the `--review-base-url` and `--expected-sha` flags and the `HARNX_REVIEW_*` client variables are gone, and it waits on GitHub only. `--max-wait-seconds` still bounds the whole wait, now through `scripts/wait-deadline.py`. harnx-review's machine HTTP API is unchanged.
