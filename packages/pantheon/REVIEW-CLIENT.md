# Pushed-commit review client

`harnx-review-client.py` reads current submitted feedback, replies and completes comments
through the standalone review service. `wait-for-pr-stable.sh` can poll that service before
a pull request exists. Neither client needs a harnx session, browser cookie or NATS access.
Reads don't consume feedback. A second wait on the same SHA can return the same review.

## Authentication and network

First unattended ingress recipe: private reverse proxy with client mTLS, plus a service
machine bearer scoped to immutable GitHub repository ids and `reviews:read`,
`reviews:reply`, `reviews:resolve` as needed (see [Deploying harnx-review](../../docs/deployment/review.md)
for the service side). Browser OAuth sessions are separate.
The client doesn't copy cookies, follow login redirects or use the bash `proxy_auth`
middleware. It connects directly with curl (`--noproxy '*'`), so its host/container must
have a real permitted route to the private listener. Edge OAuth instead requires an
operator-provided private machine route with equivalent transport protection.

Mount a read-only credential directory at `/run/secrets/harnx-review/`, owned/readable by
the client UID, with `token` (one opaque bearer), `client.pem`, `client.key` and `ca.pem`.
Mount only machine/ingress material here, never the service's GitHub backend/OAuth or
keyring secrets. Keep the private key and bearer mode 0400 or 0600. The service stores the bearer's hash;
never pass the raw bearer in tool arguments, shell command text or a URL.

```sh
export HARNX_REVIEW_BASE_URL=https://reviews.internal/review/
export HARNX_REVIEW_TOKEN_FILE=/run/secrets/harnx-review/token
export HARNX_REVIEW_CLIENT_CERT=/run/secrets/harnx-review/client.pem
export HARNX_REVIEW_CLIENT_KEY=/run/secrets/harnx-review/client.key
export HARNX_REVIEW_CA_CERT=/run/secrets/harnx-review/ca.pem
```

| Variable | Meaning/default |
| --- | --- |
| `HARNX_REVIEW_BASE_URL` | API/public service base, including proxy subpath. No value disables the waiter channel. |
| `HARNX_REVIEW_TOKEN_FILE` | Bearer file; default `/run/secrets/harnx-review/token`. |
| `HARNX_REVIEW_TOKEN` | Optional injected bearer instead of file; never a CLI flag. Prefer the file mount. |
| `HARNX_REVIEW_CLIENT_CERT`, `HARNX_REVIEW_CLIENT_KEY` | Optional independent mTLS pair, configured together. Unencrypted PEM files. |
| `HARNX_REVIEW_CA_CERT` | Optional private ingress CA; otherwise curl's configured/system trust. |
| `HARNX_REVIEW_REQUEST_TIMEOUT_SECONDS` | Each helper request, including connect/read: 15 seconds, configurable >0 through 180. Connect budget is at most 10 seconds. A cold clone doesn't need a higher budget: the server answers `preparing` within a few seconds (see below). |

HTTPS required except loopback HTTP fixtures/development. Curl configuration files are
disabled. Bearer header goes to curl on stdin, JSON body through a separate private file
descriptor, and upstream HTML/error text is never copied to output. Curl diagnostics are
dropped too, except the TLS library's short reason (for example `curl exit 35: tlsv1 alert
decode error`), which is omitted if it contains the bearer.
No auth redirects are followed. TLS failures are explicit; no insecure verification mode.

macOS `/usr/bin/curl` uses LibreSSL 3.3.6, which aborts a TLS 1.3 handshake with
`tlsv1 alert decode error` when the server's client-certificate request lists more than 32
signature algorithms. OpenSSL 4 servers list 42 by default, so mTLS ingress built on
OpenSSL 4 needs a shorter client signature-algorithm list (for example
`-client_sigalgs`/`ClientSignatureAlgorithms`), or put an OpenSSL-built curl such as
Homebrew's first on `PATH`.

## Standalone operations

Requires Python 3, curl, and Bash for the waiter; the waiter also needs authenticated `gh`,
git when inferring a local branch, and existing standard shell utilities. The client uses
Python's standard library only. Global flags go **before** the operation.

```sh
client="$HARNX_PACKAGE_DIR/scripts/harnx-review-client.py"
python3 "$client" url --repo owner/repo --base main --head feature/name
# Result: {repo:{id,name:{owner,name},default_branch},head_sha,url,generation}.
# Use returned canonical id and full SHA, not the input name or a later branch head.
python3 "$client" comments --repo-id 42 --head-sha "$pushed_sha" --review-url "$review_url"
printf '%s' "$reply_body" | python3 "$client" reply --repo-id 42 --head-sha "$pushed_sha" \
  --comment-id "$comment_id" --generation "$generation" --version "$thread_version"
python3 "$client" resolve --repo-id 42 --head-sha "$pushed_sha" \
  --comment-id "$comment_id" --generation "$generation" --version "$thread_version" --completed true
# --completed false reopens. Refetch thread version after each successful mutation.
```

`--base-url` overrides the base environment; `--request-timeout-seconds` overrides request
budget. URL operation also supports `--head-label` to preserve the branch label when
`--head` is already pinned, and `--repo-id` to require an expected immutable id.
`comments`, `reply`, `resolve` accept optional `--review-url` for error recovery when a
wire-size/network failure prevents reading the authoritative permalink. A server's safe
error permalink takes precedence. Without either, an error links to the service base.
Slashes in refs travel as JSON strings, not path separators; comment ids are path-encoded.

Success: one compact JSON object on stdout, exit 0. Failure: structured
`{error,message,url}` on stdout, exit 1. Machine comments are **submitted-only**, including
replies/completion and explicit empty approvals. An absent review returns HTTP 200 with
`review_exists:false,ready:false,comments:[]` after repository/machine authorization. URL
operation resolves and opens a review; comments reads don't create one. No journal,
submission sequence, cursor, consumption file or exactly-once guarantee.

While the service is still cloning the repository (or fetching a commit it needs), it
answers HTTP 503 `preparing` with `retry_after_seconds`. The `url` operation retries it,
sleeping `retry_after_seconds` (capped at 30) between attempts, for up to 240 seconds in
total; each attempt still uses the request budget, cut short at that deadline. If the
repository still isn't ready, it returns exit 1 with
`{"error":"review_preparing","message":"Repository is still being cloned; retry in N seconds","url":...,"retry_after_seconds":N}`.
Run `url` again later; nothing was created. `comments`, `reply` and `resolve` make a single
attempt and return that same `review_preparing` result instead of retrying.

`reply` reads 1..16384 UTF-8 bytes from stdin. Mutations need current retention generation
and thread `version`, not `content_version`. On conflict/expiry/ambiguous transport
failure, refetch before deciding whether to retry: mutations aren't blindly replayed.
Reply/resolve scopes don't imply read scope. Service rejects attempts to mutate an
unsubmitted comment; clients cannot edit or submit human feedback.

## Waiter and YAML tools

`wait_for_pr_stable` retains `on_user_message: terminate` and JSONL progress. Existing
GitHub checks/quiet-period/stall/closed/merged exits are unchanged when no service base is
configured. Configured review polling runs before the no-PR gate and before GitHub terminal
success in that loop. Pass delivery's exact pushed SHA as `expected_sha`; if absent the
waiter resolves the pushed branch once through GitHub and reports its pinned SHA. A later
PR head is checked separately by the original GitHub stability logic; it never replaces
the review target. Direct `pr_url` calls infer base repository id/name, head repository,
branch, OID and base via GitHub REST. Cross-repository/fork review channels fail explicitly;
v1 doesn't compare forks. GitHub-only waits keep existing fork behavior.

Template arguments: original `pr_url`, `repo`, `branch`, `head_owner`, `base`, plus
`expected_sha` and optional `max_wait_seconds`. Executable flags:
`--pr-url`, `--repo`, `--branch`, `--head-owner`, `--base`, `--expected-sha`,
`--review-base-url`, `--max-wait-seconds`. Existing uppercase argument environment variables
still work; `EXPECTED_SHA` and `HARNX_WAIT_PR_MAX_WAIT_SECONDS` are their new equivalents.
Existing `HARNX_WAIT_PR_{POLL,STALL,SETTLE}_SECONDS` and `HARNX_WAIT_PR_MAX_ERRORS` retain
GitHub behavior. Channel request failures use **three consecutive attempts**, with the
normal poll interval (default 60 seconds) between attempts. A successful channel poll
resets its retry budget. Exhaustion returns exit 1, `review_channel_unavailable`, last
known GitHub state/head and review link, even when GitHub became closed/merged meanwhile.
Output-too-large is an immediate explicit size failure, not a transient outage or approval.

Results:
- `REVIEW_SUBMITTED`, `reason=review_submitted`, `source=harnx-review`, canonical repo,
  pinned `head_sha`, URL and `review=<JSON>`. This means current feedback/approval, not
  stable PR, proof of delivery or consumption. Fix, push a new commit, wait on its SHA.
- `PR_STABLE` with existing GitHub reasons/counts, only after a healthy configured poll.
- `PR_PENDING`, `reason=max_wait_exceeded`, `state=pending`, exit **2** on overall expiry.
  Overall deadline covers setup, sleeps and **in-flight HTTP and gh processes**. Rerun
  against the same SHA. Deadline expiry never reports stability.
- Explicit channel/unsupported/size error, exit 1. Don't treat it as `ready:false`.

Tools `bash_review_url`, `bash_review_comments`, `bash_review_reply`, `bash_review_resolve`
are thin YAML wrappers over the helper, available to Atlas/Sisyphus. Reply tool `body`
travels as an environment binding into stdin, not shell interpolation. No new native
MCP/NATS tool registration or gateway changes.

Template sandbox read grants cover the three script paths and fixed credential directory;
no optional unset path expansion. Overrides outside that directory require an explicit
server/template read grant. Top-level `env_passthrough` forwards named configuration
**only to these templates**, in sandbox and `--no-sandbox` modes. Only the waiter inherits
`GH_TOKEN`/`GITHUB_TOKEN`; HTTP helper wrappers need only review client configuration.
Unset optional variables stay absent. Existing `sandbox.env` remains sandbox-only.

Both shipped coding/Pantheon generic bash servers leave raw GitHub/review credentials
out of their global child environment. Ordinary `bash_exec`/`bash_spawn` retain proxy-bound
GitHub auth, not reusable tokens. Custom servers loading these templates need no global
`--env` credential flags. Do not add tokens to server-wide `--env`,
`HARNX_BASH_ENV_PASSTHROUGH` or `.env.bash` to authenticate a template. Sandbox launchers
receive allowed values via their environment, never token-valued arguments.

This is scoped forwarding, not a separate client UID or secret broker. `--no-sandbox`
disables filesystem/process confinement; same-UID commands or broad read grants may still
access host credentials or mounted files. Use a separate client container/UID when those
commands are untrusted.

## Cloud built-in bash route (deployment prerequisite)

Kubernetes sandbox gateway exports built-in bash tools, **not YAML templates**. The
external sandbox image/mounts must install these three files at `/opt/harnx-review-client/`
and make the waiter executable:

```text
/opt/harnx-review-client/wait-for-pr-stable.sh
/opt/harnx-review-client/wait-review-channel.sh
/opt/harnx-review-client/harnx-review-client.py
/run/secrets/harnx-review/{token,client.pem,client.key,ca.pem}
```

This executable route cannot use template `env_passthrough`. Supply the non-secret base
URL and credential **file paths** to that built-in call via per-call `env` bindings (or a
dedicated client-only server environment). Mount only its scoped machine credentials.
Do not forward raw `HARNX_REVIEW_TOKEN`, `GH_TOKEN` or `GITHUB_TOKEN` globally on a generic
bash server. The waiter also needs its own authenticated `gh` route when it queries GitHub;
provide a dedicated proxy/client credential setup rather than exposing a host token to
unrelated shell calls. Invoke through `bash_exec`:

```sh
/opt/harnx-review-client/wait-for-pr-stable.sh --max-wait-seconds 300 \
  --repo owner/repo --branch feature/name --expected-sha "$pushed_sha" \
  --review-base-url "$HARNX_REVIEW_BASE_URL"
```

Set outer `timeout_secs` above 300 to let the executable return its explicit pending
result. Built-in bash ignores new user messages and doesn't render JSONL progress. It
prints plain status/results; cancel manually with the owning invocation's cancellation
or background `spawn` + `terminate` when needed. No automatic interruption/progress parity
is promised, and core bash/gateway lifecycle hasn't changed. Don't set
`HARNX_TOOL_PROTOCOL=jsonl` manually on this route.

These paths are new deployment choices, **not present in current external sandbox images
by implication**. Image build, read-only secret mounts, UID/read permissions, private
mTLS ingress, DNS/egress/network policy and production rollout belong to operators/T6.
No deployment is performed or claimed by this package.

## Output bounds and fixtures

Wire response and rendered helper JSON are independently capped at 64 KiB. Overflow
returns `review_output_too_large` + link, never truncated feedback or false no-feedback.
The waiter keeps feedback out of progress messages. Template result cap is 128 KiB;
waiter defaults to last 100 lines so long polling doesn't displace its final feedback.
Built-in exec defaults to 128 KiB per stream, but request `on_overflow: head_tail` and
sufficient byte/line limits when capturing this plain result. A smaller caller cap (or
outer script tool cap) can visibly truncate any tool response; increase it and reread.
No consumption state advances when capture is cut.

Offline fixture commands, after building `harnx-bash-tools` and `harnx-sandbox-exec`:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 packages/pantheon/scripts/test_harnx_review_client.py -v
PYTHONDONTWRITEBYTECODE=1 python3 packages/pantheon/scripts/test_review_tool_routes.py -v
cargo nextest run -p harnx-bash-tools -E 'test(/pr_waiter|review_waiter|review_client/)' --test-threads 4
cargo nextest run -p harnx-review -E 'test(/^nats_reviews::client::/)' --test-threads 4
```

Python tests include real TLS requiring client cert/key/CA, no redirects/cookies, header
stdin/argv inspection, actual held connections through request/overall expiry, CLI YAML
invocation, env modes, secret read denial, captured near-64KiB response and smaller-cap
repeat reads. Sandbox and exact `/opt` + `/run` mount fixtures probe actual namespace
capability and explicitly skip only when unavailable; run outside a restrictive outer
sandbox to execute them. Native Rust tests cover shipped-template user-message reaping /
live progress and built-in no-parity/held-request pending. Shared two-replica review fixture
runs the real helper/waiter against NATS, browser Submit, bot reply/completion and empty
approval. T5 can reuse `tests/it/nats_reviews/{fixture,client}.rs`; browser asset/worker and
production prefix-proxy/image smoke remain T5/T6 responsibilities.
