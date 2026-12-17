# Remove Pantheon's bash review client: work summary

Written at delivery from the working session's conversation, the branch's commits and diff, and an independent Gemini review; no plan was written before the work.

## Goal

harnx-review now runs as a worker-managed `reviews` tool server that links a review to the calling session and delivers submitted reviews to it over NATS. A local session that asked for a review link still reached for the older bash `review_url` tool, which only works against a separately deployed review service and failed once that local service was torn down. The developer asked to remove the old bash review tools now that they aren't needed.

## What was done

- Deleted the bash `review_url`, `review_comments`, `review_reply` and `review_resolve` templates, the `harnx-review-client.py` machine client and `wait-review-channel.sh` behind them, their Python test suites, `REVIEW-CLIENT.md` and the `review-feedback-bash.md` prompt include.
- Atlas and Sisyphus no longer list the bash review tools; they render review guidance only when the `reviews` server registers `reviews_link`. Clio, quality-review, pr-watch and the Pantheon README dropped the review-channel, `expected_sha` and cloud-recipe wording.
- `wait_for_pr_stable` waits on GitHub only: the review-channel polling, `expected_sha`, `--expected-sha`, `--review-base-url` and the `HARNX_REVIEW_*` passthrough are gone. Its `--max-wait-seconds` supervisor lived inside the deleted client (`_deadline`) and moved to `scripts/wait-deadline.py`.
- harnx-review's machine HTTP API stays. Tests that drove it through the Python client now call it directly: `tests/it/nats_reviews/machine_replies.rs`, and a `/__fixture/machine` route used by the packaged Playwright test.
- The bash-tools waiter tests (`held_waiter.rs`) replace the held HTTP review server with a fake `gh` that hangs, so new-message interruption and the overall deadline are still tested with a request in flight.
- Deployment docs and the harnx-review README point agents at the `reviews` toolset; CI path filters and `.config/affected.toml` drop the deleted scripts.

## Verification

- `cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`: clean.
- `cargo xtask test`: 12,700 tests passed (12 skipped), then the 5 packages touched by later edits passed again (5,829 tests).
- Changed and added tests stressed 20 times (held-waiter tests again after later edits): all passed.
- `cargo xtask quality`: no findings added after replacing an `unsafe` process probe with the existing `wait_until_gone` helper.
- `python3 scripts/check_changesets.py`: OK.
- `wait-deadline.py` checked by hand: SIGTERM kills the child's process group, jsonl mode writes `PR_PENDING` only to stderr, the child starts with an empty blocked-signal mask, and invalid arguments exit 1.
- Independent review by Gemini (`gemini-4-hydrogen`) of the six code files it covers; it skips tests and Markdown, so the prompt and doc edits had no independent review.

## Decisions

- **Remove the bash review tools and their client entirely rather than keep them as a fallback.** The earlier tool-server plan had kept them for compatibility; no deployment configures the review client (the staging manifests set no `HARNX_REVIEW_BASE_URL`). The developer decided. Reason given: they aren't needed now that the tool server delivers reviews.
- **Keep harnx-review's machine HTTP API.** Alternative: remove it with its only shipped client. The agent decided, to keep this change to the client side; tests now exercise the API directly.
- **Drop `expected_sha` from `wait_for_pr_stable`.** It existed only to pin the review channel. The agent decided.
- **Move the deadline supervisor into its own script instead of reimplementing it.** It kills a held `gh` and its descendants, which a plain loop check can't. The agent decided.
- **Fix the signal race Gemini found in the supervisor** (a SIGTERM between `Popen` and installing the handlers orphaned the child's process group) by blocking SIGTERM/SIGINT until the handlers exist. The race predates this change. The agent decided.
- **Don't add the extra `wait-deadline.py` tests Gemini suggested.** The agent decided, because `wait_for_pr_stable` is due to be retired.
- **Keep `wait_for_pr_stable` for now.** Alternative: retire it in favour of the `github_pr` watch. The developer decided, because the watch can't register before a pull request exists, so nothing would wake the agent when the developer opens the PR from a compare link. A pending branch watch and the waiter's removal are deferred to a follow-up.
- **Deferred: making `reviews_link` work for large repositories** (background clone and a cache shared across local instances) and relaxing harnx-review's cache-privacy ancestor check. The developer is taking the large-repository work to a separate session.

## Learnings

- `reviews_link` timed out on a large repository because each worker's review server starts with an empty per-instance cache, the first use fetches the full history of every branch head, and the comparison must finish inside the 60-second tool call. git commands also stop at 120 seconds and a failed clone is thrown away, so retries start from zero.
- The local-mode review server authenticates only through `HARNX_REVIEW_GITHUB_TOKEN_FILE`; it ignores `GITHUB_TOKEN`.
- harnx-review's cache tests fail under umask `0002`: `tempfile::tempdir()` gives a `0775` directory and the cache-privacy check rejects a group-writable ancestor. Inside Claude Code's sandbox `/tmp` is owned by `nobody`, which fails the same check. They pass with umask `022` outside the sandbox.
- `wait-for-pr-stable.sh` depended on the review client even with no review service configured, because the deadline supervisor lived in the client.
