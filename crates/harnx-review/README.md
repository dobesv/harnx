# harnx-review

Harnx tool server for GitHub diff review and plan review. It registers the `reviews` toolset on
the shared harnx NATS account and serves the review web UI. It resolves GitHub refs into pinned
git objects, serves bounded file/diff responses from per-replica bare caches, and optionally
reads explicitly configured local checkouts without changing their index.

Browser OAuth, shared NATS annotations/readiness, viewed state and authenticated live
invalidations are available with `--auth-config`. Agents read submitted feedback and
reply through the `reviews` tools, not over HTTP. See [Deploying harnx-review](../../docs/deployment/review.md) for the
deployment guide on shared NATS (permissions, worker setup, two replicas, Kubernetes), built
`review-web` UI packaging, private ingress/mTLS setup, and isolated local startup verification. Without `--auth-config` the binary runs in
[local mode](#local-mode): it listens on loopback only and every request that passes the
local Host/Origin/CSRF guard acts as the owner of the configured GitHub token, so the
trust boundary is the local machine. There is no anonymous-content switch in either mode.
Health, metrics, runtime configuration and static assets contain no repository data and
work without application login. A hosted listener must still sit behind the deployment's
private ingress boundary; never expose it around that boundary.

Agents use the `reviews` toolset (`reviews_link`, `reviews_link_plan`, `reviews_reply`,
`reviews_resolve`, `reviews_feedback`); a
submitted review arrives in the linked harnx session as a new message. See
[Agent tools](../../docs/deployment/review.md#agent-tools-reviews-toolset). Agents in other MCP
clients can use the same tools without harnx or NATS; see
[Use from an MCP client](#use-from-an-mcp-client-no-harnx).

## Run the foundation

Requires Git on `PATH`, direct HTTPS access to github.com and api.github.com, a
reachable NATS server (configured through the `HARNX_NATS_*` environment), and a
writable cache directory on a local filesystem. Local mode can run without NATS; see
[File store](#file-store). No harnx session, worker or runtime is involved. Backend secrets are file paths, never command-line tokens. Hosted mode needs an
OAuth auth config (see [Deploying harnx-review](../../docs/deployment/review.md)); for a
single-user run without one, use [local mode](#local-mode).

```sh
cargo build --locked -p harnx-review
export HARNX_NATS_URL=nats://127.0.0.1:4222
./target/debug/harnx-review \
  --auth-config /run/secrets/harnx-review/auth.json \
  --addr 127.0.0.1:8086 \
  --public-base http://127.0.0.1:8086/review/ \
  --cache-root /tmp/harnx-review-cache \
  --github-token-file /run/secrets/harnx-review/github-token
curl --fail http://127.0.0.1:8086/review/healthz
```

For a GitHub App, replace `--github-token-file` with:

```sh
--github-app-id 123 \
--github-private-key-file /run/secrets/harnx-review/app-key.pem
```

`--github-installation-id` is optional. Without it, the App can be installed on several
accounts and the service finds each repository's installation with the App JWT:
`GET /repos/{owner}/{repo}/installation` when a request names the repository, and
`GET /repositories/{id}/installation` otherwise (requests that carry only the numeric id,
and work on an already-authorized repository whose binding has expired or was dropped).
A lookup result is only a candidate. Repository authorization binds the id and canonical
name after that installation's token has read the repository and the returned id was
checked. Work on a repository already authorized by id and name binds only the id, from
`/repositories/{id}/installation`, once any read with the looked-up token succeeds; that
binding chooses a token and never grants access by itself. Bindings are kept for 30 minutes and misses are never
cached. A repository-scoped `404` under a cached binding, or a token mint that returns `404`
or `403` for a cached installation (uninstalled, reinstalled or suspended), drops the
binding and looks the installation up again once. With `--github-installation-id 456`
every repository uses that one installation and no lookups are made.

Automatic mode serves every account that installs the App: whoever installs it decides
which repositories this deployment can read with backend credentials (browser users still
need their own access). Keep the App private to your organization, or pin
`--github-installation-id`.

Installation tokens are minted with an RS256 JWT, cached per installation, refreshed
5 minutes before expiry (one mint at a time per installation), and evicted and retried
once after a `401`. If GitHub rejects the backend credential again, the request fails with
`401 authentication_required`, not `403 repository_access_denied`: a rejected credential
doesn't show that anyone lost access, so the browser session stays active and the UI keeps
unsaved drafts. PAT files are reread so
operators can rotate them without restarting. Backend authorization requires repository
metadata and **Contents read** (probed using the requested commit, or a published default
ref for retained/unpublished targets). The service resolves the REST commit's opaque
`node_id` through GitHub GraphQL under the same credential. Its `oid` and repository
`fullDatabaseId` must match the REST SHA and authorized repository id. A missing ref
may fall back to the default for permission checks; a failed identity proof cannot.
Allow both REST and `https://api.github.com/graphql`. PR lookup also needs Pull requests read; failure
is reported separately in `pr.unavailable` without changing comparison bytes. Backend
credentials do not prove any browser user's repository access.

`--public-base` accepts HTTPS or loopback HTTP, including a subpath. Proxy must preserve
that prefix. `--web-assets <directory>` serves static assets and injects a runtime `<base>`
into `index.html`; build assets with relative URLs. `GET api/config` supplies absolute
`public_base` and `api_base`. A single assets build can be served under different prefixes.

Run `harnx-review --help` for flags. Environment options:
`HARNX_REVIEW_ADDR`, `HARNX_REVIEW_PUBLIC_BASE`, `HARNX_REVIEW_CACHE_ROOT`,
`HARNX_REVIEW_WEB_ASSETS`, `HARNX_REVIEW_GITHUB_TOKEN_FILE`,
`HARNX_REVIEW_GITHUB_APP_ID`, `HARNX_REVIEW_GITHUB_INSTALLATION_ID`,
`HARNX_REVIEW_GITHUB_PRIVATE_KEY_FILE`, `HARNX_REVIEW_AUTH_CONFIG`,
`HARNX_REVIEW_ATTACHMENT_BASE`, `HARNX_REVIEW_ATTACHMENT_ADDR` and
`HARNX_REVIEW_SESSION_CLUSTER` (see [Agent tools](#agent-tools)).

Without `--github-token-file`, [local mode](#local-mode) reads the token from
`harnx-review/github-token` in the user config directory: `$XDG_CONFIG_HOME` or `~/.config` on
Linux, `~/Library/Application Support` on macOS. Hosted mode has no default: it doesn't start
without a token file or GitHub App credentials.

`--auth-config` (`HARNX_REVIEW_AUTH_CONFIG`) picks the mode: with it harnx-review runs the
hosted OAuth service on `--addr` (default `127.0.0.1:8086`), without it [local
mode](#local-mode). `--addr` requires `--auth-config`, so `harnx-review --addr 0.0.0.0:8086`
alone fails at argument parsing.

Plan attachments are served by a second listener on their own origin, never by the review
listener. In OAuth mode set `--attachment-base` (`HARNX_REVIEW_ATTACHMENT_BASE`) to a URL on
a host other than `--public-base`'s; the listener binds `--attachment-addr`
(`HARNX_REVIEW_ATTACHMENT_ADDR`, default `127.0.0.1:8087`) and answers `healthz` under the
base path. Without `--attachment-base` plans list attachments but don't serve them. Local mode
binds the attachment listener on a second random loopback port and rejects both flags. See
[Plan review](../../docs/deployment/review.md#plan-review) for ingress and log advice.

## Local mode

Without `--auth-config`, harnx-review runs one user's review service on a random
loopback port, for example as a harnx tool server, with no OAuth app, auth JSON or
keyring. The browser acts as the owner of the PAT in the token file
(`HARNX_REVIEW_GITHUB_TOKEN_FILE`, default `~/.config/harnx-review/github-token` on Linux),
and by default reviews live in shared NATS, so several local instances (and a hosted
deployment on the same NATS) see the same annotations. To run without NATS, use the
[file store](#file-store).

```sh
export HARNX_NATS_URL=nats://127.0.0.1:4222   # plus HARNX_NATS_TOKEN / HARNX_NATS_TLS_* as needed
export HARNX_REVIEW_GITHUB_TOKEN_FILE=$HOME/.config/harnx-review/github-token   # the default on Linux
harnx-review
# harnx-review local mode listening on http://127.0.0.1:43117/
```

- With the default store, the NATS connection comes from the `HARNX_NATS_*` environment, the
  same variables harnx tool servers receive. Hosted mode reads the same variables.
- It listens on `127.0.0.1` with a port the OS picks. The public base is always
  `http://<bound addr>/`. Review and comment URLs in browser review responses and
  `/api/compare` are rewritten to that base, so links saved by another instance (or a
  hosted deployment under a path prefix) open on this one. Hosted browser responses do
  the same with their configured public base.
- The token file is read once at startup. Replacing the token needs a restart. A missing
  or unreadable file doesn't stop startup: HTTP comes up and session/review routes answer
  `503 github_token_unavailable` naming the variable and the default path.
- Startup resolves the token owner in the background (bounded at 10 seconds). Until then
  session and review routes answer `503 initializing`; the web app retries with backoff. A
  rejected or stalled probe turns into `503 github_identity_failed` until restart; the
  cause is printed to stderr.
- Without `--cache-root`, every process on the host shares one cache root,
  `<user cache dir>/harnx-review/` (`<temp dir>/harnx-review-<uid>` stands in for the user
  cache dir when the OS reports none). Hosted mode uses the same default. A repository is
  cloned once and later processes, including ones started after a restart, reuse the clone;
  warm fetches update it in place while other processes keep reading. Processes given the
  same `--cache-root` share it too, hosted or local.
- The shared root assumes a local filesystem: processes coordinate with `flock` locks under
  `.locks/` in the root. If your home directory is on NFS or another network filesystem,
  point `--cache-root` at a host-local directory.
- The temp-dir fallback (`<temp dir>/harnx-review-<uid>`) has a predictable name in a
  shared directory, so on Unix startup creates it `0700` and refuses to use it unless it's a
  real directory (not a symlink) owned by the current user and not group- or
  world-writable; pass `--cache-root` if that check fails. Nothing checks the mode, owner
  or symlinks of a chosen `--cache-root`, the user cache dir, or their ancestors: a
  group-writable `~/.cache` (umask 002) or a symlinked path works, and missing
  directories along it are created `0700` on Unix. Its
  `.locks/` and `.failures/` directories are created by the service and rejected if they're
  symlinks. Keeping the default, fallback, or chosen path and its ancestors private is your
  responsibility; on a multi-user host, put `--cache-root` under a
  directory only you can access instead of relying on defaults or a shared temp directory.
  See [cache filesystem permissions](../../docs/deployment/review.md#cache-filesystem-permissions).
- Upgrading from a version that used per-process `harnx-review/instances/` directories:
  the new version ignores that tree. Stop the old local processes, then delete it with
  `rm -rf ~/.cache/harnx-review/instances` (or the same path under your
  `--cache-root`).
- `--addr` (or `HARNX_REVIEW_ADDR`) fails at argument parsing; `--public-base`,
  `--attachment-base` and GitHub App credentials are rejected at startup. OAuth (`/auth/*`) routes aren't mounted.
- Every request must carry `Host: <bound addr>`. Writes also need
  `Origin: http://<bound addr>` and the `x-csrf-token` from `GET api/auth/session`, and
  API reads marked cross-site by `Sec-Fetch-Site` are refused. This protects the port
  from other local web pages.
- It's single-user. Anything that reaches the port acts as the PAT owner: other local
  processes and users, containers sharing the network namespace, and SSH or IDE port
  forwards. Don't run it on shared hosts and don't forward the port.

### File store

`--store files` (`HARNX_REVIEW_STORE=files`) keeps reviews, viewed state and plan
registrations in a local directory instead of NATS. The default is `--store nats`.

```sh
export HARNX_REVIEW_GITHUB_TOKEN_FILE=$HOME/.config/harnx-review/github-token   # the default on Linux
harnx-review --store files
```

- It needs no NATS server.
- It is for a single user in local mode. It has no OAuth: startup refuses `--auth-config`,
  and also refuses `--session-cluster`.
- It serves the review tools only with `--mcp-stdio`, to one MCP client. See
  [Use from an MCP client](#use-from-an-mcp-client-no-harnx).
- `--store-dir` (`HARNX_REVIEW_STORE_DIR`) chooses the directory. The default is
  `harnx-review/store` under the local user data directory (on Linux,
  `~/.local/share/harnx-review/store`). If the OS reports no such directory, you must
  pass `--store-dir`. The flag needs `--store files`.
- Several local instances may share one directory and see the same reviews. Give them the
  same `--review-retention-seconds`, and keep the directory on a local filesystem.
- A plan here is a list of local files that `reviews_link_plan` registered. You can't open a file
  by putting its path in a URL, and only files in the allowed directories are served: the working
  directory and every `--plan-dir`. See
  [Plans in local files](#plans-in-local-files).
- Let the agent read the store directory (`wait` needs that) but not write it. An agent that can
  write the store can change what reviews and links say.
- On ledger reviews, the review tools and `wait` never return text that a reviewer hasn't submitted.
  Old-format reviews show human replies as soon as they're saved. That doesn't cover an agent that
  goes around the tools: the store files hold drafts too, and so do the review page and its API,
  which an agent running as you can open.
- The store holds plan review links and their access tokens. Anything that can read it can open
  those reviews through a running server.

### Use from an MCP client (no harnx)

`--mcp-stdio` serves the review tools over MCP on stdin and stdout, so an agent in a client such
as Claude Code or Codex can link reviews and answer feedback without harnx or NATS. It needs
`--store files`. Put a GitHub token in the [default token file](#run-the-foundation), or set
`HARNX_REVIEW_GITHUB_TOKEN_FILE` to the path of another one, and configure the client to start this
command:

```sh
harnx-review --mcp-stdio --store files
```

The command starts the local mode review service and page as well as the tools. Only MCP messages
go to stdout; the page's address and all logs go to stderr.

For Claude Code and Codex, this repository has a plugin that configures the server and adds a
`review` skill and a `setup` skill. In Claude Code, run:

```text
/plugin marketplace add dobesv/harnx
/plugin install harnx-review@harnx
```

For Codex, run:

```sh
codex plugin marketplace add dobesv/harnx
codex plugin add harnx-review@harnx
```

Then start a new session and ask the agent to set up harnx-review, which installs the program. See
the [plugin README](../../plugins/harnx-review/README.md) for what setup does and how to change the
defaults.

The tools are `reviews_link`, `reviews_link_plan`, `reviews_feedback`, `reviews_reply` and
`reviews_resolve`. A review goes like this:

1. The agent pushes a branch and calls `reviews_link`, or calls `reviews_link_plan` for a
   [plan in local files](#plans-in-local-files).
2. It gives the user the returned `url` and runs the returned `wait_command` in the background.
3. The user comments on the page and submits. The command prints the feedback and exits.
4. The agent answers each comment with `reviews_reply` and `reviews_resolve`.
5. To wait for the next submit, it runs the command that `wait` printed after the feedback.

Both link tools return three fields for waiting: `cursor`, which marks what had been submitted
when the link was made; `wait_command`, a POSIX shell command line; and `wait_args`, the same
arguments as an array, starting with the program.

#### Sessions and restarts

The process exits when stdin closes, and on SIGTERM or Ctrl-C. A tool call or page request that is
still running then has at most about 3 seconds to finish. The review page stops with it, so it's
gone when the agent session ends. A new process listens on a new port, so old review URLs don't
open. Call `reviews_link` or `reviews_link_plan` again for a fresh URL. Comments and session links
stay in the store until they expire. A client that closes the pipe replies are written to has
left, which ends the process normally too. The process exits with an error when a reply can't be
written for another reason, when stdin can't be read, or when the client leaves replies unread
while it sends about 8 MiB of further requests.

`reviews_feedback`, `reviews_reply` and `reviews_resolve` only work on reviews the session has
linked. The same client started in the same directory is the same session, so it keeps its links
after a restart. The session is identified by the MCP client's name and the server's working
directory. The first tool call fixes the name; a client that gives none is called `mcp`.

#### The wait command

`harnx-review wait` polls the store directory once a second. It returns when both of these hold:

- the review's cursor differs from `--since`, or there is no `--since`;
- at least one reviewer currently has a submitted selection.

The cursor changes with every recorded submit and when the review is reopened as a new generation.
Submitting again while the same selection is still submitted records nothing, so the wait goes on.
Submitting the same comments after the earlier submit was withdrawn does record one. An approval with no comments counts as a submitted
selection. A reviewer who adds a comment, or edits or deletes a submitted one, withdraws their
submit. That alone doesn't end the wait, and neither does a reply or a resolve. With more than one
reviewer, a submit that is withdrawn before the wait sees it can make the wait return the other
reviewers' feedback again.

Without `--since`, feedback that is already submitted is returned at once. The link tools leave
`--since` out of `wait_command` when the review already has submitted feedback, so the session
gets that feedback straight away.

The wait is for the review, whichever session linked it. If `reviews_feedback`, `reviews_reply` or
`reviews_resolve` then answers that the session isn't linked, because its link expired or another
session reopened the review, call `reviews_link` or `reviews_link_plan` again.

| Flag | Default | Purpose |
| --- | --- | --- |
| `--store-dir` | Required | The server's store directory. |
| `--url-base` | Required | Base of the review URLs in the printed feedback: HTTPS, or HTTP on a loopback host. |
| `--repo-id` and `--head-sha` | None | The review of a pushed commit. Give both, or `--plan-url`. |
| `--plan-url` | None | The review of a plan. |
| `--since` | None | The cursor from a link tool or from the last `wait`. |
| `--timeout-seconds` | `21600` (6 hours) | How long to wait before giving up. |
| `--retention-seconds` | `2592000` (30 days) | The server's `--review-retention-seconds`. |
| `--max-file-bytes` | `1048576` (1 MiB) | The server's `--max-file-bytes`. |

`wait_command` already carries the right values, and includes the last two flags when the server
doesn't use the defaults. It never includes `--timeout-seconds`; add it for a different timeout.

| Exit code | Meaning |
| --- | --- |
| 0 | Feedback was printed, followed by its cursor and the command that waits for the next submit. |
| 1 | An error, such as a store directory that can't be read. |
| 2 | Wrong usage. |
| 3 | Timed out with no new feedback. Run the same command again to keep waiting. |

Feedback on a commit that is over 64 KiB is replaced by the `reviews_feedback` arguments that
read it, and long plan feedback is cut short with the same pointer.

`wait` writes nothing and opens no network connection, so it can run in a sandbox. The sandbox
must let it read the store directory (`--store-dir`). For a plan review, let it read the plan
files too; otherwise it can't say whether a commented file has changed.

#### Plans in local files

In this mode `reviews_link_plan` takes only `paths`, a list of files. (On NATS it takes only
`plan_url`.) The first file is the plan and the others appear as its notes, in order. Relative
paths resolve against the directory the server was started in. A path can't contain `..`.

- A plan has 1 to 64 files, none listed twice.
- Each file is UTF-8 text of at most `--max-file-bytes` (default 1 MiB). Linking fails when
  the files together take more than 8 MiB as JSON, which is how the page gets them. The page's own
  limit is 8 MiB including the review's comments, so a plan close to it can link and still fail to
  load.
- Attachments and images aren't supported.
- A path that is missing, outside the allowed directories, not a regular file, too large or not
  UTF-8 text fails the call with an error that names the path, for example
  `invalid_request: plan file notes.bin: not UTF-8 text`.

The files are read from disk on each request, so an edit shows when the page is reloaded. The
same list of files always gives the same plan.

Plan files must be in the directory the server was started in or in one named with `--plan-dir`, at
any depth. A link that leads out of those directories is refused. The error for a path outside them
is the same whether or not a file is there. Repeat `--plan-dir` to allow several directories. One
that doesn't exist when the server starts is skipped with a warning on stderr; after creating it,
restart the server. One that isn't a directory stops startup. The flag needs `--store files`:

```sh
harnx-review --mcp-stdio --store files --plan-dir "$HOME/plans"
```

What this allows and what it doesn't:

- The working directory is always allowed, and the client starts the server outside the agent's
  sandbox and permission rules. Start it only in, and name only, directories you would let the agent
  read. At startup the server prints the allowed directories to stderr.
- Within them the agent can have the server read any UTF-8 file of up to `--max-file-bytes`, and the
  returned URL serves it on loopback. The HTTP API never accepts a path: a request can only name a
  plan that was linked.
- The same limit applies when files are read, also for plans that other sessions linked in the same
  store. A plan linked under a `--plan-dir` stops being served when the server is started without it.
- A plan file whose path later leads somewhere else, for example because a directory was replaced by
  a link, is no longer served. A link that leads out of the allowed directory is refused even if it
  is put in place while the file is being read.
- The allowed directories are the ones that were there when the server started. If one is later
  moved or replaced, what took its place isn't read, and its plans aren't served until the server is
  restarted.
- A hard link inside an allowed directory to a file outside is served, since nothing can tell it
  from any other file.

A plan stays registered while it is in use: linking it again, viewing it in the browser or using
`reviews_feedback`, `reviews_reply` or `reviews_resolve` on it renews its record. Viewing and the
tools other than linking renew it at most once a day, or once in a quarter of
`--review-retention-seconds` if that is shorter. An unused plan's record expires after
`--review-retention-seconds`; link the files again to restore it.

## Repository sources

Default `--source-mode github-only` reads pushed GitHub refs only. It rejects local
source requests and `WORKTREE`, even if stale local mappings remain in configuration.
No request accepts a disk path or an arbitrary git remote URL.

Configured-local mode deliberately exposes unpublished checkout contents to every
repo-authorized reviewer. Enable it only for operator-trusted files and users:

```sh
--source-mode configured-local \
--local-root /workspaces \
--local-repo owner/repo@42=owner/repo
```

`42` is the immutable GitHub repository id, not the owner/name. Relative mapping paths
require `--local-root`; absolute mappings may omit it. With a root configured, mappings
must stay beneath it. Checkout origin must normalize to that canonical github.com
owner/repo (HTTPS or Git SSH syntax). Rename/transfer requires updating local mappings;
name reuse with another GitHub id never authorizes the old checkout. Local branches take
precedence over `origin` refs; fetch occurs only for a missing ref/object. No reset,
checkout, index write, submodule traversal, hook, textconv or external diff is used.

A local `head: "WORKTREE"` compares actual files, including staged additions, unstaged
changes and non-ignored untracked files. Fingerprint hashes file contents, paths and
modes rather than timestamps/index state. Local file opens are capability-confined;
symlinks are placeholders, never followed. Submodule gitlinks stay committed placeholders;
unpublished files inside submodules are not inspected. Use one configured-local instance
or consistent trusted mounts/mappings across replicas.

## HTTP and Rust integration contract

All routes below are relative to configured public base. `access::AccessMode` is the one
access gate: `OAuth(Arc<auth::Auth>)` in hosted mode, `Local(Arc<local::LocalAccess>)` (the
PAT owner acts) in local mode. `AccessMode::protect(prefix, app)` wraps the complete app in
one auth layer that checks the browser once (OAuth session, or the local Host/Origin/CSRF
guard; Origin and CSRF for every mutation) and inserts an `auth::VerifiedBrowser` that
handlers extract; a route mounted outside that layer finds none and answers 401.
`AccessMode::repository(&browser, repo, reference)` and `repository_id(&browser, repo_id,
reference)` then prove the browser user's Contents-read capability independently from
backend access and return a `BrowserGrant`. Route inputs are validated before entering this
gate. Pass `grant.repo_access()` to the `Service::*_with` methods: `RepoAccess::Proven` hands
over the gate's backend-side authorization so the service doesn't repeat it, and
`RepoAccess::Checked(id)` makes `Service` run it itself. Either way `Service` checks the
canonical repo id. `runtime::router(service, store, access, plans, bounds)` composes the
complete routes; `runtime::Runtime::router()` is the same for a started runtime, and
`Runtime::attachment_router()` returns the attachment listener's routes when attachments are
served. `Runtime::servers()` pairs each router with its bound listener as an `HttpListener`.
Every HTTP listener—the review listener, the attachment listener, and any future listener—must
be passed through `tools::serve_with_http()` (which wraps each one in `http_unit()`): spawning
a listener outside `serve_with_http()` bypasses sibling `CancellationToken` drop-guard
cancellation on failure or panic and breaks shutdown ordering (listeners and
`ReviewStore::events` SSE streams must drain before the `reviews` tool server cancels and
deregisters from NATS).

| Route | Request / response |
| --- | --- |
| `GET healthz` | `ok` |
| `GET metrics` | Aggregate Git command/fetch/failure counters; no repo labels |
| `GET api/config` | Public base/API URL configuration; no secrets |
| `GET /<owner>/<repo>/compare/<base>...<head>` | Static app shell; slash refs supported. Single `<head>` also accepted. |
| `GET api/compare` | Query: `owner`, `repo`, `head`, optional `base`, `source=github\|local`, `repo_id`, `merge_base_sha`, `base_label`, `head_label` |
| `POST api/compare` | `model::CompareRequest` JSON, equivalent to GET |
| `POST api/snapshot` | Exact `model::Snapshot`; returns `{snapshot,target,files}` after reconstructing/verifying pins |
| `GET api/file` | `locator` query parameter containing serialized `model::FileRequest` |
| `POST api/file` | `model::FileRequest` JSON; equivalent to GET without URL-length overhead |

GET/POST compare returns `model::Comparison`:

- `snapshot`: immutable repository id/canonical name, source, full base/head/merge-base
  commit ids and optional local mapping/fingerprint. Client data is a locator, not an
  authorization token; every replica revalidates it.
- `target`: `{kind: "commit", repo_id, head_sha}` for GitHub; the same fields with
  `kind: "local_commit"` for a committed local comparison; `kind: "worktree"` with
  mapping/HEAD/fingerprint for local files.
  [State API](docs/state-api.md#open-and-read) lists the browser route for each target.
- `files`: old/new paths, blob ids, modes, status/rename and line stats, binary/large flags.
- `url`: canonical pinned compare URL including immutable `repo_id` and `merge_base_sha`.
  Preserve both pins when reopening through compare API. Keep its separate
  `base_label`/`head_label` query parameters on reopen; they drive PR lookup, not code reads.
  Local ephemeral links also carry the full snapshot query parameter and reopen through
  `POST api/snapshot`, not by resolving moving refs.
- `branches` and `pr`: original labels, cached remote-head match, matching PR view link or
  prefilled open-PR link. A committed comparison opened by commit id without `head_label`
  takes its head label from the cache when exactly one `origin` tracking branch other than
  the base label and the default branch points at the pinned head, and that name is a valid
  label (not `WORKTREE` or a 40-hex id). Otherwise it gets no head label, and PR actions need
  both labels, so a SHA-only comparison never invents a branch creation action.

File requests include `{snapshot,file}` using an unchanged returned file entry. Server
reconstructs the comparison and rejects altered paths, ids or modes. Stats/status/placeholder
flags are recomputed under the receiving replica's limits, not trusted from the locator. Response has
old/new text and unified patch, or a binary/large/symlink/submodule placeholder. File-level
anchors remain possible for placeholders. `Service::quote` derives validated old/new line
ranges and quoted text from server bytes; T3 should use this rather than trusting client
quote strings. `Service::verified_snapshot` returns a locked handle plus authoritative
file entries for file-level anchor validation. Do not expose its local filesystem path.

GitHub smart HTTP addresses repositories by mutable owner/name. A cold replica first
reads branch names and tip OIDs from GraphQL, checking `fullDatabaseId` on **every** page.
Git fetch requests only those exact OIDs; it doesn't import advertised branch names.
Tracking refs come from the checked inventory. When base is omitted, the service uses the
default branch from ID-checked repository metadata, not a separate Git `ls-remote`.

A managed cache serves a SHA only if it is reachable from a previously verified tip or
has a separate exact-commit proof. Finding an object on disk, loose or packed, isn't proof. A missing pin
requires Contents proof for **that SHA** before an exact fetch. Removed history plus
cache eviction can make code unavailable (`410 snapshot_unavailable`); the service never
substitutes default-branch bytes. Saved quotes remain readable without code. Changed
local HEAD/files return `409 stale_snapshot`.

Each replica keeps a small in-memory memo of verified managed comparisons, keyed by
repository id, base, head and merge base, holding the checked merge base and the
pinned file list. Per-file and snapshot requests consult it only after that request's
authorization and `ensure_commits` succeeded, so an evicted or rewritten clone is
re-fetched or rejected exactly as without the memo, and only the merge-base and
listing commands are skipped. Configured-local sources and worktree snapshots never
use it, failures are never stored, and it holds at most 64 comparisons and 16,000 file
entries in total (least recently used first out; a comparison larger than that isn't
memoized). It never holds authorization results.

Errors have fixed credential-safe `{error,message}` bodies. GitHub throttling adds numeric
`retry_after_seconds` and a matching decimal `Retry-After` header (see below). Other notable statuses:
`400 invalid_request`, `401 authentication_required`, `403 repository_access_denied`,
`404 ref_unavailable`, `413 resource_limit`, `422 empty_repository`, `429 github_rate_limited`,
`502 github_unavailable` and `504 git_timeout`. Resource/auth outages are not reported as missing snapshots.
Unrelated histories return an explicit no-merge-base error. For criss-cross GitHub
history, the service checks the GitHub compare result's node id and selects it only if
it's one of Git's best ancestors. Pinned reopen verifies that ancestor locally. Configured-local
comparisons use Git's first best ancestor and preserve it in the snapshot.

## Bounds and storage

Defaults (CLI overrides shown by `--help`; remaining limits are `config::Limits`):

- 4 concurrent Git subprocesses, 120-second command/queue deadline, 8 MiB per output pipe.
- 1 MiB per rendered file side; binary/large placeholders retain file ids and paths.
- 2,000 changed files per comparison. GitHub and local commit comparisons read paths and
  modes from `git diff --raw` and batch size checks for changed blobs only.
- Local `WORKTREE` comparisons also scan up to 20,000 tree entries and 128 MiB of
  local content, streamed in 8 KiB chunks.
- 128 cached/active repositories, 2 GiB per repo, 10 GiB total cache; idle TTL 14 days
  (`--cache-idle-seconds`). Clone and fetch commands get 30 minutes; other git commands keep
  the 120-second deadline.
- Fetch throttle 30 seconds, with a missing-ref retry; successful fetch prunes deleted refs
  and applies force updates to `refs/remotes/origin/*`. Branch inventory is limited to
  40 GitHub API pages of 100 heads. An incomplete inventory never replaces tracking refs.
- 32 in-flight HTTP requests, 180-second request deadline, 128 KiB JSON request body
  (256 KiB for `/submissions`), 64 KiB URL, 8 MiB JSON response/static asset cap, in both modes.
  A busy listener answers `503 busy`, an over-long URL `413 resource_limit` and a request past the deadline
  `504 request_timeout`. Text diff computation has a 100 ms budget.

Any number of processes may share one cache root; per-repository `flock` locks coordinate
them (see [Local mode](#local-mode)). The cache holds clones of the
repositories under review, so keep it away from other users. harnx-review doesn't check or
change the mode, owner or symlinks of an existing `--cache-root`, the OS user cache
directory or any ancestor; missing directories it creates start as `0700` on Unix, and
keeping the path private is the operator's responsibility. The one exception is the
fallback used when there is no OS user cache directory: on Unix it is
`<temp dir>/harnx-review-<uid>/harnx-review`, and startup refuses the per-user temp
directory unless it is a real directory (not a symlink) owned by the current user that
group and others can't write (it creates it as `0700` when missing). Pass `--cache-root`
to avoid the error. See [cache filesystem
permissions](../../docs/deployment/review.md#cache-filesystem-permissions) for multi-user
and container guidance.
Configured-local checkouts are never chmodded or moved by cache management.

Processes sharing a cache root coordinate per repository with `flock` locks in `.locks/`: readers
hold a shared lock, one writer at a time holds the write lock, and storage admission,
eviction, sweeps, cold clones, and growing warm fetches (both branch refreshes and
missing-commit fetches) hold a root-wide maintenance lock across the `git` clone or fetch. A
cold clone or growing warm fetch on one repository therefore delays other cold clones and
growing fetches on the same root, while ready reads that need no writer continue without
blocking. A cold clone is built in a hidden
`.clone-<id>-<nonce>` stage and published by renaming it into place; a dead writer's stage
is never published and is removed by the next writer or sweep. Warm fetches update the
clone in place, and new commits become visible only once they're published, so readers in
other processes keep serving the commits they had. Idle eviction renames a clone to an
`.evict-` tombstone before deleting it, and never while another process reads it; the
last-use time is the mtime of the clone's `harnx-review-used` file. Reserve worst-case repo
growth before fetching, monitor disk usage every 200 ms, and measure the clone after every
fetch, even a failed one. Before warm publication, also admit a conservative bound on new
loose refs, existing reflog appends and binding growth under the same reservation; an
already-present pin reserves only its metadata growth. A clone over the per-repo limit is
marked condemned in `.failures/` before any ref is published, so new requests get an error,
and is deleted once current readers finish. Short transient disk overshoot between checks
is possible; provision filesystem/container disk quotas for a hard physical limit. No partial
clone/promisor fetch or per-blob GitHub API read, and no cache volume shared between hosts.

Clones and fetches run as detached writer jobs, so a request never holds one open. A
request that needs a clone or a missing commit starts the job (or joins one already
running for the same repository and commit) and waits up to 3 seconds for it. If the job
hasn't finished, the request answers `503 preparing` with `Retry-After: 2` (see
[state API](docs/state-api.md#preparing)) and the job keeps running; dropping the request
doesn't cancel it. A refresh that only checks whether a branch moved never delays a
request: it serves the tip already cached. Each process runs at most 4 writer jobs at a
time; past that, a request needing a new one also gets `preparing`. While another process
holds a repository's write lock, requests in this process get `preparing` too. A busy
cleanup read lock at writer handoff or cache capacity held by active readers/writers also
returns `preparing` without clone-failure backoff. `reviews_link`
starts the cold clone in the background, so the linked page usually finds it running or
done. A clone that fails with a repository error (for example oversize) records the error
in `.failures/<id>.json`; every process sharing the root returns that error without
retrying for 3 minutes, and the next successful clone clears the record. Job failures are
logged to stderr. Configured-local sources never answer `preparing`.

On Unix, Git commands that write to the cache run under a small supervisor (the `harnx-review`
binary itself, re-executed; no external tool is needed) that inherits the repository's write
lock (and the root-wide maintenance lock during cold clones and growing warm fetches). If
the service process is killed, the supervisor keeps those locks held until it has killed
and reaped the git process group, so no other process can touch the repository while an
orphaned git could still write, and other repositories' cold clones and growing fetches on
the same root wait until it clears (ready reads that need no writer keep running). On Linux
the worst case before another process can take over is the fetch timeout (30 minutes) plus a
2-second kill grace. On other Unix systems the bound is best effort: the supervisor can't
adopt grandchildren that escape the process group. Windows uses kill-on-drop and a Windows
Job Object to terminate Git children instead of a Unix supervisor with inherited locks.
The next writer removes leftover temp packs and stale ref `.lock` files.

Numeric cache directories include checked immutable-id sidecars. Corrupt/unbound directories
are never reused or automatically evicted; they count toward quotas. Unrelated repositories
can start when capacity permits. If those directories alone leave too little capacity even
after every trusted eviction, requests that need the room (a cold clone, a missing pinned
commit or a forced refresh) return terminal `413 resource_limit` naming operator removal,
not `preparing`. A published clone that is only due for a freshness refresh is still served
as it is. This root-capacity error is not recorded as a clone failure; an
immediate retry can succeed after recovery. To recover, stop processes sharing the root
and remove the corrupt cache directory. Hidden incomplete clones/eviction tombstones are
removed at startup/cleanup.

**Upgrading a pre-provenance cache:** An old id-only sidecar does not prove which
repository supplied its objects. Stop the old replica and start the new one with an empty
cache root; never add the provenance field to an old sidecar. Reopening a pin on a cold
replica still requires GitHub to have its objects. Upgrade all replicas and their web
assets together; see [committed review key compatibility](docs/state-api.md#upgrade-from-mixed-source-committed-keys)
for the committed-key migration boundary.

**Rolling back to an older binary:** Drain all writers (including Unix supervisor children)
before downgrading and start the older binary on a separate, fresh, private cache root. Newer
`harnx-review-binding.json` files contain `inventory_generation` and `publishing` fields
rejected by older binaries (`deny_unknown_fields`), and older startup sweeps delete
`.clone-*` directories without honoring `.locks/` writer leases held by orphaned Unix
supervisors. Expect cold clones and potentially unrecoverable old pins on the fresh root;
see [Rolling back to an older binary](../../docs/deployment/review.md#rolling-back-to-an-older-binary).

### File store layout

With `--store files`, the store directory holds one directory per bucket:

- `documents`: reviews and their comments;
- `viewed`: which files each user has viewed;
- `plans`: the file paths of each plan, and `renewed_at`, the time the record was last written;
- `registrations`: which session linked which review. Only `--mcp-stdio` creates it. Its rows have
  the route `wait`, which means that nothing prompts the session and it waits for feedback itself.

A bucket directory holds:

- one `k-*.rec` file per record;
- `.lock`, held by a process while it changes the bucket (reads don't take it);
- `.revision`, the last revision number the bucket gave out;
- `t-*.tmp` files while a record is being written.

harnx-review creates these directories as `0700` and files as `0600` on Unix. It doesn't
change the mode of a directory that already exists, so keep an existing `--store-dir` private
yourself. The store directory and the bucket directories can't be symlinks.

A record that hasn't been written for `--review-retention-seconds` (default 30 days) reads as
absent. Reading it doesn't renew it. A sweep at startup and then every hour deletes expired
records and temporary files left by a crash. It only looks in the bucket directories, and in
`registrations` only with `--mcp-stdio`, so anything else in the store directory is left alone. A
review document is limited to 512 KiB, viewed state to 128 KiB, a plan's record to 64 KiB and a
session link to 4 KiB. There is no limit on the total size of the
store. A record is synced to disk before it replaces the old one, but syncing its directory is
best effort on Unix and not done elsewhere, so a power loss can lose the last write or a newly
created bucket.

If a review keeps answering 503 and stderr says `unreadable record k-....rec`, reset the review
by deleting the named file from its bucket directory.

## Verify

Tests need Git with `git-http-backend` available and pinned `nats-server` 2.15.3 (`.tool-versions`;
if `nats-server` is an asdf shim, pass `NATS_SERVER_BIN="$(asdf which nats-server)"` or prepend
`$(asdf where nats-server)/bin` to `PATH` — see [testing.md](../../docs/development/testing.md#natsgc-tests-ci-coverage-and-isolation)).
Prefix Cargo commands with `PROTOC=/usr/bin/protoc` if the registry is on a `noexec` mount.
They use temporary repos, a mock GitHub API and actual authenticated smart HTTP Git transport
through the built askpass binary; no live GitHub tokens/network access are used. The checked-in
App key is test-only material.

```sh
cargo build --locked -p harnx-review
cargo nextest run --locked -p harnx-review
cargo clippy --locked -p harnx-review --all-targets -- -D warnings
```

Use nextest, never `cargo test`. Packaged UI E2E checks (`review-web/`) and workspace/release
verification are governed by [web.md](../../docs/development/web.md#standalone-review-ui-review-web)
and [verification.md](../../docs/development/verification.md).

## Browser OAuth

Require private mTLS ingress (recommended first deployment) or an authenticated edge
proxy, then application GitHub OAuth. Edge login never proves repository access. Proxy
must preserve public-base prefix, strip/replace any identity headers it uses, and prevent
connections around it. Application ignores caller-provided user/identity headers.
Agents don't call this HTTP service; they use the `reviews` tools over NATS.

Generate shared encryption key explicitly, with restrictive permissions:

```sh
umask 077
cargo run --locked -p harnx-credentials --bin harnx-credentials-keygen > /run/secrets/harnx-review/keyring.json
```

Save auth configuration in a private JSON file, then add
`--auth-config /run/secrets/harnx-review/auth.json` (or `HARNX_REVIEW_AUTH_CONFIG`).
Existing backend flags remain independent. Required fields:

```json
{
  "keyring_file": "/run/secrets/harnx-review/keyring.json",
  "provider": "github-app",
  "client_id": "REGISTERED_CLIENT_ID",
  "client_secret_file": "/run/secrets/harnx-review/oauth-client-secret"
}
```

The machine API is gone. A config that still has a `machines` key fails at startup with
`the machine API was removed; remove machines from the auth config`.

NATS settings don't go in this file. Hosted mode reads `HARNX_NATS_URL`,
`HARNX_NATS_TOKEN`, `HARNX_NATS_USER`, `HARNX_NATS_PASSWORD`, `HARNX_NATS_TLS`,
`HARNX_NATS_TLS_CA`, `HARNX_NATS_TLS_CERT`,
`HARNX_NATS_TLS_KEY`, `HARNX_NATS_IGNORE_DISCOVERED_SERVERS` and `HARNX_NATS_REPLICAS`
through `harnx_nats_common::connect::NatsEndpoint::from_env()`, like local mode and the other
harnx NATS clients. Any of the removed keys (`nats_url`, `nats_credentials_file`, `nats_tls`,
`nats_tls_ca`, `nats_tls_cert`, `nats_tls_key`, `nats_replicas`,
`nats_ignore_discovered_servers`) left in the auth config fails startup with "NATS settings
moved to HARNX_NATS_* environment variables; remove nats_* from the auth config". Broker
must have JetStream enabled; set `HARNX_NATS_REPLICAS` to match the broker cluster.
Startup rejects incompatible bucket history/TTL/size/replica policies rather than silently
changing live authentication guarantees. NATS account/credentials remain trust boundary.

### GitHub registrations

- `provider: "github-app"`: register GitHub App user authorization with client id/secret.
  Set callback to exact `<public-base>auth/callback`. Recommended backend uses same App's
  App id/private key (installation id optional) with Contents read (and Pull requests read for PR links).
  User token proves app/user permission intersection; installation token alone is insufficient.
- `provider: "oauth-app"`: register separate GitHub OAuth App, same fixed callback, and
  use its client id/secret. Supports PAT-backed private repositories without installing App.
  Login requests broad `repo` scope; organization OAuth approval/restrictions still apply.
  PAT alone cannot authenticate browsers. OAuth App tokens without expiration/refresh
  fields are accepted only until absolute browser-session expiry.

No alternate production OAuth/GitHub hosts or callback supplied by request are accepted.
HTTPS is required except explicit loopback HTTP development public base. `Secure` depends
on configured public-base scheme, never forwarded headers/listener transport. Share full
keyring across replicas, retain decrypt-only keys during key rotation, and back it up.
Changing public base, provider or client id isolates old auth records and requires login.

### Browser protocol and security

| Route | Contract |
| --- | --- |
| `GET auth/login?return_to=<path>` | Same-base path only; sets short-lived flow cookie and redirects to GitHub with single-use state and S256 PKCE |
| `GET auth/callback?state=...&code=...` | Requires initiating browser's flow cookie; consumes state before code exchange, clears flow cookie on success/failure, rotates opaque browser session |
| `GET api/auth/session` | JSON `{actor:{github_user_id,login},csrf_token,expires_at}`; 401 when absent/expired/revoked; never redirects API requests to login |
| `POST auth/logout` | Same-origin plus CSRF token; revokes shared server session, fences concurrent refresh, clears cookie |

Cookie is opaque, HttpOnly, host-only, SameSite=Lax, Secure except loopback HTTP, scoped
to public-base path. Server stores only hashed cookie lookup keys. Flow lasts at most
10 minutes; absolute browser session lasts at most 7 days and is not extended by refresh.
No access/refresh token goes to browser HTML/JSON/storage. CSRF token is intentionally
returned only by authenticated no-store session API; keep it in UI memory.

Every POST/PUT/PATCH/DELETE browser request, including read-only POST compare/file/snapshot,
requires `Origin: <public-base origin>` and `X-CSRF-Token: <session csrf_token>`. No permissive
credentialed CORS. Frontend first reads session API, then uses same-origin credentials and
CSRF header. On 401 preserve editor text and start login with current same-base path. On
403 `csrf_rejected`, clear protected view and refresh `GET api/auth/session`, preserving
unsaved drafts for explicit retry only after verifying the same signed-in actor (scrubbing
drafts on actor change, logout, or true denial); on other 403 errors or `404 ref_unavailable`,
show repository-access denial and scrub drafts. On `429 github_rate_limited`, retain unsaved drafts,
hide unavailable protected content, and wait for `Retry-After` before explicitly retrying. Never
automatically replay a mutation. On 502/503 show explicit retry/error, never empty content.
Static shell may load before login but contains no repository data. See
[web.md](../../docs/development/web.md#standalone-review-ui-review-web) for the `review-web`
client's `RequestScope` CSRF binding and epoch/actor fences.

GitHub can return **403 or 429 for primary and secondary rate limits**, not only denied access.
The REST transport recognizes 429, primary `x-ratelimit-remaining: 0`, a `Retry-After` header,
or a bounded top-level JSON `message` indicating a secondary rate limit / API rate limit exceeded.
These return HTTP 429 with fixed `error: "github_rate_limited"`, message
`"GitHub rate limit reached; wait before explicitly retrying"`, and `retry_after_seconds`.
No upstream messages, URLs, cookies, or arbitrary headers reach clients. Secondary classification
reads at most 8 KiB; an oversized unclassified 403 fails as `502 github_unavailable`, not denial.
Header evidence needs no response-body read.

The retry delay follows [GitHub's documented rate-limit recovery rules](https://docs.github.com/en/rest/using-the-rest-api/troubleshooting-the-rest-api#rate-limit-errors):
valid decimal `Retry-After` seconds first, then the primary `x-ratelimit-reset` UTC epoch delta,
otherwise 60 seconds. Hints are parsed as unsigned 64-bit integers with at most 20 digits;
malformed/overflowing values are discarded, elapsed/zero delays become 1 second, and valid
large hints are never shortened. Clients must not overflow timer APIs or retry before that
interval. Service does not queue, sleep, or replay throttled requests; callers enforce the wait
before another request. Every retry runs fresh browser/session, user and backend authorization.
Throttling neither revokes a browser session nor grants access to warm cached content. SSE closes
on failed background reauthorization; its subsequent authorized reread/reconnect returns the same
retryable error while GitHub remains limited. Genuine denial remains 403 with no retry hint.

Canonical repository id plus Contents-read probe run under BOTH service and user credential
on every repository request; positive grant cache TTL is **zero**, stricter than 60-second
maximum. Within one request the service reuses the gate's backend authorization (an
`AuthorizedRepository` proof) instead of running it again; the proof must name the
expected repository id and the exact ref the service would probe, and a request whose
locator names the repository differently from the canonical name is re-authorized by
that name and must resolve to the same id. PAT files are reread and App installation credentials refreshed independently.
Revoked GitHub user token causes 401 and version-fenced session invalidation; denied Contents
permission causes 403 even with warm clone. GitHub/NATS outages fail closed. A request already
authorized may finish while revocation races; long-lived SSE must reauthorize every 30 seconds
or before `BrowserGrant.expires_at`, whichever comes first. No webhook revocation dependency.

Tokens and flow/session records are encrypted using public credentials envelope API with
bucket/full-key AAD. Dedicated `harnx_review_oauth_flows` (10-minute TTL) and
`harnx_review_browser_sessions` (7-day TTL) buckets use history 1, 32 KiB record cap,
64 MiB bucket cap and expiring limit markers. Absolute expiry is enforced on every read,
not delegated to broker TTL. Flow keys and session keys include deployment audience hash.
All reads are stream-leader reads; no replica-local session authority or MCP credential store.

Rotating refresh uses durable session `Active -> Refreshing{until} -> Active/Revoked` CAS.
`Refreshing` is distributed lease and credential-version fence in same record, not an
independent lock that could outlive its write-ahead intent. Lease lasts 60 seconds; OAuth
request deadline is 15 seconds. Commit rechecks lease deadline before each CAS publish;
logout/newer version defeats stale commit. Timeout, malformed/error response, wrong refreshed
user, interrupted exchange or unconfirmed commit requires login, never blindly repeats
possibly spent refresh token. A process dying after claim leaves unusable expired lease;
another replica must not reacquire it. This deliberately chooses re-login over pretending
GitHub token rotation and NATS write form one transaction.

### T3 authorization interfaces

`AccessMode` is shared by every route; its methods take the `VerifiedBrowser` the auth layer
inserted and never accept caller identity. Use immutable-id variants for retained
annotations and SSE:

- `repository_id(&browser, repo_id, reference) -> BrowserGrant`. Grant contains `actor`,
  canonical `repository`, `expires_at` and optional `authorized`, the request-scoped proof of
  backend-side authorization. Pass `grant.repo_access()` to the `Service::*_with` methods; it returns
  `RepoAccess::Proven` when a proof exists, otherwise `RepoAccess::Checked(repository.id)`.
  id-only `Service::compare`, `file` and `verified_snapshot` still run the backend
  authorization themselves. Metadata lookup by id survives rename/transfer/old-name reuse; Contents
  probe still required. No snapshot reconstruction is required to read saved comments.
- `repository(&browser, RepoName, reference)` supports name-based compare entry. Caller retaining an existing target must compare its
  expected repo id with returned repository id. T1 Service already enforces that binding.
- Mount every route inside `AccessMode::protect`; the layer enforces Origin/CSRF for
  mutations. SSE retains opaque request cookies server-side, rereads the browser through
  `AccessMode::reverify` (shared session in hosted mode, token owner and readiness in local
  mode) and reauthorizes by id at `ReviewPolicy::MAX_AUTH_INTERVAL` (30 seconds) or expiry.
  Reconnect/refresh failure must close stream; no comment bodies in invalidations.

NATS/OAuth/mock fixtures cover two replicas, state replay/browser binding, encrypted
storage, refresh/logout races and cached-content denial. Tests use real pinned NATS and
mock GitHub/OAuth plus actual authenticated Git transport; no production credentials/calls.
Saved-state/SSE routes compose these gates as described below.
See [Deploying harnx-review](../../docs/deployment/review.md) for `review-web` asset
packaging, two-replica NATS/ingress topology, and agent container mount prerequisites.

## Shared review state

Startup opens review and viewed-state buckets, on NATS or in the
[file store](#file-store) directory. Compare opens one shared generation per immutable
repository id/head.
All saved comments are visible to repo-authorized browsers; Submit marks an author's
exact selection ready. The agent `reviews_feedback` tool exposes only currently submitted
versions. Repeat reads don't consume feedback. Authenticated SSE carries invalidations,
not annotation bodies, and watches same-user viewed state as well as shared feedback.

Review documents, viewed state and session links are read and written through
`reviews::bucket::KvBucket`. It has two implementations, one on NATS KV and one on a
directory of files. The contract both must meet is `tests/it/kv_contract.rs`.

See [review state API](docs/state-api.md) for exact routes/types, concurrency semantics,
limits, unavailable-code behavior and reusable two-replica fixture. `runtime::router`
composes every route behind the access mode's Origin/CSRF layer and one outer bounds layer. Extra service options:

- `--review-retention-seconds` / `HARNX_REVIEW_RETENTION_SECONDS`: inactive retention,
  default 2,592,000 seconds (30 days). All replicas must use the same bucket policy.
- `--review-stream-limit` / `HARNX_REVIEW_STREAM_LIMIT`: live authenticated streams per
  replica, default 128. Broker consumers and one-slot client queues are bounded separately
  from normal request concurrency; stream permits remain held through consumer cleanup.

No application batch history, submission sequence, journal, cursor or consumption state
is stored. Readiness is current state, not proof of delivery. Replies/completion don't
submit reviews. After editing selected text, author must explicitly resubmit.

## Agent tools

harnx-review also serves a `reviews` harnx toolset over NATS (`reviews_link`,
`reviews_link_plan`, `reviews_feedback`, `reviews_reply`, `reviews_resolve`) in both modes,
except with [`--store files`](#file-store). That store has no NATS toolset; add `--mcp-stdio` to
serve the tools [to an MCP client](#use-from-an-mcp-client-no-harnx) instead. The rest of this
section is about the NATS toolset.

`reviews_link_plan` returns a plan page link carrying a capability token (`?token=`); see
[Plan reviews](docs/state-api.md#plan-reviews) for the token and attachment origin.
`reviews_link` records which harnx session opened a review in the
`harnx_review_registrations` bucket, and a Submit that changes a reviewer's ready selection
prompts every linked session with the submitted feedback. Pantheon starts the local server through
`packages/pantheon/tool_servers/reviews.yaml`. See
[docs/deployment/review.md](../../docs/deployment/review.md#agent-tools-reviews-toolset)
for routing, delivery and NATS permissions.

Submitted feedback uses shared revision-pinned pagination on native tools and HTTP routes; see
[feedback pagination](docs/state-api.md#feedback-pagination) for continuation and stale-read rules.
