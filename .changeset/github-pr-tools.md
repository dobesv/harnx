---
harnx: minor
pantheon: minor
---
New `harnx-github-pr-tools` tool server lets an agent watch a GitHub pull request with `watch_pull_request`, `unwatch_pull_request` and `list_pull_request_watches`. It polls GitHub with conditional requests and sends the watching session one message per poll with new comments, submitted reviews, failed checks, a merge conflict, or the merge or close, waking the session if it's idle. Watches are stored in a new `harnx_pr_watches` NATS KV bucket (the `pr_watches` module in `harnx-blob-store`), expire 3 days after they were last registered, and one replica polls at a time under a lease. It uses a GitHub App, `GH_TOKEN`, `GITHUB_TOKEN` or `gh auth token`, and `HARNX_GITHUB_API_URL` can point it at a caching proxy such as ghproxy. The binary ships in release archives and the Docker image. See docs/github-pr-tools.md.

Pantheon adds a `github_pr` tool server (`linger: never`), gives Sisyphus and Atlas the watch tools, and tells them to watch a pull request after opening or updating it; locally they still wait for it to stabilize first.
