---
harnx: minor
pantheon: patch
---
`harnx-review` no longer holds a request open while it clones a repository or fetches a missing commit. The clone or fetch runs as a background job; the request waits up to 3 seconds and, if the job hasn't finished, answers HTTP 503 `{"error":"preparing","message":"cloning repository; retry shortly","retry_after_seconds":2}` with `Retry-After: 2`. Retrying succeeds once the job lands, and closing the page or dropping the request doesn't cancel it. Branch freshness refreshes no longer delay a response: it serves the tip already cached while the refresh runs. `reviews_link` starts the clone in the background so the page usually finds it under way. Each process runs at most 4 clone/fetch jobs at a time. A clone that fails for a repository reason, such as exceeding the size limit, is recorded under `.failures/` in the cache root, and every process sharing the root returns that error for 3 minutes without retrying the clone. Job failures are logged to stderr.

The pantheon machine review client's `url` operation retries `preparing` for up to 240 seconds, honouring `retry_after_seconds`, and then returns `{"error":"review_preparing",...,"retry_after_seconds":n}`. `comments`, `reply` and `resolve` don't retry and return the same `review_preparing` result.
