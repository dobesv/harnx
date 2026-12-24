# harnx-review: click through to open the pull request after approval

Let reviewers of a pushed GitHub branch click through to GitHub's compare / open-pull-request page after approving.

Issue: https://github.com/dobesv/harnx/issues/3703

## Summary
Reviewers of a pushed GitHub branch should be able to click through to GitHub's "compare and open pull request" page, especially right after approving. The backend already builds that URL (`comparison.pr.open_url`) and the header already has an "Open PR" button, but the user has never seen it. Agents call `reviews_link` with a 40-hex commit id as `head` instead of the branch name. Given a commit id, the backend omits the head branch label, so no PR link is ever computed.

This plan:
1. Infers the head branch on the server when the review was linked by commit id and exactly one non-default remote branch points at that commit. Old links and agents that still pass commit ids then get the PR link too.
2. Updates the `reviews_link` tool description and the Pantheon prompt so agents pass the pushed branch name.
3. Adds the PR link to the approval area (`SubmitBar`) once the current reviewer's empty approval is saved.

## Context

### Goals and Non-Goals
Goals:
- **G1 (server inference).** For a pushed-commit review (`target.kind` `commit` or `local_commit`, not worktree, not plan) whose head is a 40-hex commit id with no `head_label`, `/api/compare` infers the head branch. It does so only when exactly one `refs/remotes/origin/*` branch tip in the review's cache equals the pinned `head_sha`, excluding symbolic refs (`origin/HEAD`), the base branch label and `repository.default_branch`. The inferred name becomes `Comparison.branches.head`, and PR lookup and `open_url` work exactly as if the branch name had been passed.
  - Example: a review linked as `compare/<main-sha>...240a3a5…?base_label=main` where `origin/dobesv/review-open-pr` points at `240a3a5…`. The header pill shows `main ... dobesv/review-open-pr`, and the header shows "Open PR" (or "PR #n (state)" if a PR exists).
  - Two branches pointing at the commit, or no branch: no inference. The pill shows the short SHA and there's no PR action, as today.
  - Only the default branch points at the commit (e.g. reviewing a commit already on main): no inference.
  - The branch later moves past the pinned commit: the tip no longer matches, so there's no inference and no PR action. "Branch moved past pin" isn't shown in that case either, because no branch is known. That's acceptable.
- **G2 (agent guidance).** The `reviews_link` `head` parameter description and `packages/pantheon/agents/shared/review-feedback-reviews.md` tell agents to pass the pushed branch name, which is what enables the PR link, and to omit `base` unless the PR targets a non-default branch, in which case they pass its branch name.
- **G3 (approval area link).** In `SubmitBar`, for non-plan targets with a loaded `comparison`, once the current reviewer's approval is saved on the server (`readiness.isReadyOnServer && readiness.serverSelected.length === 0`), show the PR action next to the submit button:
  The precedence is the header's `PrActionLink`, evaluated in this order:
  - Worktree target: nothing, regardless of payload.
  - `pr.pull_request` set: secondary link `PR #<n> (<state>)` to `pull_request.url`.
  - Otherwise, `pr.open_url` set: primary link **Open pull request** to `open_url`.
  - Otherwise, `pr.unavailable`: nothing in the submit bar (stop here; the header keeps its "PR status unavailable" badge).
  - Otherwise, `local_commit` target: nothing.
  - Otherwise, `branches.head` set and `!branches.remote_head_matches_pin`: the existing muted badge "Branch moved past pin".
  - Otherwise nothing.
  - Links open in a new tab (`target="_blank" rel="noopener noreferrer"`).
  - Nothing is shown before approval, when the reviewer is ready with comments selected, for plan reviews, or for worktree reviews.

Non-goals:
- No inference for the base side. A link created with an explicit commit-id `base` and no `base_label` still gets no PR link. Agents in practice omit `base` (observed links carry `base_label=main`), and G2 tells them to keep doing so.
- No change to how an earlier closed or merged PR for the same branch name suppresses "Open PR" (`state=all&per_page=1` in `pull_requests.rs`).
- No new GitHub API calls, no PR creation through the API, no PR state stored in `ReviewDoc`, no non-GitHub or fork support, no config switch, and no polling to refresh PR state after submit.
- No change to the link URL format produced by `reviews_link`. Inference happens when the review page is loaded.

### Repository Knowledge
Baseline: HEAD `795df48dd` (default branch).
- **PR links (backend):** `crates/harnx-review/src/github/pull_requests.rs` (`Github::pr_links`) builds `https://github.com/<o>/<r>/compare/<base>...<head>?expand=1`. It requires both `base` and `head` labels and returns `PrLinks::default()` otherwise. `open_url` is set only when no PR exists for head/base and `remote_head_matches_pin` is true. Added in #3449 (`e1bb69432`) and #3503 (`95eebc322`).
- **Branch context:** `Service::branch_context` in `crates/harnx-review/src/service/comparison.rs` derives `base`/`head` from `request.base_label`/`head_label` or from non-OID refs. It computes `remote_head_matches_pin` with `self.git.resolve(&handle.path, "refs/remotes/origin/{head}")` when `snapshot.worktree.is_none()`. The result feeds `github.pr_links` and `snapshot_url`.
- **Ref listing:** `Git` (`crates/harnx-review/src/git.rs`) has `run(repo, args, token, disk_guard) -> Output` and `resolve(path, reference)`. `Cache::prune_tracking` (`src/cache/heads.rs`) runs `git for-each-ref --format=%(refname)%09%(symref) refs/remotes/origin/` and skips symbolic refs.
- **Link creation:** `crates/harnx-review/src/service/link.rs` (`pin_from_github`, `branch_or_commit`) sets `head_label` only when `head` isn't a 40-hex id (`model/validation.rs::is_oid`). The test `commit_ids_resolve_and_omit_branch_labels` (`tests/it/link.rs`) encodes that and stays valid.
- **Tool description:** `crates/harnx-review/src/tools/specs.rs` (`all()` JSON schema for `reviews_link`).
- **Prompt:** `packages/pantheon/agents/shared/review-feedback-reviews.md` is the only prompt explaining `reviews_link`, rendered into `atlas.md` and `sisyphus.md`. `packages/pantheon/README.md` also describes `reviews_link`.
- **Evidence of the bug:** `crates/harnx-tui/src/markdown_render.rs` quotes a real agent link with `base_label=main` and no `head_label`. Git history (#3508, #3510, #3531, #3543) shows no deliberate choice to use commit ids.
- **Frontend:** `PrActionLink` in `review-web/src/components/HeaderBar.tsx` gives the precedence pull_request -> open_url -> unavailable -> (local target: nothing) -> moved-past-pin badge. `SubmitBar` (`review-web/src/components/SubmitBar.tsx`) takes no `comparison` prop; mounted in `App.tsx` and `PlanWorkspace.tsx`. Approval state comes from `getAuthorReadiness()` (`review-web/src/lib/reviewState.ts`).
- **Styling:** plain CSS tokens `--rv-*` and classes `.rv-btn`, `.rv-btn-primary`, `.rv-btn-secondary`, `.rv-badge-muted`, `.rv-submit-controls` in `review-web/src/styles/review.css`.
- **Parallel work:** #3564 (open) changes SubmitBar/HeaderBar stickiness. #3462 (open, `/api/compare` CSRF follow-ups) is unrelated.

### Decisions and Design
- **Option B:** agent guidance (G2) plus server-side inference for commit-id heads (G1), and add the PR link to the approval area once approved (G3).
- **Inference runs at `/api/compare` time inside `branch_context`, not at link time.** Refreshed tracking refs are only available there, and doing it there covers links created before this change.
- **Unique match only, excluding the default and base branches.** When a branch is inferred, set `head` to the inferred name and `remote_head_matches_pin = true` directly from that single enumeration read, without a second `resolve`.
- **Use the refs already in the cache, with no forced refresh and no new GitHub call.** If ref enumeration fails, log and continue without inference so the compare still succeeds with the pinned diff.
- **Inferred labels are written into `Comparison.url`.** A copied permalink carries the inferred `head_label`. The original `reviews_link` URL is unchanged.
- **Inference applies only when no `head_label` came in the request, `request.head` is a 40-hex id, and `snapshot.worktree.is_none()`.**
- **Shared PR action logic in the frontend.** Extract the decision from `PrActionLink` into one helper or component used by both HeaderBar and SubmitBar. Header keeps "Open PR" (secondary); SubmitBar uses "Open pull request" (`rv-btn-primary` for `open_url`, `rv-btn-secondary` for an existing PR).
- **`SubmitBar` gets an optional `comparison` prop.** `App.tsx` passes it and `PlanWorkspace.tsx` doesn't. The frontend never constructs GitHub URLs.

Mockup: [Open pull request after approval: header and approval-area states](visual-a01c883466516f66934b33ae477429b61ba79ea7d22a261349998f9edda72f21.html).

## Prerequisites
None. No open decisions.

## Tasks

### PR 1: Infer the head branch for commit-id reviews and tell agents to pass branch names
Delivers G1 and G2. After it merges, the existing header "Open PR" / "PR #n" action appears for commit-id links. The approval-area link comes in PR 2.

- [x] **T1: Server-side head branch inference in `branch_context`** (completed, tag: `pr-1`)
  - Files: `crates/harnx-review/src/service/comparison.rs`, `crates/harnx-review/src/model.rs`, `crates/harnx-review/src/model/validation.rs`, `crates/harnx-review/src/cache.rs`, `crates/harnx-review/src/cache/fetch.rs`, `crates/harnx-review/src/cache/publication.rs`, `crates/harnx-review/tests/it/head_inference.rs` (new), `crates/harnx-review/tests/it/main.rs`, `crates/harnx-review/README.md`, `.changeset/review-infer-head-branch.md` (new, `harnx: patch`).
  - Acceptance criteria: unique non-default, non-base, non-symbolic remote branch at `head_sha` infers `branches.head`, `remote_head_matches_pin = true`, `pr.open_url` (or `pr.pull_request`), and `head_label` in `Comparison.url`. Ambiguous, default, base, symbolic, moved, invalid-label, and enumeration-failure cases skip inference. Explicit `head_label`, branch-name head, worktree, `diverged_slash_default_sha_and_file_kinds`, and `commit_ids_resolve_and_omit_branch_labels` remain intact.

- [x] **T2: Agent guidance to pass the pushed branch name** (completed, tag: `pr-1`)
  - Files: `crates/harnx-review/src/tools/specs.rs`, `packages/pantheon/agents/shared/review-feedback-reviews.md`, `packages/pantheon/README.md`, `.changeset/pantheon-review-link-branch.md` (new, `pantheon: patch`).
  - Acceptance criteria: `reviews_link` JSON schema `head` and `base` descriptions in `all()`, the shared prompt fragment rendered into Atlas and Sisyphus, and `packages/pantheon/README.md` instruct agents to pass the pushed branch name as `head` and omit `base` for the default branch.

### PR 2: Show the PR link in the approval area after approval
Delivers G3. Independent of PR 1 at the code level, but only useful once PR 1 makes `open_url` appear for commit-id links.

- [ ] **T3: Shared PR action plus SubmitBar link** (pending, tag: `pr-2`)
  - Start only after PR 1 merges.
  - Files: `review-web/src/components/HeaderBar.tsx`, new shared PR action module, `review-web/src/components/SubmitBar.tsx`, `review-web/src/App.tsx`, Vitest specs, `.changeset/review-open-pr-after-approval.md` (new, `harnx: patch`).
  - Acceptance criteria: Vitest cases 0-7 covering app-level transitions, approved empty approval, not ready, ready with comments, existing PR, plan target, moved branch, `pr.unavailable`, worktree, and `local_commit`; existing HeaderBar tests pass unchanged.

## Success Criteria
- G1 -> T1: Rust integration tests show a commit-id-linked review gaining `branches.head` and `open_url` when exactly one non-default branch matches, and not otherwise.
- G2 -> T2: Tool schema description and rendered Atlas/Sisyphus prompt fragment instruct agents to pass the branch name.
- G3 -> T3: Vitest cases 0-7 pass, and header behavior is unchanged.
- End to end (after both PRs deploy): an agent-created review link for a pushed branch shows the branch name in the header pill; after approving with 0 comments, "Open pull request" opens GitHub's compare page in a new tab.

## Decisions and learnings

### Decision record (2026-12-24)
- Issue: `dobesv/harnx#3703`.
- User observation: the header Open PR button was never seen because review links used commit ranges.
- User decision: option B — agent guidance to pass the branch name plus server-side inference of the head branch for commit-id links (unique non-default remote branch tip match at `/api/compare` time).
- User decision: also show the PR link in the approval area (`SubmitBar`) once the reviewer has approved (ready with 0 selected).
- Agent choices: no base-side inference; closed-PR suppression unchanged; the submit bar shows PR #n / Open pull request / Branch moved past pin, but not "PR status unavailable"; shared frontend precedence logic; two PRs (backend+guidance, then frontend).

### Repository conventions and reconnaissance
- Rust workspace with Tokio I/O and NATS; use `cargo xtask test` or `cargo nextest run` (never `cargo test`), Conventional Commits, and separate changesets (`harnx: patch` vs `pantheon: patch`). Skip tests that pin prompt prose.
- `Github::pr_links` queries `GET /repos/{owner}/{name}/pulls?state=all&head={owner}:{head}&base={base}&per_page=1` and requires both `base` and `head` labels. `open_url` is set only when no PR exists and `remote_head_matches_pin` is true. Any closed/merged PR suppresses `open_url`.
- `ReviewDoc` does not store `branches`, `base_sha`, `remote_url`, or `pr`; `/api/compare` returns them per request. Approval is a submitted readiness with empty `selected`.
- Non-GitHub remotes and forks are unsupported (`harnx-review` is GitHub-only and same-repo only). Plan reviews have no `repository` or `comparison`. Worktree forces `remote_head_matches_pin: false`. Reopened snapshot URLs use a synthetic comparison with `open_url: null`.
- `reviews_link` (`src/tools/specs.rs`) historically dropped `tag` when moving to API-only pinning (`5bc4934d2`), and prompts never instructed agents to pass the branch name instead of `head_sha`.
- `diverged_slash_default_sha_and_file_kinds` passes an explicit SHA `base` with no `base_label`, so under head-only inference `branches.base` stays `None` and `sha.pr.open_url.is_none()` still holds.

### T1 implementation learnings
- `branch_context` computes `(head, remote_head_matches_pin)` in a single `match inferred` so `BranchContext` is constructed once (satisfying rustqual BP-009).
- `inferred_head` runs one `git for-each-ref --points-at=<head_sha> --format=%(refname)%09%(symref) refs/remotes/origin/` on `handle.path` through `Git::run`, excluding the base label and `snapshot.repo.default_branch`.
- `unique_branch` skips symrefs and returns a branch only when exactly one remains. On `Err` it logs with `eprintln!` and returns `None` so failed or non-UTF-8 listings never fail the compare.
- Integration tests live in `crates/harnx-review/tests/it/head_inference.rs` (registered in `tests/it/main.rs`) to keep `tests/it/service.rs` within rustqual `srp_module` limits.
- Workspace build in the sandbox needed `PROTOC=/usr/bin/protoc`.
- Unrelated load flakes seen during full `cargo xtask test` (`interrupt_e2e::interrupt_cmd_raw_mode_ctrlc`, `openai_responses_e2e::reasoning_replay_round_trips`, `nats_reviews::events::stream_rechecks_repository_revocation_and_shutdown_closes_active_bodies`) each passed alone; full `--no-fail-fast` run of the affected set passed 7375/7375.

### T2 learnings and verification
- `harnx validate` needed `XDG_STATE_HOME=/tmp/hx-state` in the sandbox due to read-only log path.
- No existing test or snapshot pinned the `reviews_link` schema descriptions.
- `docs/deployment/review.md:1104` already says head/base are branch names or commit ids; left unchanged.
- `sisyphus.md` and `atlas.md` both include `shared/review-feedback-reviews.md` when `reviews_link` is in `tools`; `harnx validate --package packages/pantheon --tools skip` passed (`102 files checked, 0 errors, 0 warnings, 54 agent test cases`).
- T2 checks passed: `harnx validate`, `cargo nextest run -p harnx-review` (465/465 before T1 review fixes), `cargo fmt --check -p harnx-review`, and `python3 scripts/check_changesets.py`.

### PR 1 review fixes
- Added `model::validate_branch_label` (shared with `CompareRequest::validate`). `unique_branch` counts every non-symbolic, non-excluded tracking ref, then drops inference if the unique candidate fails label validation. Invalid names count toward ambiguity so `WORKTREE` + `topic/a` on one commit infers nothing. Added unit test `a_name_the_compare_api_rejects_as_a_label_is_never_inferred` and integration checks for `WORKTREE` and 40-hex names.
- First test in `head_inference.rs` asserts an explicit `head_label=other/label` is kept.
- Consolidated `TRACKING` into a single `pub(crate) const TRACKING` in `cache/publication.rs`, re-exported from `cache.rs`; removed duplicate copies in `fetch.rs` and `comparison.rs`.
- Updated `crates/harnx-review/README.md` (`branches` and `pr` bullet), `review-feedback-reviews.md` and `.changeset/pantheon-review-link-branch.md` (naming the default branch), and `packages/pantheon/README.md` heading ("Pushed-branch reviews").
- Documented that `inferred_head` reads cached refs without the publish seqlock (same as `remote_head_matches_pin`).
- Post-fix checks: `cargo fmt --check`, `clippy -p harnx-review -D warnings`, `nextest -p harnx-review` 466/466, `xtask quality` 0 added/worse, `check_changesets`, and `harnx validate --package packages/pantheon --tools skip` all pass.
