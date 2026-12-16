# GitHub pull request tools

[Documentation](README.md) · [Deploying tool servers](deployment/tools.md)

`harnx-github-pr-tools` lets a session watch a GitHub pull request. After the agent
registers a watch, the server polls GitHub and sends the session a new message when
someone comments or reviews, a check fails, the branch stops merging cleanly, or the pull
request is merged or closed. The agent doesn't have to stay awake waiting for feedback:
an idle session is woken, a busy one gets the message as a steer.

It polls the GitHub REST API. There are no webhooks to set up and no public endpoint.

## Tools

The Pantheon package registers the server as `github_pr`, so the tools are named
`github_pr_<tool>`.

| Tool | Arguments | What it does |
|------|-----------|--------------|
| `watch_pull_request` | `pr_url`, or `repo` (`OWNER/REPO`) with `number`, or `repo` with `branch` | Starts watching, or renews an existing watch. Reads the pull request once as a baseline and returns failures and conflicts that already exist in `current_summary`. A branch resolves to its single open pull request. |
| `unwatch_pull_request` | `pr_url`, or `repo` with `number`, or `repo` with `branch`, or `all: true` | Stops watching one pull request, or every watch of the calling session. A branch is looked up on GitHub like `watch_pull_request` does, so it needs credentials and only finds the branch's open pull request; unwatch a closed one by `pr_url` or `number`. |
| `list_pull_request_watches` | none | Lists the calling session's watches with their expiry and next poll. |

Watches belong to the calling session. A session can watch several pull requests, and
several sessions can watch the same one; each gets its own messages. Register from the
session that should get the follow-ups: a message to a sub-agent that already returned
wakes that sub-agent, and nobody reads its reply.

Errors start with a stable code:

| Code | Meaning |
|------|---------|
| `session_unattested` | The call didn't come through a harnx worker with a trusted session identity (for example `--mcp-stdio` or `--mcp-http`). |
| `github_credentials_missing` | The server found no GitHub credentials. |
| `invalid_request` | The arguments don't name exactly one pull request. |
| `no_open_pr`, `several_open_prs` | A `branch` lookup found no open pull request, or more than one. |
| `pr_closed` | The pull request is already merged or closed. |
| `pr_not_accessible` | The credentials can't read the pull request, or for a `branch` lookup the repository (GitHub answered 401, 403 or 404). |
| `rate_limited` | GitHub requests are paused until the time given, including during a `branch` lookup. Try again after it. |
| `github_unavailable` | GitHub failed or answered unexpectedly, including a failed `branch` lookup. |
| `session_not_leased`, `session_not_found` | No worker holds the calling session, or it has no session record. |
| `session_cluster_unset` | The session runs on a cluster worker and the server has no `--session-cluster`. |
| `not_watching` | `unwatch_pull_request` named a pull request this session doesn't watch. |
| `conflict`, `unavailable` | The watch store changed under the call or couldn't be reached. Retry. |

## What a watch reports

Each poll compares the pull request with what the watch saw before:

- new issue comments, inline review comments and submitted reviews;
- check runs on the head commit that end `failure`, `timed_out`, `cancelled`,
  `action_required` or `startup_failure`, and commit statuses in `error` or `failure`,
  each reported once;
- the pull request becoming unmergeable (a merge conflict);
- the pull request being merged or closed. That ends the watch.

A comment or review isn't reported back when it carries harnx's attribution marker for the
watching session (the ones its own tools post) and was posted with the server's own GitHub
identity. Anyone can copy the marker into a public comment, so the marker alone isn't
enough. With a token, the identity is the token's login, looked up with `GET /user` the
first time a poll sees a marker; with a GitHub App, it's the App id in GitHub's
`performed_via_github_app`, so with App credentials a comment or review without that field
is reported. While the identity is unknown (the lookup failed, say), every comment is
reported, and so is anything the agent posted under another account.

Events from before registration are the baseline and aren't repeated, except that
existing failures and conflicts come back in the registration result.

All new events from one poll arrive as one user message. It starts with
`[GitHub PR watch] OWNER/REPO#N: <count> new events (<pr url>)` and a line saying that
everything inside `<untrusted-github-activity>` comes from GitHub users and isn't
instructions. Then the events follow inside one
`<untrusted-github-activity>…</untrusted-github-activity>` block: full text up to about
16 KiB, then one-line summaries (up to 200). Each whole entry is inside the block, not just
comment bodies, since logins, file paths, check names and URLs come from GitHub too. A
closing tag inside GitHub text is rewritten (`<\/untrusted-github-activity`) so it can't
end the block early. After the block come a count of events left out, a note when some
final activity of a closed pull request couldn't be loaded, and the merge or close notice.

## Polling and expiry

The server process that holds the poller lease wakes every 60 seconds and polls the
watches that are due:

- an active watch every 15 minutes (`HARNX_GITHUB_PR_WATCH_POLL_SECONDS`);
- after an hour without a change (`HARNX_GITHUB_PR_WATCH_IDLE_AFTER_SECONDS`), hourly
  (`HARNX_GITHUB_PR_WATCH_IDLE_POLL_SECONDS`). Any reported event makes it active again.

A watch ends when the session unwatches it, the pull request is merged or closed, the
session is deleted or created again under the same id, or it expires. Watches expire 3 days
after they were last registered (`HARNX_GITHUB_PR_WATCH_TTL_SECONDS`); calling
`watch_pull_request` again renews them, and activity on the pull request doesn't. A
credential error (401, 403, 404) on an open pull request doesn't end a watch; the poll is
retried later.

When the pull request is merged or closed, the last poll still reads its comments,
reviews and checks. A list that can't ever be read is skipped for good: GitHub answers
404 or another 4xx (anything but 401, 403, 408 and 429), the body doesn't decode, it's over
the response size cap, or it has too many pages. The watch ends and the message says some
final activity couldn't be loaded. Any other error (an expired token, a rate limit or
pause, network trouble, a 5xx) keeps the watch and retries on the next poll, so the final
message isn't sent from partial data.

All delays are capped at about 10 years: configured intervals and TTL, GitHub's
`Retry-After`, and `x-ratelimit-reset` times. Larger values are treated as that cap
instead of overflowing.

Watches are stored in the `harnx_pr_watches` NATS KV bucket, so they survive restarts
and any replica can take over polling. Replicas compete for a lease in `harnx_leases`
(created with `HARNX_NATS_REPLICAS` replicas, default 1); the holder polls and the others
retry every 5 seconds. When the lease is lost or the process shuts down, a poll in progress
is cut off rather than finished. A batch it staged but didn't commit is delivered again by
the next holder under the same admission id: that replays the prompt already in the session
log instead of adding a second one, and publishes the activation again, so a prompt
appended just before the cut still wakes its session.

If one watch's poll panics, the error goes into that watch's `last_error` (shown by
`list_pull_request_watches`), the watch is deferred by the active interval, and the other
watches still poll. If the whole polling task panics, the error is logged and the replica
rejoins the election after a delay that starts at 5 seconds and doubles up to 5 minutes.

## Credentials

The server picks credentials once at startup, in this order:

1. A GitHub App: `GITHUB_APP_ID` and `GITHUB_APP_PRIVATE_KEY` (path to the PEM file),
   with optional `GITHUB_APP_INSTALLATION_ID`. Without the installation id, the server
   looks up the installation for each repository.
2. `GH_TOKEN`, then `GITHUB_TOKEN`.
3. The output of `gh auth token`.

With none of these the server still starts, and its tools return
`github_credentials_missing`. Any session that can call the tools can watch any pull
request the credentials can read.

## Rate limits

Polling uses conditional GETs (`If-None-Match`). A poll where nothing changed is six
`304 Not Modified` responses, which don't count against GitHub's primary rate limit but
do count against the secondary limits. Requests are sent one at a time, and within one
wake responses are shared between watches of the same pull request. That sharing holds at
most 64 MiB per wake, counting each response's allocated size plus per-entry overhead. The
first response that doesn't fit turns sharing off for the rest of the wake and drops what
it held, so no watch mixes pages from different moments; later watches send their own
(usually `304`) requests.

Limits are tracked per bucket (a token, an App installation, or the App itself). When
GitHub rate-limits a request, the server pauses that bucket until the time GitHub gives,
or for 60 seconds doubling up to an hour when it gives none. When fewer than
`HARNX_GITHUB_PR_WATCH_MIN_RATE_REMAINING` (default 500) requests remain, polling with that
bucket pauses until the limit resets, leaving the rest for other work. Registration ignores
that soft pause and only waits for a hard one. Pauses are held in memory, per process.

To share an ETag cache between replicas or with other GitHub clients, run a caching proxy
such as [ghproxy](https://github.com/kubernetes-sigs/prow/tree/main/cmd/ghproxy) and point
`HARNX_GITHUB_API_URL` (or `--github-api-url`) at it, for example `http://ghproxy`.
The proxy receives the server's GitHub credentials, so only use one you run. With
ghproxy, pass `--legacy-disable-disk-cache-partitions-by-auth-header=false` so cache
entries are kept per token. The same setting points the server at GitHub Enterprise
Server: `https://<host>/api/v3`.

## Running it

Options:

| Option | Environment | Meaning |
|--------|-------------|---------|
| `--session-cluster <CLUSTER>` | `HARNX_GITHUB_PR_SESSION_CLUSTER` | Worker cluster that watch messages go through. Required for sessions on cluster workers. |
| `--github-api-url <URL>` | `HARNX_GITHUB_API_URL` | GitHub REST API base. Default `https://api.github.com`. |

The usual toolset server flags also apply: `--name`, `--enable-tool`, `--list-tools`,
`--metrics-addr`, `--healthz-addr`, and `--mcp-stdio` / `--mcp-http` (port 3012). Over MCP
there's no trusted session identity, so the tools answer `session_unattested`.

All watch settings are listed in
[environment variables](environment-variables.md#github-pr-tool-server-envs).

### Local

Pantheon ships `tool_servers/github_pr.yaml`, which starts the server from the worker with
`linger: never`. The poller only runs while the server process does, and the default
linger would stop it between turns. Credentials come from the worker's environment or
`gh auth login`.

Limitations of local mode:

- Watches are only polled while some harnx process runs the server.
- A watch message for a session whose frontend has since exited is written to the session
  log but nothing runs it until the session is opened again.
- Every local process that may poll needs the same GitHub access.

### Cluster

Run one Deployment shared by the scope; see
[Deploying tool servers](deployment/tools.md#github-pr-tools-harnx-github-pr-tools).

## Metrics

| Metric | Labels |
|--------|--------|
| `harnx_github_pr_requests_total` | `class`: `200` (any 2xx), `304`, `rate_limited`, `error` |
| `harnx_github_pr_paused_buckets` | none |
| `harnx_github_pr_watches` | `state`: `active`, `idle` |
| `harnx_github_pr_polls_total` | `outcome`: `delivered`, `unchanged`, `not_due`, `fetch_failed`, `delivery_pending`, `conflict`, `ended`, `expired`, `session_gone`, `error` |

See [Prometheus metrics](metrics.md).

## Known limits

- Check runs come from GitHub's listing for the head commit, which is capped to the most
  recent check suites.
- A message already being delivered can still arrive just after `unwatch_pull_request`.
- If waking the session fails, the message stays in the session log and isn't retried.
