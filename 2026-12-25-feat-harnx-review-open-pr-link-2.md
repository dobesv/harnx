# harnx-review: click through to open the pull request after approval

## Summary
Reviewers of a pushed GitHub branch should be able to click through to GitHub's "compare and open pull request" page, especially right after approving. The backend already builds that URL (`comparison.pr.open_url`) and the header already has an "Open PR" button, but the user has never seen it. Agents call `reviews_link` with a 40-hex commit id as `head` instead of the branch name. Given a commit id, the backend omits the head branch label, so no PR link is ever computed.

This plan:
1. Infers the head branch on the server when the review was linked by commit id and exactly one non-default remote branch points at that commit. Old links and agents that still pass commit ids then get the PR link too.
2. Updates the `reviews_link` tool description and the Pantheon prompt so agents pass the pushed branch name.
3. Adds the PR link to the approval area (`SubmitBar`) once the current reviewer's empty approval is saved.

## Issue
https://github.com/dobesv/harnx/issues/3703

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
- **Ref listing:** `Cache::prune_tracking` (`src/cache/heads.rs`) runs `git for-each-ref --format=%(refname)%09%(symref) refs/remotes/origin/` and skips symbolic refs. The `TRACKING` prefix constant is `refs/remotes/origin/`.
- **Link creation:** `crates/harnx-review/src/service/link.rs` (`pin_from_github`, `branch_or_commit`) sets `head_label` only when `head` isn't a 40-hex id (`model/validation.rs::is_oid`).
- **Tool description:** `crates/harnx-review/src/tools/specs.rs` (`reviews_link` schema in `all()`).
- **Prompt:** `packages/pantheon/agents/shared/review-feedback-reviews.md` is rendered into `atlas.md` and `sisyphus.md`.
- **Frontend:** `PrActionLink` in `review-web/src/components/HeaderBar.tsx` gave the precedence pull_request → open_url → unavailable → (local target: nothing) → moved-past-pin badge. `SubmitBar` (`review-web/src/components/SubmitBar.tsx`) is mounted in `App.tsx` and `PlanWorkspace.tsx`.
- **Styling:** plain CSS tokens `--rv-*` and classes `.rv-btn`, `.rv-btn-primary`, `.rv-btn-secondary`, `.rv-badge-muted`, `.rv-submit-controls` in `review-web/src/styles/review.css`.
- **Repo rules:** `review-web/AGENTS.md`, `docs/development/web.md`. Rust tests run with `cargo nextest run` / `cargo xtask test`, never `cargo test`. Changesets in `.changeset/*.md` (`harnx: patch` and `pantheon: patch`).

### Decisions and Design
User decisions (2026-12-24):
- Fix the root cause with **option B**: agent guidance (G2) **plus** server-side inference for commit-id heads (G1), so existing and future commit-id links work.
- **Also** add the PR link to the approval area, shown once the reviewer has approved (G3).

Agent choices and rationale:
- **Inference runs at `/api/compare` time inside `branch_context`, not at link time.** Refreshed tracking refs are available there, and doing it there covers links created before this change.
- **Unique match only, excluding the default and base branches.** When a branch is inferred, set `head` to the inferred name and `remote_head_matches_pin = true` directly from that single enumeration read, without a second `resolve`.
- **Use the refs already in the cache, with no forced refresh and no new GitHub call.** If ref enumeration fails, log and continue without inference.
- **Inferred labels are written into `Comparison.url`.** A copied permalink carries the inferred `head_label`, so reopening it after the branch moves shows "Branch moved past pin" rather than silently losing the branch.
- **Inference applies only when no `head_label` came in the request, `request.head` is a 40-hex id, and `snapshot.worktree.is_none()`.**
- **Shared PR action logic in the frontend.** Extract the decision from `PrActionLink` into one helper and component used by both HeaderBar and SubmitBar. The header keeps its current labels and styling ("Open PR", secondary). The submit bar uses "Open pull request" with `rv-btn-primary` for `open_url`, and `rv-btn-secondary` for an existing PR.
- **`SubmitBar` gets an optional `comparison` prop.** `App.tsx` passes it and `PlanWorkspace.tsx` doesn't.
- Keep the URL built only on the server.

Mockup: [Open pull request after approval: header and approval-area states](visual-a01c883466516f66934b33ae477429b61ba79ea7d22a261349998f9edda72f21.html).

## Prerequisites
None. No open decisions.

## Tasks

### PR 1: Infer the head branch for commit-id reviews and tell agents to pass branch names
Merged as https://github.com/dobesv/harnx/pull/3709.

- [x] **T1: Server-side head branch inference in `branch_context`** — status: `completed` (tag: `pr-1`, assignee: `pantheon/hephaestus`)
  - Body: See plan section "PR 1 / T1". Done in `crates/harnx-review/src/service/comparison.rs`, `tests/it/head_inference.rs`, `tests/it/main.rs`, `.changeset/review-infer-head-branch.md`.
  - Changes: implement G1 in `branch_context`. No change to `link.rs`, link URL format, or `pull_requests.rs`.
  - Acceptance criteria: unique non-default remote branch at `head_sha` infers `branches.head`, sets `remote_head_matches_pin = true`, populates `pr.open_url` (or `pr.pull_request`) and `head_label` in `Comparison.url`; ambiguous/default/base/symbolic/moved cases infer nothing; no second `resolve` on inference path; ref enumeration failure doesn't fail compare; explicit labels, worktree, `diverged_slash_default_sha_and_file_kinds`, and `commit_ids_resolve_and_omit_branch_labels` remain valid.

- [x] **T2: Agent guidance to pass the pushed branch name** — status: `completed` (tag: `pr-1`, assignee: `arachne`)
  - Body: See plan section "PR 1 / T2".
  - Files: `crates/harnx-review/src/tools/specs.rs`, `packages/pantheon/agents/shared/review-feedback-reviews.md`, `packages/pantheon/README.md`, `.changeset/pantheon-review-link-branch.md`.
  - Changes: instruct agents to pass the pushed branch name as `head` (not commit id) and omit `base` unless targeting a non-default branch. Update README wording to "pushed branch".

### PR 2: Show the PR link in the approval area after approval
Branch: `feat/harnx-review-open-pr-link-2`. Includes T3 plus follow-ups to #3709 review comments.

- [x] **T3: Shared PR action plus SubmitBar link** — status: `closed` (tag: `pr-2`, assignee: `iris`)
  - Body: See plan section "PR 2 / T3". Start only after PR 1 merges.
  - Files: `review-web/src/lib/prAction.ts`, `review-web/src/components/PrAction.tsx`, `review-web/src/components/HeaderBar.tsx`, `review-web/src/components/SubmitBar.tsx`, `review-web/src/App.tsx`, `review-web/src/__tests__/reviewApp.spec.tsx`, `review-web/src/__tests__/submitBar.spec.tsx`, `.changeset/review-open-pr-after-approval.md`.
  - Acceptance criteria (Vitest cases 0–8): app-level transition (feedback → saved empty approval → feedback), open PR link when approved with 0 selected, hidden when not ready or comments selected, existing PR link, hidden for plan and worktree targets, "Branch moved past pin" badge for moved remote branch, hidden for `pr.unavailable` in submit bar, header behavior unchanged.

## Success Criteria
- G1 → T1. Rust integration tests show a commit-id-linked review gaining `branches.head` and `open_url` when exactly one non-default branch matches, and not otherwise.
- G2 → T2. The tool schema description and the rendered Atlas/Sisyphus prompt fragment instruct agents to pass the branch name.
- G3 → T3. Vitest cases 0–8 pass, and the header behavior is unchanged.
- End to end (manual, after both PRs are deployed): an agent-created review link for a pushed branch shows the branch name in the header pill. After submitting an approval with 0 comments, "Open pull request" opens GitHub's compare page for that branch in a new tab.

## Decisions and learnings

### Decision record (2026-12-24)
- Issue: `dobesv/harnx#3703`.
- User observation: the header Open PR button was never seen because review links used commit ranges (agents linked by commit id).
- User decisions: option B (agent guidance plus server-side head branch inference at `/api/compare` time) and showing the PR link in `SubmitBar` once the reviewer approves (ready with 0 selected).
- Agent choices: no base-side inference; closed-PR suppression unchanged; submit bar shows `PR #n` / `Open pull request` / `Branch moved past pin`, not "PR status unavailable"; shared frontend precedence logic; two PRs (backend+guidance, then frontend).

### Repository conventions and reconnaissance
- Root `AGENTS.md`: Rust workspace with Tokio I/O and NATS; `anyhow::Result`/`anyhow::bail!`; MIT OR Apache-2.0 headers; changesets required for user-visible changes; never edit released `CHANGELOG.md` entries; run `cargo xtask test` or `cargo nextest run` (never `cargo test`); frontend checks from `review-web/`.
- `Github::pr_links` (`crates/harnx-review/src/github/pull_requests.rs`) calls `GET /repos/{owner}/{name}/pulls?state=all&head={owner}:{head}&base={base}&per_page=1`, requires both `base` and `head` labels, and returns `open_url` only when no PR exists and `remote_head_matches_pin` is true. On API error or repo-id mismatch it returns `unavailable: true`.
- `diverged_slash_default_sha_and_file_kinds` passes a SHA `base` with `base_label: None`; under head-only inference `branches.base` stays `None` so `open_url` remains `None`.
- Approval is represented as submitting readiness with an empty `selected` array (`ReviewDoc.reviewers[github_user_id] = ReviewerReady { author, selected }`).
- Real-world evidence in `crates/harnx-tui/src/markdown_render.rs` showed agents creating links without `head_label`. Git history (#3449, #3508, #3510, #3530, #3531, #3543) showed no deliberate intent to omit branch labels.
- `SubmitBar.tsx` uses custom `--rv-*` CSS tokens and `.rv-btn`/`.rv-badge`/`.rv-submit-*` classes in `review-web/src/styles/review.css`.
- `harnx-review` is GitHub-only and same-repo only for PR lookups. Plan reviews have no repository or comparison.
- `harnx validate` in sandbox needs `XDG_STATE_HOME=/tmp/hx-state` due to read-only log path.

### T1 implementation notes
- `branch_context` in `crates/harnx-review/src/service/comparison.rs` calls `inferred_head` when `request.head_label.is_none() && is_oid(&request.head) && snapshot.worktree.is_none()`.
- `inferred_head` runs one `git for-each-ref --points-at=<head_sha> --format=%(refname)%09%(symref) refs/remotes/origin/` through `Git::run`, excluding base label and `default_branch`.
- `unique_branch` skips symrefs and returns a branch only when exactly one remains; logs errors with `eprintln!` and returns `None` so failed listings never fail the compare.
- Integration tests were placed in `crates/harnx-review/tests/it/head_inference.rs` (registered in `tests/it/main.rs`) to avoid growing `service.rs` past the `srp_module` quality limit. `BranchContext` is constructed once to satisfy BP-009.
- Build on this host used `PROTOC=/usr/bin/protoc`.
- Load flakes seen in full `cargo xtask test` (`interrupt_e2e::interrupt_cmd_raw_mode_ctrlc`, `openai_responses_e2e::reasoning_replay_round_trips`, `nats_reviews::events::stream_rechecks_repository_revocation_and_shutdown_closes_active_bodies`) passed individually and in a full `--no-fail-fast` run (7375/7375).

### T2 implementation and verification
- Updated `reviews_link` JSON schema `head`/`base` descriptions in `crates/harnx-review/src/tools/specs.rs`, `packages/pantheon/agents/shared/review-feedback-reviews.md` (included by `atlas.md` and `sisyphus.md`), `packages/pantheon/README.md` (`pushed branch`), and `.changeset/pantheon-review-link-branch.md`.
- No existing tests or snapshots pinned the schema descriptions.
- `harnx validate --package packages/pantheon --tools skip` passed (102 files, 0 errors/warnings, 54 agent test cases). `cargo nextest run -p harnx-review` passed (465/465), `cargo fmt --check` and `check_changesets.py` passed.

### PR 1 review fixes and delivery (#3709)
- Added shared `model::validate_branch_label` (used by `CompareRequest::validate` and `unique_branch`); invalid names count toward ambiguity so `WORKTREE` + `topic/a` on one commit infers nothing.
- Consolidated `cache::TRACKING` in `publication.rs` (re-exported from `cache.rs`).
- Verified explicit `head_label=other/label` is preserved; updated `harnx-review` README, Pantheon README heading (`Pushed-branch reviews`), prompt/changeset wording, and `inferred_head` doc comments.
- Checks passed: fmt, clippy `-D warnings`, nextest 466/466, `xtask quality`, `check_changesets.py`, `harnx validate`.
- PR 1 delivered on `dobesv/harnx-review-ability-to-click-through-to-open-th` (`b57e5fb17` on `main` `d25df1608`) and merged 2026-12-25 as https://github.com/dobesv/harnx/pull/3709 (macOS CI job never got a runner; not a code failure).

### #3709 follow-ups on PR 2
- Qualified `.changeset/review-infer-head-branch.md` to separate head inference from the requirement for a base branch label.
- Updated `packages/pantheon/agents/shared/review-feedback-reviews.md` and `.changeset/pantheon-review-link-branch.md` so agents compare `head_sha` returned by `reviews_link` with Clio's reported `head_sha` before sharing the URL, stopping to reconcile on mismatch.
- Increased `head_inference.rs` negative test's `fetch_interval` to 300s with a comment explaining why (avoiding default 30s expiry triggering a refetch mid-test).
- Verified with targeted nextest (2/2) and 20-iteration stress run (20/20), `cargo fmt --check`, `check_changesets.py`, Pantheon validation (102 files, 0 errors/warnings), and `git diff --check`.

### T3 implementation and review fixes
- Added `review-web/src/lib/prAction.ts` exporting `PrActionState` and `resolvePrAction(comparison)` preserving the original `HeaderBar` precedence (`pull_request` → `open` → `unavailable` → `worktree || local_commit` → `branch_moved` → `null`). Dropped the dead `plan` check from `resolvePrAction`.
- Added `review-web/src/components/PrAction.tsx` with `PrActionPlacement`, `PrActionProps`, and `PrAction`; links use `target="_blank" rel="noopener noreferrer"`.
- Updated `HeaderBar.tsx` to render `<PrAction comparison={comparison} placement="header" />` and removed private `PrActionLink`.
- Updated `SubmitBar.tsx` with optional `comparison` prop and plan/worktree exclusion (`effectiveTargetKind = target?.kind ?? comparison?.target.kind`). When a submit-bar PR link or moved-branch badge appears beside a saved empty approval matching local selection, the "Already ready (0)" button dims to `rv-btn-secondary` while staying enabled and clickable; otherwise it stays `rv-btn-primary`.
- Updated `App.tsx` to pass `comparison={visibleComparison}` to `<SubmitBar>`; `PlanWorkspace.tsx` untouched.
- Updated `reviewApp.spec.tsx` (case 0) and added `submitBar.spec.tsx` (11 tests), covering `rel="noopener noreferrer"`, button styles, case 1b (saved empty approval + local selection), case 5 (plan target), case 7b (worktree payloads), and case 8 (header `PrAction` for labelled worktree comparisons).
- Added `.changeset/review-open-pr-after-approval.md` (`harnx: patch`).
- Correction noted during review: the backend still calls `github.pr_links` for labelled worktree comparisons (`comparison.rs`), forcing `remote_head_matches_pin = false` for worktrees, so `pull_request` or `unavailable` can be returned for them. Keeping `pull_request` → `open` → `unavailable` ahead of `worktree` in `resolvePrAction` preserves header behavior while `SubmitBar` excludes worktree and plan targets.
- Checks passed: `tsc -b`, `oxlint` (0 warnings/errors, 47 files), `vitest run` (14/14 files, 203/203 tests), `vite build`, `check_changesets.py`, Playwright Chromium visual checks (light/dark, 1120px/390px), and packaged e2e (17 tests).
