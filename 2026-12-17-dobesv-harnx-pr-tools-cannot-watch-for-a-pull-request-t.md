# PR watch targets branch instead of PR number

> Let watch_pull_request watch a branch before a PR exists, bind to the PR when opened, and stop with a message on close/merge.

- **Issue:** https://github.com/dobesv/harnx/issues/3529 (design origin: #3489)
- **Branch:** `dobesv/harnx-pr-tools-cannot-watch-for-a-pull-request-t`
- **Plan ID:** `cid:plan:pantheon%2Fdaedalus/ayODYQ/pr-watch-by-branch`

## Summary

Today `github_pr_watch_pull_request` only works once a pull request is open: registering with `repo` + `branch` looks up the branch's open PR immediately and fails with `no_open_pr` if there isn't one. Agents that push a branch and hand the user a compare link can't register a watch until the user opens the PR, so the Pantheon prompts fall back to the blocking `bash_wait_for_pr_stable`. This change makes a branch registration succeed with no open PR. The watch waits, binds to the PR when one is opened on that branch, reports its activity as it does today, and stops (telling the agent) when that PR is closed or merged. Sisyphus and Atlas (via `shared/pr-watch.md` and `shared/quality-review.md`) are the consumers.

## Context

### Goals and Non-Goals
Goals:
- **R1** `watch_pull_request` with `repo` + `branch` succeeds when no open PR exists on that branch, storing a watch in a "waiting for PR" state and replying `status: "waiting_for_pr"` with `expires_at` and `next_poll_at`.
- **R2** A waiting watch is polled for open PRs on the branch. When exactly one is found, the watch binds to it and delivers one "pull request opened" message to the session that includes all activity on the PR so far; afterwards the watch behaves exactly like today's PR watch.
- **R3** When a bound watch's PR is closed or merged, the watch delivers the final batch (as today) whose text states clearly that the watch has stopped and that the agent can register a new watch if it pushes the branch again for a new PR. The watch record is then deleted.
- **R4** Forks: branch registration accepts an optional `head_owner` (defaults to the repo owner; the existing `fork:branch` form keeps working) and an optional `base` filter.
- **R5** Waiting watches appear in `list_pull_request_watches` and can be removed by `unwatch_pull_request` using the same branch arguments, without a GitHub call.
- **R6** Best effort: when a session registers the same PR both by branch and by `pr_url`/`number` (in sequence), it keeps a single watch and message stream. Concurrent registrations racing each other or a poller bind may still produce two streams; that is a documented known limit, not a guarantee.
- **R7** Pantheon prompts register by branch right after pushing, whether or not the PR exists yet; docs and a changeset describe the new behavior.

Non-goals:
- Not removing `pr_url` / `repo`+`number` inputs.
- Not changing how the other 11 `github_pr_*` read/write/artifact tools resolve `branch` (still "the single open PR").
- No server-side default branch: the tool server runs as a Kubernetes Deployment with no checkout, so the caller always passes `branch`.
- No webhooks, GraphQL, new configuration variables or new polling intervals.
- No "go back to waiting" after close/merge.
- Expiry and explicit unwatch keep sending no message, as today.

### Decisions and Design
Flow diagram: [Branch PR watch lifecycle](visual-9dd4ef698e91040434b339ce5ade242f744efe9fe32bffcb489a0bfb9e584ecb.html). Where the diagram and this text differ, this text wins: duplicate-stream prevention is best effort (R6), and lookup failures/retries are not drawn.

User decisions:
- Close or merge of a bound PR ends the watch with a message saying it stopped; the agent re-registers for a later PR on the same branch (R3).

Agent choices:
- **Keep `pr_url` and `repo`+`number`** as alternative inputs; branch becomes the recommended input in prompts.
- **Bind immediately when the PR already exists.** A branch registration that finds exactly one open PR binds at registration time (baseline, `status: "watching"`, `current_summary`), storing the branch target so the record lives under the branch key.
- **On binding from the waiting state, deliver everything on the PR so far** (diff against empty `Cursors::default()`, self-authored marker suppression still applies) rather than a baseline, with an opened header (`[GitHub PR watch] o/r#7: opened from o:feature-x (<url>)`). If the PR is already closed when first fetched, the normal terminal close path applies.
- **Several open PRs while waiting -> one message, then end** (listing their URLs and telling the agent to re-register with `pr_url` or `base`). At registration time it stays `several_open_prs` with nothing stored.
- **Waiting watches poll at the active interval and never go idle**; each poll is one conditional list request (`GET /repos/{o}/{r}/pulls?state=open&head={head_owner}:{branch}[&base=..]&per_page=100`, via the existing ETag cache). Waiting watches expire after the TTL like any watch (no message); re-registration renews.
- **Storage design: additive change at `RECORD_VERSION = 1`.**
  - `PrWatch` gains `branch: Option<BranchTarget>` (`#[serde(default)]`), where `BranchTarget { head_owner: String, branch: String, base: Option<String> }`. `number` becomes `Option<u64>` and `pr_url` `Option<String>`, both `#[serde(default)]`; existing stored records decode unchanged.
  - `PrWatch::key()`: if `branch` is set, `w.<storage_key>.<hex16(sha256(<branch identity>))>` using compact JSON array `["branch-watch", "<owner>/<repo>", "<head_owner lowercased>", "<branch>", <base or null>]`; otherwise today's number key unchanged. The key never changes when a branch watch binds, so binding is a single CAS update.
  - Invariant: `branch.is_none() => number.is_some()` and `number.is_some() == pr_url.is_some()`. Checked in `decode()` and `encode()`.
  - Every path that reads, re-reads or deletes a stored watch uses the record's own `key()`.
- **Target identity.** Branch registration first reads `GET /repos/{owner}/{repo}` to canonicalize owner/repo names and reject misspelled or inaccessible repos up front.
- **Renewal precedence.** Upsert for the same session incarnation preserves stored state (waiting stays waiting; bound stays bound with its cursors). A renewed waiting record sets `next_poll_at = now` so the poller checks at its next wake.
- **Registration race.** If the single open PR found by listing turns out closed when its snapshot is read, registration stores a waiting record and replies `waiting_for_pr`.
- **Bind staging.** Binding is one CAS update writing `number`, `pr_url`, `cursors`, and `PendingBatch` together before delivery (`ghpr-watch-<generation>-<batch_seq>`).
- **Rolling deploy** (documented, no reconciliation): old replicas skip branch-keyed records in `list_all` with a warning, while number-keyed watches keep working.
- **Duplicate streams, best effort (R6).** Sequential checks across the session's live watches (same `session_created_at`, `expires_at > now`) renew the existing watch on overlap; in the poller, a waiting watch finding a PR already watched live by the same session is deleted (`Superseded`) without delivering.
- **Unwatch/list (R5).** `unwatch_pull_request` with `branch` matches stored watches locally without calling GitHub (all base variants when `base` omitted), falling back to the typed open-PR lookup (preserving `head_owner`/`base`) if none match locally. `list_pull_request_watches` includes `status` (`"waiting_for_pr"` or `"watching"`), `branch`, `head_owner`, and `base`.
- **Fork handling (R4).** `WatchArgs` and `UnwatchArgs` accept optional `head_owner` and `base` (valid only with `branch`); `fork:branch` sets `head_owner` unless conflicting.
- **Close message wording (R3).** `terminal_notice` adds guidance that the watch stopped and the agent may register a new watch after pushing the branch for a new PR.
- **Known limit:** a PR opened and closed between two polls of a waiting watch is never seen.

## Tasks

- [x] **T1: Storage supports branch-targeted watches, existing consumers adapted** (`status: completed`)
  - Added `BranchTarget`, optional `branch`/`number`/`pr_url` on `PrWatch` and `Registration`, `branch_watch_key`, `Binding`, and `PrWatches::bind_checked` in `harnx-blob-store` while keeping `RECORD_VERSION = 1`.
  - Updated `PrWatches::get` and `delete_checked` plus all tool/poller re-read and delete paths to use `watch.key()`.
  - Verified: 25/25 `pr_watches` tests (17 real NATS broker tests), 202/202 `harnx-github-pr-tools` tests, fmt, clippy, and `cargo xtask quality` clean.

- [x] **T2: Poller binds waiting watches and announces stops** (`status: completed`)
  - Added `Fetcher::open_pulls` in `watch/github/fetch.rs` and `poller/waiting.rs` for waiting-state polling, active-interval rescheduling, live-watch duplicate suppression (`PollOutcome::Superseded`), `bind_checked` staging, several-open terminal notification, and updated `terminal_notice` wording.
  - Verified: 216/216 `harnx-github-pr-tools` tests (31 `nats::(poller|lifecycle)` tests), 25/25 `pr_watches` tests, 20x14 stress run, fmt, clippy, and quality clean.

- [x] **T3: Watch, unwatch and list tools handle branch targets** (`status: completed`)
  - Added `WatchTarget` parsing (`watch_target.rs`), `Fetcher::repository` canonicalization, branch registration/renewal/dedup (`tools/register/{github,records,reply}.rs`), local-first branch unwatching and list status/branch fields (`tools/manage.rs`), and schema pin (`specs/other_tools.json`).
  - Verified: 237/237 `harnx-github-pr-tools` tests (55 `nats::(tools|poller|lifecycle)` tests, end-to-end lifecycle test), 20x stress run, fmt, clippy, and quality clean.

- [x] **T4: Prompts, docs and changeset** (`status: completed`)
  - Updated `packages/pantheon/agents/shared/pr-watch.md` and `quality-review.md` to register by branch right after pushing, `crates/harnx-runtime/tests/it/agent_prompt_rendering.rs`, `docs/github-pr-tools.md`, and `.changeset/github-pr-watch-by-branch.md`.
  - Verified: full pipeline (build, fmt, clippy, `cargo xtask test` affected packages, quality gate, changeset check).

## Decisions and learnings

### Storage and key evolution (T1)
- `PrWatch` enforces the stricter invariant `branch.is_none() => number.is_some()` and `number.is_some() == pr_url.is_some()` in both `decode()` (skipped in `list_*`, errors on `get()`) and `encode()`.
- Keeping `RECORD_VERSION = 1` with `#[serde(default, skip_serializing_if = "Option::is_none")]` preserves byte-identical JSON serialization for existing number-keyed watches and lets older replicas continue serving number-keyed watches during mixed-version rollouts or rollbacks, skipping only branch-keyed records with a warning.
- `Registration` renewal (`same session_created_at`) keeps stored binding, branch, cursors, generation, `batch_seq`, and pending batch, setting `next_poll_at = registration.now` only when renewing a waiting watch.

### Poller waiting & binding behavior (T2)
- `Fetcher::open_pulls(&Tick, owner, repo, &BranchTarget)` shares the conditional `Reader` (ETag/304 + per-tick memo) and `RateLimitPolicy::begin_fetch`, returning `Fetched<Vec<OpenPull>>` so both the poller and registration tool share one typed lookup path.
- Waiting watches stay on the active polling schedule and are excluded from the idle gauge.
- Under GitHub App auto-discovery, `Fetcher::open_pulls` and `Fetcher::repository` read with `RepoContext::ByName` without calling `confirm_installation` because an empty list response carries no repository ID (`base.repo`) and an extra `GET /repos/{owner}/{repo}` per poll would match the installation lookup cost. Once bound, normal PR polls confirm the installation binding.
- Crash recovery after `bind_checked` and before delivery commit is exercised through the real bind path using a failing delivery after session append, delivering the opening batch exactly once via admission ID `ghpr-watch-<generation>-<batch_seq>`.

### Tool parsing, module limits, and quality gates (T3–T4)
- Creating a brand-new waiting watch sets `next_poll_at = now + active` (since registration just queried `open_pulls`); only a renewed waiting watch sets `next_poll_at = now`.
- Adding a `Fetched::and_then` method caused `rustqual`'s name-based method resolution to misattribute unrelated `Option::and_then` calls in other crates; renaming it to private `then_complete` kept quality checks at zero regressions.
- Splitting `tools/register.rs` into `register/{github,records,reply}.rs` and extracting `assert_branch_watch_guidance` in `agent_prompt_rendering.rs` kept module and function lengths within `rustqual` thresholds.
- Schema stability for the other 11 `github_pr_*` tools is pinned by unit test `the_other_tools_keep_their_specs` against `src/tools/specs/other_tools.json`.
- Durable knowledge from the plan was reconciled into `crates/harnx-blob-store/README.md`, `crates/harnx-blob-store/src/pr_watches/record.rs`, `docs/github-pr-tools.md`, and `crates/harnx-github-pr-tools/src/watch/github/fetch.rs`.
