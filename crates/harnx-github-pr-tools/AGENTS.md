# GitHub PR tools guidance

- Read [tool server contracts](../../docs/development/tool-servers.md),
  [NATS pitfalls](../../docs/development/nats.md), and
  [writing tests](../../docs/development/testing.md). User/operator behavior lives in
  [GitHub pull request tools](../../docs/github-pr-tools.md) and
  [deploying tool servers](../../docs/deployment/tools.md).
- Keep the webhook receiver (`src/webhook/`) trigger-only and cluster-only;
  `packages/pantheon/tool_servers/github_pr.yaml` stays polling-only. Verify
  `X-Hub-Signature-256` with `hmac::Mac::verify_slice` over the raw body
  (`src/webhook/signature.rs`), not `harnx_core::crypto::hmac_sha256` (`&str`-only,
  non-constant-time comparison).
- Never let a webhook delivery push `next_poll_at` later, fetch GitHub, mutate
  cursors or `pending`, or deliver prompts. `mark::mark_due` updates only
  `next_poll_at` to `now + settle` when `next_poll_at > due_at` and `last_error`
  is unset, rereading with `PrWatches::get` and re-matching up to 3 CAS attempts.
  A set `last_error` means `next_poll_at` is a retry or rate-limit resume time; the
  rate-limit pause lives only in the leader's memory, so moving it earlier would let
  a new leader hit GitHub before the backoff ends. Don't add a schema field for it;
  successful polls clear `last_error`.
- Leave fetching and prompt delivery to the lease-gated `Poller` (`src/poller.rs`,
  `src/poller/leader.rs`). A webhook mark landing between `poller::batch` stage and
  commit causes `PollOutcome::Conflict`, keeps `pending` staged, and replays the
  same `ghpr-watch-<gen>-<seq>` admission id on the next wake without duplicating
  the prompt (`tests/it/nats/webhook/faults.rs`).
- `PrWatches::update_checked` delegates to `harnx_nats_common::cas::update_checked`,
  whose 15 s `RECOVERY_TIMEOUT` outlasts `REQUEST_TIMEOUT` (8 s in
  `src/webhook/http.rs`): persistent KV write stalls hit the 8 s timeout (`503`)
  before `update_checked` returns `Unavailable`. `PrWatches::list_all()` returns
  `Ok(vec![])` when `harnx_pr_watches` does not exist, so tests asserting `503` or
  pre-KV `401`/`400` ordering must fail JetStream (`jetstream::with_prefix(...,
  "$NOBODY.API")` in `tests/it/nats/webhook/http.rs`) or delete the bucket between
  listing and `mark_listed`.
- Every replica serves the webhook listener while only the lease holder polls.
  `server::build_with` validates secret + credentials and binds `--webhook-addr`
  before spawning tasks (tests calling it need `#[tokio::test(flavor =
  "multi_thread")]` for `block_in_place`). `axum::serve` has no connection or
  header-read timeout; ingress and `NetworkPolicy` bound those. Test middleware
  bounds (`src/webhook/http.rs::bound`) with `tower::ServiceExt::oneshot` rather
  than loopback sockets. Use `#[tokio::test(start_paused = true)]` for the
  timeout test only: paused time jumps forward whenever the runtime idles, so a
  saturation test with stalled handlers would time them out itself. Give that
  test a long timeout through `bound(handler, timeout)` on real time instead.
