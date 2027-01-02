# GitHub pull request tools

[Documentation](README.md) · [Deploying tool servers](deployment/tools.md)

`harnx-github-pr-tools` lets a session read, watch and write to GitHub pull requests. The
read tools return a pull request's summary, changed files, diff, CI state, comments and
artifacts, and can download a file attached to an artifact. The write tools edit the title
or description, post a comment and publish an artifact. After the agent
registers a watch, the server polls GitHub and sends the session a new message when
someone comments or reviews, a check fails, the branch stops merging cleanly, or the pull
request is merged or closed. A watch can name a branch before its pull request exists; it
reports the pull request once someone opens it. The agent doesn't have to stay awake
waiting for feedback: an idle session is woken, a busy one gets the message as a steer.

It polls the GitHub REST API, and in cluster deployments can also listen for GitHub webhooks
so watched pull requests poll within about a minute instead of waiting for the next
15-minute poll (see [Webhooks (optional, cluster)](#webhooks-optional-cluster)). Local setups
stay polling-only.

## Tools

The Pantheon package registers the server as `github_pr`, so the tools are named
`github_pr_<tool>`.

| Tool | Arguments | What it does |
|------|-----------|--------------|
| `watch_pull_request` | `pr_url`, or `repo` (`OWNER/REPO`) with `number`, or `repo` with `branch` and optionally `head_owner` and `base` | Starts watching, or renews an existing watch. A pull request is read once as a baseline, and failures and conflicts that already exist come back in `current_summary`. A branch watch follows the branch's open pull request, or waits for one to be opened (see below). Returns `status` (`watching`, `waiting_for_pr` or `renewed`), `state` (`watching` or `waiting_for_pr`), `pull_request` (`OWNER/REPO#N`, null while waiting), `pr_url` (null while waiting), `expires_at`, `next_poll_at` and `current_summary`; a branch watch adds `branch`, `head_owner` and `base`. |
| `unwatch_pull_request` | `pr_url`, or `repo` with `number`, or `repo` with `branch` and optionally `head_owner` and `base`, or `all: true` | Stops watching one pull request or branch, or every watch of the calling session. Returns the `removed` watches (`OWNER/REPO#N`, or `OWNER/REPO@HEAD_OWNER:BRANCH` for a branch still waiting). A branch removes this session's watches of that branch and head owner, every base unless `base` is given, without asking GitHub. Only when none is stored does it look up the branch's open pull request on GitHub (which needs credentials) and remove the watch of that pull request. A pull request (`pr_url` or `number`) also removes a branch watch bound to it. |
| `list_pull_request_watches` | none | Lists the calling session's watches: `status` (`watching` or `waiting_for_pr`), `pull_request` and `pr_url` (null while waiting), `branch`, `head_owner` and `base` (null for a watch registered by pull request), `watching_since`, `expires_at`, `last_activity_at`, `next_poll_at`, `delivery_pending` and `last_error`. |
| `get_pull_request` | target, `max_output_bytes` | Title, body, state, draft, author, base and head refs with their SHAs and repositories, `mergeable` and `mergeable_state`, labels, size, timestamps and URL. A long body is cut (`body_truncated`). |
| `list_pull_request_files` | target, `max_output_bytes` | Changed files with `filename`, `status`, `additions`, `deletions`, `changes` and `previous_filename`, without patches. Reads up to 30 pages of 100 (GitHub lists at most 3000 files); `total_files` counts what was read. |
| `get_pull_request_diff` | target, `paths`, `max_output_bytes` | The unified diff (`diff`), with `source`, `total_bytes`, `files_included` and `truncated`. Without `paths` it asks GitHub's diff endpoint (`source: "diff_api"`, at most 8 MiB). With `paths` (up to 100, matched by current or previous name), when GitHub answers 406 for a diff too large for it, or when the diff is over 8 MiB, it's assembled from the files API's per-file patches (`source: "files_api"`); pure renames (no content change, so no patch) appear as Git-style `rename from`/`rename to` records and count in `files_included`, and paths with control characters, `"` or `\` are quoted the way Git quotes them; other files GitHub sent no patch for are listed in `files_without_patch` and `paths` that matched nothing in `paths_not_found`. |
| `get_pull_request_checks` | target, `ref`, `max_output_bytes` | For the head commit, or `ref` (a branch or tag is first resolved to one commit, so the status and check-run lists come from the same commit; a full 40- or 64-hex SHA is used as is): `sha` (the resolved commit), `combined_status` (`state` and each status's `context`, `state`, `description`, `target_url`), `check_runs` (latest per name: `name`, `status`, `conclusion`, `details_url`, `app`, times, `output_title` and an `output_summary` cut to about 2 KiB) and `counts` by conclusion (or status, for runs still going). Reads up to 10 pages of each list. |
| `list_pull_request_comments` | target, `since`, `max_output_bytes` | Conversation comments, submitted reviews and inline review comments in one list, oldest first: `kind` (`comment`, `review`, `review_comment`), `id`, `author`, `created_at`, `html_url` and `body`; reviews add `state`, inline comments add `path`, `line` and `in_reply_to_id`. `since` (RFC 3339) keeps items created at or after it. A list cut to fit has `next_since` to call again with; when every listed item shares the first omitted item's second, `next_since` moves to the following second and `same_second_skipped` counts the skipped items in that second. Reads up to 10 pages of each source. Not every cut has a continuation: a long body can be cut (`body_truncated: true`) with `omitted_items: 0` and no `next_since`, and then the only way to read the whole body is another call with a larger `max_output_bytes`. GitHub's reviews list takes no `since`, so a pull request with more than 1,000 submitted reviews comes back `complete: false` with `incomplete_reason: page_cap` and no `next_since`; calling again with `since` re-reads the same first ten review pages, so the reviews past them can't be reached through this tool. The same `page_cap` without `next_since` comes back when a source's capped 1,000-item read holds only comments created before `since` (older comments edited since then): that source can't move forward, the other sources' items are still listed, and its newer comments can't be reached through this tool. That holds even when the list is also cut to fit: any later `next_since` could skip one of that source's unread comments, so the rest of the list needs a larger `max_output_bytes`. |
| `list_pull_request_artifacts` | target, `commit_oid`, `max_output_bytes` | Artifacts (reports, test results, pages) attached to the pull request, without bodies: `number`, `name`, `type`, `commit_oid`, `creator`, `updated_by`, `created_at`, `updated_at`, `body_bytes` and `attachment_urls`. `commit_oid` is `current` (the newest version for the head commit, default), `all`, or a full commit SHA. Reads up to 20 pages; more gives `complete: false` with `page_cap`. |
| `get_pull_request_artifact` | target, `artifact_number`, `body_offset`, `expected_body_sha256`, `max_output_bytes` | One artifact's newest version with its `body` (Markdown). The fields of a list entry plus `body_sha256` and `body_offset`. A body cut to fit ends on a character boundary with `next_body_offset`; call again with that as `body_offset` and the first page's `body_sha256` as `expected_body_sha256`. If the body changed in between, the call fails with `artifact_changed`; start again from offset 0. |
| `update_pull_request` | target, `title`, `body` | Changes the title, the description, or both; only the fields passed are sent, and `body: ""` clears the description. At least one is required. Returns `number`, `title`, `html_url` and `updated_at`, never the body. |
| `comment_on_pull_request` | target, `body` | Checks `pulls/{n}` first so an issue number isn't commented on (`pr_not_accessible`), then posts a top-level conversation comment (GitHub's issue comments endpoint). Returns the comment's `id`, `html_url` and `created_at`. In the Pantheon package the attribution footer is added to `body` (see [Attribution](#attribution)). |
| `publish_pull_request_artifact` | target, `name`, `body`, `type`, `commit_oid` | Creates or updates the artifact called `name` (`PUT .../pulls/{n}/artifacts/{name}`). `type` is `generic` (Markdown, the default) or `embedded_html`, and an existing artifact keeps its type. `commit_oid` is the full commit SHA the version describes and is only sent when given. Publishing again under the same name adds a version and keeps the old ones. Returns `number`, `name`, `type`, `commit_oid`, `updated_at`, `created` (`true` for a new artifact, `false` for a new version) and `html_url` when the server knows the GitHub web origin. |
| `read_pull_request_artifact_attachment` | target, `artifact_number`, `url` | Downloads a file the artifact's body links to; `url` must be one of its `attachment_urls`. The file (at most 5 MiB) is stored as an attachment of the calling session. PNG, JPEG, GIF and WebP come back as an image the model sees, plus a JSON text part with `cid_url`, `mime_type` and `size`. MP4, QuickTime, WebM and SVG come back as that JSON only, with the `cid_url` to pass on; the model doesn't see them. Other types fail with `attachment_unsupported_type`. It takes no `max_output_bytes` (passing one fails with `invalid_request`), and its result isn't subject to the output budget described below. |

"Target" is `pr_url`, `repo` with `number`, or `repo` with `branch`. For these tools a
branch resolves to its single open pull request whose head is in `repo` itself; they don't
take `head_owner` or `base`. The read tools are read-only and act for the calling session
like the watch tools, so they also need a harnx session (`session_unattested` otherwise).
So do the write tools.

Every read result except `read_pull_request_artifact_attachment`'s fits `max_output_bytes`: the size of the result as compact JSON,
4096 to 524288 bytes, 131072 when omitted. Text is cut on character boundaries, keeping its
start and end around a `[... N bytes omitted ...]` marker; lists drop trailing items and
report the count in `omitted_items` (`omitted_check_runs`, `omitted_statuses` for checks).
A result that is missing anything has `complete: false` and an `incomplete_reason`:
`output_budget` (cut to fit), `page_cap` (a list had more pages than the tool reads),
`upstream_omitted` (GitHub left patches out) or `summary_cap` (a check run's
`output_summary` was cut to its 2 KiB cap, with `output_summary_truncated: true`; no
`max_output_bytes` recovers the capped text, so read the full summary at the run's
`details_url` when it has one, as it can be null).
When even the smallest form of a result (no list items, empty text) is over the budget,
the call fails with `output_budget_too_small`; ask again with a larger `max_output_bytes`.

Watches belong to the calling session. A session can watch several pull requests, and
several sessions can watch the same one; each gets its own messages. Register from the
session that should get the follow-ups: a message to a sub-agent that already returned
wakes that sub-agent, and nobody reads its reply.

### Watching a branch

`watch_pull_request` with `repo` and `branch` watches the pull request opened from that
branch, whether or not it exists yet, so an agent can register right after pushing.

- `head_owner` names the fork the branch lives in; it defaults to the owner of `repo`.
  `FORK:BRANCH` in `branch` does the same. Naming the fork both ways with different owners
  fails with `invalid_request`, and so does passing `head_owner` or `base` without
  `branch`.
- `base` limits the watch to pull requests into that branch.
- Registering first checks that the credentials can read `repo` (`pr_not_accessible`
  otherwise), then lists the open pull requests from the head. With one, the watch follows
  it from now on, like a watch registered by `pr_url`, and the result says `watching`. With
  none, the watch is stored waiting and the result says `waiting_for_pr`; closed pull
  requests from the branch are ignored. With several, registration fails with
  `several_open_prs` and stores nothing; pass `pr_url`, or `base` to pick one.
- Registering again renews the watch for three days and keeps its state: a waiting watch
  stays waiting, a bound one stays on its pull request (`pr_closed` if that has since been
  merged or closed).
- Registering a branch whose pull request this session already watches by `pr_url` or
  `number`, or the other way round, renews the existing watch instead of adding a second
  one. This holds for registrations one after the other, not for two running at once.
- Once a pull request has been merged or closed, its watch stops. Pushing the branch again
  for a new pull request needs a new registration.

Errors start with a stable code:

| Code | Meaning |
|------|---------|
| `session_unattested` | The call didn't come through a harnx worker with a trusted session identity (for example `--mcp-stdio` or `--mcp-http`). |
| `github_credentials_missing` | The server found no GitHub credentials. |
| `invalid_request` | The arguments don't name exactly one pull request or branch, `head_owner` or `base` came without `branch`, `head_owner` names another fork than `FORK:BRANCH`, or another argument is invalid (`max_output_bytes` out of range, a bad `since`, empty, blank or over-100 `paths`, an invalid Git `ref`, a blank `title`, an update with neither `title` nor `body`, a blank comment, a body over 65,536 characters, or invalid artifact paging, `commit_oid` or `url` arguments). |
| `output_budget_too_small` | The smallest form of a read result doesn't fit `max_output_bytes`. |
| `github_request_failed` | GitHub refused a read or write with another 4xx status (a 403 on a write usually means the credentials lack write permission). Nothing was changed. |
| `no_open_pr`, `several_open_prs` | A `branch` lookup found no open pull request, or more than one. Watching a branch doesn't fail with `no_open_pr`: it waits instead. Its `several_open_prs` message lists each pull request's number and URL. |
| `pr_closed` | The pull request is already merged or closed. |
| `pr_not_accessible` | The credentials can't read the pull request, or for a `branch` lookup or branch watch the repository (GitHub answered 401, 403 or 404, which includes a repository that doesn't exist). The read and non-artifact write tools answer this for a missing pull request too, and `comment_on_pull_request` answers it for an issue number without posting. |
| `rate_limited` | GitHub requests are paused until the time given, including during a `branch` lookup. Try again after it. When GitHub sent `Retry-After`, the message says so. |
| `github_unavailable` | GitHub failed or answered unexpectedly (including a redirect), or a `branch` lookup failed. For a write the change may or may not have been made; check before retrying. |
| `session_not_leased`, `session_not_found` | No worker holds the calling session, or it has no session record. |
| `session_cluster_unset` | The session runs on a cluster worker and the server has no `--session-cluster`. |
| `artifacts_unavailable` | GitHub answered 404 for the pull request's artifacts: the preview isn't enabled for the repository, or the credentials can't see it. |
| `artifact_not_found` | No artifact has that `artifact_number`. |
| `artifact_conflict` | GitHub answered 409 to a publish: usually an artifact with that name exists with another `type`. |
| `invalid_artifact_input` | The artifact `name`, `body` or `commit_oid` breaks the rules above, or GitHub answered 422 to the publish. Nothing was sent, or nothing was changed. |
| `artifact_too_large` | The artifact body is over 262,144 bytes JSON-encoded. Nothing was sent. |
| `artifact_changed` | The artifact body's SHA-256 no longer matches `expected_body_sha256`. |
| `attachments_unavailable` | The server has no GitHub web origin to download attachments from (see `--github-web-url`). |
| `attachment_not_in_artifact` | `url` isn't one of the artifact's `attachment_urls`: exact `https://<web origin>/user-attachments/assets/<id>` links in its body. Nothing is downloaded. |
| `attachment_unavailable` | The download failed: GitHub answered an error status, redirected somewhere not allowed, redirected more than 5 times, or the connection failed. |
| `attachment_too_large` | The file is over 5 MiB. |
| `attachment_unsupported_type` | The file isn't an image or video type the tool returns. |
| `attachment_store_unavailable` | The session attachment store couldn't be reached or written. |
| `not_watching` | `unwatch_pull_request` named a pull request or branch this session doesn't watch. |
| `conflict`, `unavailable` | The watch store changed under the call or couldn't be reached. Retry. |

### Write tools

Every argument is checked before anything is sent, so a rejected call changes nothing:

- `title` can't be blank. `body` (description or comment) is at most 65,536 characters;
  a comment body can't be blank.
- An artifact `name` is 1 to 231 characters: letters, digits, combining marks, spaces, `.`,
  `-` and `_`. It starts with a letter or digit, ends with a letter, digit or combining
  mark, and isn't all digits (GitHub would read that as an artifact number).
- An artifact `body` isn't blank, has no NUL character, and is at most 262,144 bytes once
  JSON-encoded. Quotes, backslashes and control characters take two or more bytes each,
  so a body of 200,000 `"` characters is over the limit (`artifact_too_large`).
- `commit_oid` is a 40- or 64-character lowercase hex SHA.

Write results are small summaries; they never echo the body, so a large write can't fail
on its reply. Writes aren't retried. When the outcome is unclear (`github_unavailable`:
a timeout, a 5xx, a redirect or a reply that couldn't be read) the change may have
happened: check with `list_pull_request_comments`, `get_pull_request` or
`list_pull_request_artifacts` before trying again, or a comment may be posted twice.

Artifact names are per publisher. A GitHub App and a `GITHUB_TOKEN` each publish as one
identity, so every agent using this server's credentials that publishes `review` updates
the same artifact. Pick names that say who or what wrote them when that matters.

### Attribution

The Pantheon package's `github_pr.yaml` declares a `github-pr-attribution` middleware
entry that runs the same `middleware/github-attribution.py` as the `bash_gh_*` comment
tools (see [GitHub attribution](middleware/github-attribution.md)). It matches
`github_pr_comment_on_pull_request` only, so comments get the footer and pull request
descriptions (`update_pull_request`) and artifacts don't. A comment whose footed body
would exceed 65,536 characters is posted without the footer. Agents can opt out with
`- name: github-pr-attribution` and `enabled: false` in their front matter `middleware:`.

### Which Pantheon agents get them

The server registers every tool; each agent's `use_tools` decides what it can call. The
local Pantheon specs grant:

| Agent | Tools |
|-------|-------|
| Aristarchus, Sisyphus, Pytheas | the eight read tools (`get_pull_request` through `read_pull_request_artifact_attachment`); Sisyphus keeps the watch tools |
| Atlas | the eight read tools, `comment_on_pull_request`, `update_pull_request` and the watch tools |

Muses, Judges, Argus, Momus and the implementers get none. No local agent gets
`publish_pull_request_artifact`. Aristarchus posts a review on a pull request only when the
request explicitly asks it to and its spec grants `publish_pull_request_artifact` or
`comment_on_pull_request`; a cloud spec that should post reviews adds those grants by hand.
With the artifact tool it publishes its full report as the artifact `Aristarchus review`
for the reviewed head commit and links it from a short comment.

The read tools supplement Aristarchus's Git-based context assembly; they don't replace it.
It still takes the merge-base SHA and the diff from a checkout, so a cloud reviewer spec
needs the same Git or sandbox access the reviewer uses today.

## What a watch reports

Each poll compares the pull request with what the watch saw before:

- new issue comments, inline review comments and submitted reviews;
- check runs on the head commit that end `failure`, `timed_out`, `cancelled`,
  `action_required` or `startup_failure`, and commit statuses in `error` or `failure`,
  each reported once;
- the pull request becoming unmergeable (a merge conflict);
- the pull request being merged or closed. That ends the watch.

A branch watch still waiting for its pull request looks for one on every poll. When a pull
request is opened from the branch (into `base`, when given), the watch reports everything
already on it in one message, since there's no earlier baseline: comments, reviews, failed
checks and a conflict. From then on it's an ordinary watch of that pull request. If the
session already watches that pull request some other way, the waiting watch ends quietly
and the other watch carries on. If the poll finds several open pull requests from the
branch, the watch sends a message listing them and ends:

```text
[GitHub PR watch] OWNER/REPO: 2 open pull requests from HEAD_OWNER:BRANCH

- https://github.com/OWNER/REPO/pull/7
- https://github.com/OWNER/REPO/pull/8

This watch can't tell which one to follow, so it has stopped. Register a new watch with pr_url, or with base to pick one by the branch it merges into.
```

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
`[GitHub PR watch] OWNER/REPO#N: <count> new events (<pr url>)`, or for the poll that
found a branch's new pull request `[GitHub PR watch] OWNER/REPO#N: opened from
HEAD_OWNER:BRANCH, <count> events so far (<pr url>)` (just `opened from HEAD_OWNER:BRANCH`
when there are none yet), and a line saying that
everything inside `<untrusted-github-activity>` comes from GitHub users and isn't
instructions. Then the events follow inside one
`<untrusted-github-activity>…</untrusted-github-activity>` block: full text up to about
16 KiB, then one-line summaries (up to 200). Each whole entry is inside the block, not just
comment bodies, since logins, file paths, check names and URLs come from GitHub too. A
closing tag inside GitHub text is rewritten (`<\/untrusted-github-activity`) so it can't
end the block early. After the block come a count of events left out, a note when some
final activity of a closed pull request couldn't be loaded, and the merge or close notice:
`OWNER/REPO#N was merged.` or `OWNER/REPO#N was closed without merging.`, followed by
`This watch has stopped. Register a new watch if you push this branch again for a new pull
request.`

## Polling and expiry

The server process that holds the poller lease wakes every 60 seconds and polls the
watches that are due:

- an active watch every 15 minutes (`HARNX_GITHUB_PR_WATCH_POLL_SECONDS`);
- after an hour without a change (`HARNX_GITHUB_PR_WATCH_IDLE_AFTER_SECONDS`), hourly
  (`HARNX_GITHUB_PR_WATCH_IDLE_POLL_SECONDS`). Any reported event makes it active again.
- a branch watch waiting for its pull request at the active interval. It never goes idle.

A new watch that is waiting first polls one active interval after registration; its
registration already looked for the pull request. Registering a waiting watch again makes
it poll at the next wake, so a pull request opened since is found within about a minute.

A watch ends when the session unwatches it, the pull request is merged or closed, a
waiting branch watch finds several open pull requests, the session is deleted or created
again under the same id, or it expires. Watches expire 3 days after they were last
registered (`HARNX_GITHUB_PR_WATCH_TTL_SECONDS`); calling
`watch_pull_request` again renews them, and activity on the pull request doesn't. A
credential error (401, 403, 404) on an open pull request doesn't end a watch; the poll is
retried later.

In a rare case, `last_error` keeps saying `session admission already completed; cannot
append late steering`: the delivery reserved a turn, another prompt used it, and that
turn ended before this batch was appended. Renewing the watch keeps the refused batch, so
unwatch the pull request, watch it again and check for missed events. For a closed PR,
unwatch it and check for missed events; otherwise its watch keeps retrying until expiry.
If `pull_request: null`, its branch had several open: unwatch the branch, then watch the
one you want by `pr_url` or the branch with `base`. For fork branches, pass `head_owner`
(or prefix the branch with `FORK:`) when watching or unwatching.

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

## Webhooks (optional, cluster)

In cluster deployments, `harnx-github-pr-tools` can serve an optional HTTP receiver on
`POST /github/webhook` (`--webhook-addr <HOST:PORT>` or `HARNX_GITHUB_PR_WEBHOOK_ADDR`,
such as `0.0.0.0:8090`). Every replica runs the listener whether or not it holds the poller
lease, and writes go to the shared `harnx_pr_watches` KV bucket.

Webhooks are a best-effort speed-up, not a separate delivery path:

- When a signed delivery identifies a watched pull request (or a waiting branch watch whose
  head owner and branch match, and whose base matches when the watch sets one), the
  receiver only pulls that watch's `next_poll_at` forward to `now + settle`
  (`HARNX_GITHUB_PR_WEBHOOK_SETTLE_SECONDS`, default `15`, minimum `0`) and changes nothing
  else in the record.
- A watch whose last poll failed (`last_error` in `list_pull_request_watches`) isn't
  pulled forward: it keeps the poller's retry time, which for a rate limit or pause is
  when GitHub said requests may resume. The next successful poll clears the error and
  deliveries mark the watch again.
- The leader still wakes every 60 seconds, fetches from the GitHub REST API, diffs, and
  delivers one message batch per poll. Payload content is never rendered or trusted.
- Normal-case latency is best-effort: the settle delay plus up to 60 seconds (about 75
  seconds by default).
- Bursts coalesce: deliveries arriving while `next_poll_at` is already due within
  `now + settle` skip without writing, so events in that window land in one poll and one
  batch. Events arriving after the fetch trigger another poll.

Polling stays as the backstop and covers everything webhooks don't:

- **Base-branch conflicts:** advancing the base branch can introduce a merge conflict
  without sending a pull request webhook for the watched PR.
- **`status` events:** commit status webhooks carry a commit SHA rather than a pull request
  number, so the receiver ignores them (`200`).
- **Fork check runs:** `check_run` and `check_suite` events for fork pull requests often
  arrive with an empty `pull_requests` list.
- **Dropped deliveries:** transient network or ingress failures, a replica shutting down
  mid-request, or exhausted write retries.
- **Events racing an in-flight fetch:** if a delivery arrives while the leader is already
  polling a past-due watch, the receiver skips it rather than pushing `next_poll_at` later;
  the change appears on the next regular poll (up to 15 minutes, or 1 hour when idle)
  unless another webhook arrives first.

To configure GitHub:

- **Payload URL:** `https://<host>/github/webhook` (the receiver accepts payloads up to
  5 MiB and returns `413` above that; other paths return `404` and other methods `405`).
- **Content type:** `application/json` (only JSON bodies are supported).
- **Secret:** set the same value as `HARNX_GITHUB_PR_WEBHOOK_SECRET`. Every delivery is
  authenticated with `X-Hub-Signature-256` (HMAC-SHA256 over the raw body, compared in
  constant time) before the watch store is read; missing or invalid signatures get `401`.
- **Events:** subscribe to **Pull requests** (`pull_request`), **Pull request reviews**
  (`pull_request_review`), **Pull request review comments**
  (`pull_request_review_comment`), **Pull request review threads**
  (`pull_request_review_thread`), **Issue comments** (`issue_comment`; plain issues are
  ignored), **Check runs** (`check_run`), and **Check suites** (`check_suite`). Check
  events can be frequent and each matching one schedules a poll; see the GitHub API load
  note in [the deployment guide](deployment/tools.md#github-pr-tools-harnx-github-pr-tools)
  before subscribing on busy repositories.

Repository webhooks, organization webhooks, and GitHub App webhooks all work: the receiver
matches `repository.owner.login` and `repository.name` against stored watches.

Enabling `--webhook-addr` requires a full `HOST:PORT` (not the `:PORT` shorthand used by
`--healthz-addr` and `--metrics-addr`), a non-empty `HARNX_GITHUB_PR_WEBHOOK_SECRET` (read
only from the environment), and configured GitHub credentials so a poller exists to act on
marks; otherwise startup fails. In `--mcp-stdio`, `--mcp-http`, and `--list-tools` modes
the webhook listener isn't started.

Local Pantheon setups (`packages/pantheon/tool_servers/github_pr.yaml`) stay polling-only.
Harnx has no built-in relay client; if you want webhooks locally, run a forwarder yourself
(such as `gh webhook forward` or a tunnel) targeting a listener started with
`--webhook-addr`.

## Credentials

The server picks credentials once at startup, in this order:

1. A GitHub App: `GITHUB_APP_ID` and `GITHUB_APP_PRIVATE_KEY` (path to the PEM file),
   with optional `GITHUB_APP_INSTALLATION_ID`. Without the installation id, the server
   looks up the installation for each repository.
2. `GH_TOKEN`, then `GITHUB_TOKEN`.
3. The output of `gh auth token`.

Artifacts are read with the same credentials. Attachment downloads send the token as a
bearer only to the web origin itself; redirects to `*.githubusercontent.com` (where GitHub
serves the file) get no `Authorization` header. Only HTTPS redirects to the web origin or
`*.githubusercontent.com` are followed, at most 5.

With none of these the server still starts, and its tools return
`github_credentials_missing`.

The credentials are shared. A session attestation proves which session is calling, not
that it may touch a given repository: any attested session that can call these tools can
read, watch, edit, comment on and publish artifacts to any pull request the server's
credentials reach, as the server's identity. Scope the token or App installation to the
repositories agents should work on, and grant the `github_pr` tools only to agents that
should write. The write tools need pull requests and issues write permission (see
[Deploying tool servers](deployment/tools.md#github-pr-tools-harnx-github-pr-tools)).

## Rate limits

Polling uses conditional GETs (`If-None-Match`). A poll of a pull request where nothing
changed is six `304 Not Modified` responses; a branch watch still waiting for its pull
request sends one, for the branch's open pull requests. `304`s don't count against
GitHub's primary rate limit but do count against the secondary limits. Requests are sent
one at a time, and within one wake responses are shared between watches of the same pull
request. That sharing holds at most 64 MiB per wake, counting each response's allocated
size plus per-entry overhead. The first response that doesn't fit turns sharing off for
the rest of the wake and drops what it held, so no watch mixes pages from different
moments; later watches send their own (usually `304`) requests.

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
| `--github-web-url <URL>` | `HARNX_GITHUB_WEB_URL` | GitHub web origin that artifact attachments live on, HTTPS with no path, for example `https://ghe.example`. Defaults to `https://github.com` when the API base is the default; with any other API base (a proxy or GitHub Enterprise Server) it has no default, and `read_pull_request_artifact_attachment` answers `attachments_unavailable` until it's set. |
| `--webhook-addr <HOST:PORT>` | `HARNX_GITHUB_PR_WEBHOOK_ADDR` | Address (`HOST:PORT`, such as `0.0.0.0:8090`; `:PORT` is not accepted) for the optional GitHub webhook receiver (`POST /github/webhook`). Default off. Requires `HARNX_GITHUB_PR_WEBHOOK_SECRET` and GitHub credentials. |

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

Run one Deployment shared by the scope, and optionally expose `/github/webhook` over HTTPS
so GitHub deliveries wake watched pull requests within about a minute; see
[Deploying tool servers](deployment/tools.md#github-pr-tools-harnx-github-pr-tools).

## Metrics

| Metric | Labels |
|--------|--------|
| `harnx_github_pr_requests_total` | `class`: `200` (any 2xx), `304`, `rate_limited`, `error` |
| `harnx_github_pr_paused_buckets` | none |
| `harnx_github_pr_watches` | `state`: `active`, `idle` |
| `harnx_github_pr_polls_total` | `outcome`: `delivered`, `unchanged`, `not_due`, `fetch_failed`, `delivery_pending`, `conflict`, `superseded`, `ended`, `expired`, `session_gone`, `error` |

See [Prometheus metrics](metrics.md).

## Known limits

- Check runs come from GitHub's listing for the head commit, which is capped to the most
  recent check suites.
- A waiting branch watch only sees pull requests open when it polls. One opened and closed
  between two polls (up to 15 minutes apart) is never reported, and the watch keeps
  waiting.
- Duplicate prevention between a branch watch and a watch of its pull request is best
  effort: two registrations of the same session running at the same moment can still
  create two watches, and each sends its own messages.
- A message already being delivered can still arrive just after `unwatch_pull_request`.
- If waking the session fails, the message stays in the session log and isn't retried.
- Writes go to GitHub as the server's credentials, not the user behind the session.
- Pull request artifacts are a GitHub public preview (API version `2026-03-10`, sent as
  `X-GitHub-Api-Version` on artifact requests only). The API and its fields may change.
- Downloading attachments from private repositories with an App installation token or a
  personal token hasn't been verified against GitHub. If GitHub wants a browser session
  for them, the call fails with `attachment_unavailable`.
- An artifact is read once per `read_pull_request_artifact_attachment` call to check the URL,
  so a URL the tool refuses still costs one API request (but no download).
