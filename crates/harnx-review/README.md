# harnx-review

Standalone GitHub comparison service. Resolves GitHub refs into pinned git objects,
serves bounded file/diff responses from per-replica bare caches, and optionally reads
explicitly configured local checkouts without changing their index.

**Foundation status:** browser OAuth, NATS annotations and the review UI are separate
follow-up tasks. The binary currently denies every repository-content request with
`401 authentication_required`. There is no anonymous-content switch. Health, metrics,
runtime configuration and static assets work without GitHub browser authentication.
Do not expose this listener around the deployment's private ingress boundary.

## Run the foundation

Requires Git on `PATH`, direct HTTPS access to github.com and api.github.com, and a
writable cache directory used by only this replica. No harnx session, worker, runtime
or tool server is involved. Backend secrets are file paths, never command-line tokens.

```sh
cargo build --locked -p harnx-review
./target/debug/harnx-review \
  --addr 127.0.0.1:8086 \
  --public-base http://127.0.0.1:8086/review/ \
  --cache-root /tmp/harnx-review-cache \
  --github-token-file /run/secrets/harnx-review/github-token
curl --fail http://127.0.0.1:8086/review/healthz
```

For a GitHub App, replace `--github-token-file` with:

```sh
--github-app-id 123 \
--github-installation-id 456 \
--github-private-key-file /run/secrets/harnx-review/app-key.pem
```

App installation tokens are minted with an RS256 JWT, cached until 60 seconds before
expiry, and refreshed once after an authorization rejection. PAT files are reread so
operators can rotate them without restarting. Backend authorization requires repository
metadata and **Contents read** (probed using the requested commit, or a published default
ref for retained/unpublished targets). PR lookup also needs Pull requests read; failure
is reported separately in `pr.unavailable` without changing comparison bytes. Backend
credentials do not prove any browser user's repository access.

`--public-base` accepts HTTPS or loopback HTTP, including a subpath. Proxy must preserve
that prefix. `--web-assets <directory>` serves static assets and injects a runtime `<base>`
into `index.html`; build assets with relative URLs. `GET api/config` supplies absolute
`public_base` and `api_base`. A single assets build can be served under different prefixes.

Run `harnx-review --help` for flags. Environment options:
`HARNX_REVIEW_ADDR`, `HARNX_REVIEW_PUBLIC_BASE`, `HARNX_REVIEW_CACHE_ROOT`,
`HARNX_REVIEW_WEB_ASSETS`, `HARNX_REVIEW_GITHUB_TOKEN_FILE`,
`HARNX_REVIEW_GITHUB_APP_ID`, `HARNX_REVIEW_GITHUB_INSTALLATION_ID`, and
`HARNX_REVIEW_GITHUB_PRIVATE_KEY_FILE`.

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

All routes below are relative to configured public base. T2 must provide
`http::AccessControl::browser_repository(headers, repo, requested_ref) -> repo_id`.
It must prove the browser user's Contents-read capability independently from backend
access. Machine credentials must not grant access to these raw-content routes.
`http::DenyAccess` is the binary's current default. Route inputs are validated before
entering this gate; `Service` independently checks backend access and canonical repo id.
T2 can merge its prefixed OAuth routes with `http::router(AppState::new(service, gate))`.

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
- `target`: tagged `kind: "commit"` with `repo_id`/`head_sha`, or `kind: "worktree"`
  with mapping/HEAD/fingerprint. T3 must not attach WORKTREE comments to the committed
  HEAD review or expose them through pushed-commit polling.
- `files`: old/new paths, blob ids, modes, status/rename and line stats, binary/large flags.
- `url`: canonical pinned compare URL including immutable `repo_id` and `merge_base_sha`.
  Preserve both pins when reopening through compare API. Keep its separate
  `base_label`/`head_label` query parameters on reopen; they drive PR lookup, not code reads.
  Local ephemeral links also carry the full snapshot query parameter and reopen through
  `POST api/snapshot`, not by resolving moving refs.
- `branches` and `pr`: original labels, cached remote-head match, matching PR view link or
  prefilled open-PR link. SHA-only comparisons never invent branch creation actions.

File requests include `{snapshot,file}` using an unchanged returned file entry. Server
reconstructs the comparison and rejects altered paths, ids or modes. Stats/status/placeholder
flags are recomputed under the receiving replica's limits, not trusted from the locator. Response has
old/new text and unified patch, or a binary/large/symlink/submodule placeholder. File-level
anchors remain possible for placeholders. `Service::quote` derives validated old/new line
ranges and quoted text from server bytes; T3 should use this rather than trusting client
quote strings. `Service::verified_snapshot` returns a locked handle plus authoritative
file entries for file-level anchor validation. Do not expose its local filesystem path.

A cold replica fetches current heads, then explicitly requests missing full commit ids
from that same remote. It reads exact objects or returns `410 snapshot_unavailable`;
it never substitutes branch/default bytes. Remote history removal plus cache eviction
can make old code unavailable. T3 should retain saved annotations/quotes and editor text
independently. Changed local HEAD/files return `409 stale_snapshot`.

Errors have fixed credential-safe `{error,message}` bodies. Other notable statuses:
`400 invalid_request`, `401 authentication_required`, `403 repository_access_denied`,
`404 ref_unavailable`, `413 resource_limit`, `422 empty_repository`, `502 github_unavailable`
and `504 git_timeout`. Resource/auth outages are not reported as missing snapshots.
Unrelated histories return an explicit no-merge-base error. For criss-cross GitHub
history, one bounded GitHub compare lookup selects among verified best ancestors; pinned
reopen validates that ancestor locally instead of selecting again. Configured-local
comparisons use Git's first best ancestor and preserve it in the snapshot.

## Bounds and storage

Defaults (CLI overrides shown by `--help`; remaining limits are `config::Limits`):

- 4 concurrent Git subprocesses, 120-second command/queue deadline, 8 MiB per output pipe.
- 1 MiB per rendered file side; binary/large placeholders retain file ids and paths.
- 2,000 changed files; 20,000 tree entries; 128 MiB total local scan bytes, streamed in 8 KiB chunks.
- 128 cached/active repositories, 2 GiB per repo, 10 GiB total cache; idle TTL 7 days.
- Fetch throttle 30 seconds, with a missing-ref retry; successful fetch prunes deleted refs
  and applies force updates to `refs/remotes/origin/*`.
- 32 in-flight HTTP requests, 180-second request deadline, 128 KiB JSON request body,
  64 KiB URL, 8 MiB JSON response/static asset cap. Text diff computation has a 100 ms budget.

Each replica owns its cache root with an OS file lock. Active handles exclude eviction;
idle eviction atomically renames a clone before deletion. Clone publication is atomic.
Network cache mutations serialize under a storage-budget lock; cached reads in other repos
remain independent. Reserve worst-case repo growth before fetching, monitor disk usage
every 200 ms, and reject over-limit publication/completion. Short transient disk overshoot
between checks is possible; provision filesystem/container disk quotas for a hard physical
limit. No shared cache volume, partial clone/promisor fetch or per-blob GitHub API read.

Numeric cache directories include checked immutable-id sidecars. Corrupt/unbound directories
are never reused or automatically evicted; they count toward quotas but do not prevent
unrelated repositories starting. To recover, stop this replica and remove its corrupt cache
directory. Hidden incomplete clones/eviction tombstones are removed at startup/cleanup.

## Verify

Tests need Git with `git-http-backend` available. They use temporary repos, a mock GitHub
API and actual authenticated smart HTTP Git transport through the built askpass binary;
no live GitHub tokens/network access are used. The checked-in App key is test-only material.

```sh
cargo build --locked -p harnx-review
cargo nextest run --locked -p harnx-review
cargo clippy --locked -p harnx-review --all-targets -- -D warnings
```

Use nextest, never `cargo test`. Workspace/release verification remains governed by
[verification.md](../../docs/development/verification.md).
