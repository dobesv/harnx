---
pantheon: minor
---
Remove the bash `review_url`, `review_comments`, `review_reply` and `review_resolve` tools, the `harnx-review-client.py` machine client behind them, and `REVIEW-CLIENT.md`. Atlas and Sisyphus now collect review feedback only through the `reviews` tool server (`reviews_link`, `reviews_reply`, `reviews_resolve`), which delivers submitted reviews to the session as messages. harnx-review's machine HTTP API is unchanged.
