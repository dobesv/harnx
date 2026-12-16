---
harnx: minor
---
GitHub API access and credentials now live in a shared `harnx-github` crate, so other tool servers can reuse `harnx-review`'s PAT and GitHub App handling, including per-repository installation lookup and token caching. The client can point at another API base such as Prow's ghproxy, make conditional requests that return `304 Not Modified` with the response's ETag, refuse redirects, raise or lower the response size cap per request, and pass every request through a rate-limit policy hook. `harnx-review` behaves as before.
