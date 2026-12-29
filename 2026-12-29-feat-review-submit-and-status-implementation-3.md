# Implement GitHub-style review submission and clear comment status in harnx-review

Implementation plan for issue #3802: 15 small pull requests, from the stored send history through agent delivery to the new submit panel.

Issue: https://github.com/dobesv/harnx/issues/3802

## Summary

Reviewers in harnx-review can't tell what has reached the agent, and submitting again or saving a comment silently withdraws earlier feedback. After this work, a submit sends everything the reviewer hasn't sent yet, with a verdict (Comment, Approve, Request changes) and an optional message. Earlier threads stay sent, and agents get explicit verdicts and only submitted text.

The approved spec (`review-comment-status-ux`) defines AC1-AC43 and user decisions D1-D14. If a task here and the spec disagree, the spec applies.

## Context

### Goals and Non-Goals

Goals: AC1-AC43, and user decisions D1-D14.

Example: Alice sends 3 threads with Request changes. She saves one comment and replies in one of the 3. The button reads "Submit review (2 threads)". She submits Comment. The agent is notified about 2 threads, told that her Request changes still stands, and told how many earlier threads are open. All 4 threads are Sent.

Failure example: Alice's submit is saved but the response is lost. She retries. The page shows the original success and the agent isn't notified again. A comment saved between attempts stays Not sent.

Non-goals: carrying comments across commits, holding back single comments, a sticky submit bar (#3564), showing agent link or delivery status, delivery retries, an event-sourcing layer, full text-revision history, a second storage bucket, generated TypeScript types, and changing how `feedback_changed` restarts paging.

### Repository Knowledge

Checked at `82d7b7121` (Rust paths under `crates/harnx-review/src/`):

- **Stored model.** `reviews/model.rs` has `ReviewDoc`, `ReviewComment`, `ReviewReply` (with `id`) and `ReviewerReady`. There was no version field. `reviewers` was a required map used across `mutation.rs`, `threads.rs`, `projection.rs`, `cursor.rs` and tests. `submits` counts submits.
- **Records.** `ReviewStore::open_document` in `reviews/store.rs` is the only production code that creates a `ReviewDoc`. Records are decoded in `read`, `open_document` and `sweep`. Decode failures give `503 review_unavailable`; `sweep` logs and skips.
- **Settings.** `ReviewPolicy` (`reviews/config.rs`) is passed to every `ReviewStore` constructor, including the read-only one in `wait.rs`.
- **Writes.** Every mutation goes through `ReviewStore::mutate` or `mutate_changed`, a CAS loop of up to 16 attempts with a synchronous callback.
- **Browser output.** `ReviewVersion.review` serializes through `public_review` (covering compare, open, get, commit/plan mutations, replays, `ViewedWithReview`, `PlanReviewView`, and plan `Created`). SSE carries only revisions.
- **Thread preconditions.** Browser reply and complete requests carry the thread `version`; mismatch is `409 review_conflict`.
- **Draft exposure before T1.** `reviews/projection.rs::submitted_feedback` cloned whole comments, including every reply.
- **Delivery ordering.** `delivery/fence.rs` drops an older revision once a newer one was delivered, which is safe only while each prompt lists everything.
- **Idempotency.** `reviews/idempotency.rs` evicts records at 128 entries or under size pressure, too weak for AC30.
- **Plan revisions.** A task status change rewrites the task record and bumps its revision, so item revisions can't drive AC14. Default "source" view shows raw front matter.
- **Limits.** Review record 512 KiB, comment body 16 KiB, 300 comments, 100 replies/comment, HTTP body 128 KiB (`policy.rs::HTTP_BODY_BYTES`), notification 64 KiB (`projection.rs::MACHINE_BYTES`), feedback page 32 KiB with 64 bytes headroom (`reviews/feedback.rs::feedback_page`).
- **`wait`.** File store only. Cursor is 32 hex characters of a hash of `submits` and `generation` (`reviews/cursor.rs`). Unknown cursor returns all feedback.
- **Pull request link.** `SubmitBar.tsx` hides it for plans and worktrees and shows it for local commits.
- **Web.** `SubmitBar.tsx` and `CommentThread.tsx` are shared by `App.tsx` and `PlanWorkspace.tsx`. Unsaved text lives in `scopedDrafts` in `App.tsx`. Types in `types.ts` are hand-written.
- **Quality limits** (`cargo xtask quality`): 300 production lines/file, 60/function, 5 parameters.
- **History.** Withdrawal on edit/add came from #3449. #3727 added `wait`, `submits` and cursor. #3720 tied the PR link to an empty approval. #3580 removed the machine HTTP API. #3564 (sticky submit bar) overlaps `SubmitBar.tsx` and should wait for this work.

## Design

### Visuals

- [Submit panel and thread status mockup](visual-7efc2a604134c4b8a16e04968bc1f767edce3c8cc87b42a7ccf1676c8f2924e4.html) — copy, control order, badges (static, follows system light/dark mode; adds a >=3:1 control border token and surface-background badges for >=4.5:1 contrast).
- [Submit decision flow](visual-3d9048f6ec9fca6877a396f8f15b5734ab68d5f272faa38ab7e2623d2ba5094d.html) — check order and branch responses.

Design sources: tokens, buttons, badges and `.rv-submit-*` in `review-web/src/styles/review.css`, radio group in `LandingPage.tsx`, and polite live region in `HeaderBar.tsx`.

### Switching on by review kind

`ReviewPolicy` gets `submission_reviews: None | Plans | All`, defaulting to `None`. Not an operator option; tests set it. It decides only whether records of a kind are created in, or upgraded to, the new format. For a kind that isn't switched on, the new endpoint returns `404` for an old-format record. T12 changes the default to `Plans` and T14 to `All`.

A stored record's own format always wins over the setting. Already-converted records follow the new rules and return `400 page_outdated` on old `/submit`, whatever the setting says. Rolling back one step (T14->T13 or T12->T11) keeps converted reviews working; earlier versions can't safely handle them (pre-T3 returns `503`).

### Stored model

One optional field, `ledger`, marks the new format and holds submit history. Send state is stored on each message.

```rust
// ReviewDoc: exactly one of these two is present
reviewers: Option<BTreeMap<u64, ReviewerReady>>   // old format, always written when ledger is None
ledger: Option<Ledger>                            // new format

Ledger { submissions: Vec<Submission>, deleted: Vec<DeletedThread { id, last_sent: u64 }> }
Submission {
  number: u64,            // ReviewDoc.submits after increment
  author: ReviewAuthor,   // compared by github_user_id
  verdict: Comment | Approve | RequestChanges,
  message: Option<String>,
  threads: u32,
  submitted_at: Option<DateTime<Utc>>,   // None for upgraded records
  plan_version: Option<String>,          // Approve on a plan only
  key: Option<String>, request: Option<String>,  // idempotency digests
}
// ReviewComment additions
sent: Option<SentText { content_version, first: u64, last: u64, body: Option<String> }>
reopened_by: Option<ReviewAuthor>
reopened_in: Option<u64>
completed_by: Option<Human(ReviewAuthor) | Agent>   // None on completed thread: unknown
agent_version: Option<u64>                          // None: equal to version
// ReviewReply addition
sent: Option<u64>                                   // machine replies always visible
```

`SentText.body` holds the last sent text only while current text differs from it. `DeletedThread.last_sent` is the highest submission number on any message in the thread or its `reopened_in`.

### Invariants

1. Unsent text is never returned to an agent. All agent output builds from `AgentThread`, which has no field for unsent text.
2. Only the server computes what is unsent. The browser displays and echoes it.
3. A thread is visible to agents when any human message in it has been sent.
4. Standing verdict is derived: reviewer's latest Approve or Request changes, else Comment if they only submitted Comment.
5. An empty list never means approval. Only `verdict: approve` does.
6. Ledger entries are never evicted. When a record is full, the write is refused (AC33).

### What changes `agent_version`

A submit raises `version` on every thread it sends. That submit, an agent reply/resolve, and a human completion visible to agents set `agent_version` to the new `version`. An unsent edit, reply or reopening raises only `version` (first initializing `agent_version` to the prior version if `None`). Agents read and check `agent_version`; browsers keep using `version`.

### Completion rules

| Event | Result |
| --- | --- |
| Human reopens a sent thread | Set `reopened_by`. Browser shows open/unsent; agents see completed. Only that reviewer's submit sends it. |
| Human reopens a never-sent thread | Opens immediately. Nothing extra to send. |
| Any human completes it before send | Pending reopening cleared. |
| Agent resolves an open thread | Completed by agent. |
| Agent resolves an already-completed thread | Succeeds; records agent as completer; pending reopening stays pending. |
| Agent resolves with `completed=false` | Thread opens; pending reopening cleared. |
| Reviewer sends changes in agent/unknown-completed thread | Thread reopens. |
| Reviewer sends changes in human-completed thread | Stays completed unless that reviewer reopened it. |
| Bob's submit reopens a thread Alice had pending reopen on | Clears Alice's pending reopen; not reported as her action; other unsent changes stay. |

### Browser view

`public_review` remains the single serializer and omits kept sent text, keys, digests, `agent_version` and `completed_by`. New-format reviews add:

```ts
// review
submissions: { number, author, verdict, message, threads, submitted_at }[]
standing: { author, verdict, submission: number, plan_version: string | null }[]
reviewers: {} // kept empty until T15
// comment
sent: boolean
original_sent: boolean
unsent: { author, content_version: number | null, edited: boolean,
          replies: { count: number, last: string } | null,
          reopened: boolean, will_reopen: boolean }[]
```

### Submit request and response

`POST .../submissions` on commit and plan routes with required `Idempotency-Key` header and a 256 KiB body limit.

```ts
{
  generation: string,
  verdict: 'comment' | 'approve' | 'request_changes',
  message: string,
  expected: {
    last_submission: number | null,
    plan_version?: string,
    threads: { id: string, own: boolean, content_version: number | null,
               replies: { count: number, last: string } | null, reopened: boolean }[]
  }
}
// 200: { ...ReviewVersion, outcome: 'submitted' | 'already_approved', replayed: boolean, submission }
```

Check order after auth and generation checks:
1. **Replay** (same author + key; digest excludes `expected`). Mismatched verdict/message returns `422 idempotency_key_reused`. Runs before plan load, inside each CAS attempt, and once more before step 2 returns any error.
2. **Plan check** (Approve on plan only). Load plan once before write; load error is retryable; mismatch returns `409 plan_changed`.
3. **Changed content** (inside each CAS attempt). `409 submission_changed` on last-submission mismatch, unexpected/differing unsent content, or missing expected item (except missing reopening or missing `own: false` thread).
4. **Nothing to send.** No unsent content and no message: Comment/Request changes return `422 nothing_to_submit`; Approve returns `already_approved` if standing for this version without writing or storing the key.
5. **Write.** Mark only this author's messages sent, apply reopenings, append submission, notify agents for pushed commits or plans.

### Confirming changes from another tab (AC31)

The page keeps an acknowledged list separate from display state and sends it as `expected`:
- Set on page load and manual Refresh (not live updates or automatic plan reloads).
- After this tab's own mutations, apply only the known effect (skip on `replayed: true`).
- On submit success, update `last_submission` to `max(current, returned)`, keep only matching unsent parts, always clear `reopened`.
- On `409`, reload review (and plan for `plan_changed`), freeze snapshot, show diff in confirmation modal; Confirm submits that snapshot, Cancel leaves acknowledged list unchanged.
- Discard list, pending key and confirmation when account/target/generation changes (`RequestScope`/epoch rules).

### Plan text version (AC14)

SHA-256 over length-prefixed fields, items sorted by URL: title, summary and body of plan/tasks, task dependencies, and summary/body of notes. Leaves out status, timestamps, tags, assignee, executor, branch, author, issue links and unknown front matter. File plans and unparseable NATS records hash whole content. Prefix: `v1-nats-` or `v1-file-`.

### Agent output, ranges, `wait` and upgrade

- `reviews_feedback` (`format: submitted_review_json`) returns `submissions`, `reviewers` (standing verdicts with `open_threads` and optional `plan_version`) and `comments: AgentThread[]` (`body: null` if original is a draft, plus `body_sent`, `reopened_in`, per-reply `submission`, and `unsubmitted_by`). Envelope carries `current_plan_version` and fixed `approval_note`.
- Notification/range rendering covers submissions after `N`: all submissions in range, each touched thread once with last sent text (`New` vs `Edited`), deleted-after-send count, current standing/open counts. Over size limit: shorten threads then messages; keep reviewer/verdict for 50 newest submissions; always keep open-thread count and retrieval args.
- Fence stops dropping deliveries for new-format reviews and serializes one at a time per review.
- New `wait` cursor: `2.<number>.<32-char hash>`. Old 32-char cursors match against current count and previous 10,000. Position 0 differs from none. Upgrade leaves `submits` unchanged.
- Upgrade sets upgraded submissions/messages to existing `submits` value (0 if missing); identity is author plus number; `submitted_at` is empty.
- New-format records omit `reviewers`, so pre-T3 binaries return `503 review_unavailable` instead of corrupting send history. Upgrade all instances and CLIs sharing a store together.

### Choices made in this plan

| Case | Choice |
| --- | --- |
| Sent comment edited, then reverted to sent text | Nothing left to send |
| Reply after agent completed thread | Sending reply reopens it (previewed in UI) |
| Thread completed before upgrade gets new reply | Treated as agent-completed; sending reopens it |
| Another reviewer completes thread I reopened | My pending reopening cleared |
| My original comment unsent, someone's reply sent | Badge "Sent, your comment not sent" |
| Several reviewers have unsent changes in one thread | One badge per reviewer |
| Task dependencies change | Approval outdated |
| Checkbox in plan text or status line in file plan changes | Approval outdated (it is text) |
| Plan unreadable on Approve | Nothing sent; error retryable |
| Manual Refresh of plan | Counts as loading page again |
| Old tab submits after switch | `400 page_outdated`, prompting reload |

## Prerequisites

- Start each PR from default branch after previous merges.
- Rust tests require `nats-server` on `PATH`; packaged e2e also requires `git-http-backend`, NATS 2.15.3, Playwright Chromium and prior `pnpm build`.
- Rust checks: `cargo fmt --all`, `cargo build --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test`, `cargo xtask quality`. Never use `cargo test`.
- Web checks (from `review-web/`): `pnpm exec tsc -b`, `pnpm exec oxlint`, `pnpm exec vitest run`, `pnpm build`, and `umask 0002 && pnpm test:e2e` where noted.
- New files carry `SPDX-License-Identifier: MIT OR Apache-2.0`.

## Tasks

### Tracked Task Statuses

- T1 (PR 1): `completed` — Build all agent output from a dedicated type (merged as #3804).
- T2 (PR 2): `completed` — Plan text version (merged as #3812).
- T3 (PR 3): `closed` — Add the ledger, the upgrade, the derived state and the policy switch (in delivery on `feat/review-submit-and-status-implementation-3`).

### PR Plan

- [x] **T1 (PR 1)**: Add `AgentThread` and `agent_view(&ReviewDoc)` in `reviews/agent_view.rs`; route commit/plan prompts, `reviews_feedback`, plan feedback route, `wait`, standalone tools and `check_submitted` through it. Behaviour-preserving.
- [x] **T2 (PR 2)**: Compute `PlanContent::version()` in `plan_source/version.rs` (`v1-nats-` / `v1-file-`) and return `plan_version` from `PlanReviewView`.
- [x] **T3 (PR 3)**: Add ledger types, `ReviewDoc.reviewers`/`ledger` optional XOR format check, `ReviewPolicy.submission_reviews` (default `None`), `ReviewStore::decode_doc` with pure deterministic `upgrade`, pure `unsent_changes`, `standing_verdicts`, `sent_since`, `deleted_thread`, and `serde_compat` tests.
- [ ] **T4 (PR 4)**: Apply comment, reply, edit, delete, completion-table and `agent_version` rules for ledger reviews; `agent_view` emits only sent content plus `unsubmitted_by`.
- [ ] **T5 (PR 5)**: Add `POST .../submissions` (256 KiB limit), extended `public_review`, `comment_id`/`reply_id` + `replayed` returns, and `400 page_outdated` on old `/submit`.
- [ ] **T6 (PR 6)**: Return submissions, standing verdicts and sent `AgentThread`s from `reviews_feedback` with plan freshness envelope; update agent guidance including `coeus.md` and plugin skill.
- [ ] **T7 (PR 7)**: Send submission-range notifications with verdict/message and 64 KiB compaction; serialize new-format deliveries in `delivery/fence.rs` without dropping.
- [ ] **T8 (PR 8)**: Update `wait` cursor (`2.<number>.<hash>`) and range rendering; keep legacy 32-char cursor compatibility.
- [ ] **T9 (PR 9)**: Add browser types, `threadStatus.ts`, `ThreadStatusBadges.tsx`, control border token and accessible badge styles.
- [ ] **T10 (PR 10)**: Build `ReviewSubmitPanel.tsx`, `SubmitConfirm.tsx`, `submitBaseline.ts` (not mounted yet).
- [ ] **T11 (PR 11)**: Connect panel and badges to `PlanWorkspace.tsx` and `CommentThread.tsx` (switch still off).
- [ ] **T12 (PR 12)**: Set default `SubmissionReviews::Plans`; update plan tests, e2e, deployment doc and changeset.
- [ ] **T13 (PR 13)**: Connect panel and badges to `App.tsx`, `DiffWorkspace.tsx` and `PrAction.tsx` (switch still off).
- [ ] **T14 (PR 14)**: Set default `SubmissionReviews::All`; update commit/local tests, two-tab e2e, deployment doc and changeset.
- [ ] **T15 (PR 15)**: Remove switch, old submit path, `SubmitBar.tsx`, selection state and obsolete docs; keep upgrade, `reviewers` read support and old `wait` cursors.

## Success Criteria

With T14 merged:
1. Send 3 threads with Request changes and message; notification contains all of it.
2. Add comment, edit one thread, reply in another, submit Comment; agent gets exactly those 3 threads marked new/edited and hears Request changes still stands.
3. While reviewer has an unsent edit, agent replies and resolves using last read version; both succeed.
4. Approve with open comments; they stay open, agent told they are optional, commit review shows PR link.
5. Pre-change review loads with AC36 statuses.

AC coverage: AC1/6/7/27/28/32/35 (T10-T14), AC2/3/8-10/12/30/33 (T5/T7/T10), AC4/15/16/18-21/26 (T4/T6/T7/T9/T11), AC5 (T11-T14), AC11/22/23 (T6/T7/T10), AC13 (T10/T13/T14), AC14 (T2/T5/T6/T10-T12), AC17/24 (T6/T7), AC25 (T8), AC29/31/43 (T5/T10-T14), AC34 (T9/T10/T13/T14), AC36 (T3/T12/T14), AC37-42 (T9/T10/T12/T14). Accessibility verified with automated browser tests, not a real screen reader.

## Decisions and learnings

### Design decisions (delegated choices)

- **Older versions can't read new records.** Writing legacy `reviewers` alongside `ledger` was rejected: older binaries would drop verdicts/messages/send history on write and could expose unsent replies to agents. Pre-T3 binaries return `503 review_unavailable` on converted records.
- **Separate acknowledged list in browser.** Prevents silent approval of another tab's edits arriving via live updates (AC31).
- **Two-step rollout behind `ReviewPolicy.submission_reviews`.** Prevents API callers from creating ledger records before agents and UI support them.
- **No full revision history per thread.** `wait` ranges show each thread once with its last sent text.
- **Readable `wait` cursors.** New cursors embed the submission number; legacy 32-char hashes search back 10,000 counts.
- **Reply after agent completion reopens thread.** Simpler than distinguishing pre- vs post-resolution replies, previewed in UI.
- **Task dependencies count as plan text.** Shown on the page; only status and bookkeeping metadata are excluded.
- **New-format deliveries are never dropped.** `delivery/fence.rs` previously relied on every prompt containing the full review.

### Repository facts verified at start

- `reviews/mutation.rs` holds `create_comment`, `edit_comment`, `delete_comment` and `submit`; `reviews/threads.rs` holds browser and agent reply/complete handlers; `reviews/error.rs` / `reviews.rs` / `reviews/idempotency.rs` hold error helpers.
- `ReviewTools.plans` and `wait::Review.plans` provide `Arc<dyn PlanSource>`. Loading a NATS plan scans bucket keys, so T6 should skip loading when no plan approval stands.
- `reviews` is public, but several submodules are private (`tests/it` can only use public items).
- `docs/development/web.md` lists invariants to keep: CSRF per action, epoch fences, draft retention, rate-limit cooldown, lazy file loading, plan load sequence.
- Docs to update across the plan: `crates/harnx-review/docs/state-api.md`, `crates/harnx-review/README.md`, `docs/deployment/review.md`, `reviews.rs` module comment, `packages/pantheon/agents/shared/{review-feedback-reviews,plan-review-feedback}.md`, `packages/pantheon/agents/coeus.md`, and `plugins/harnx-review/skills/review/SKILL.md`.
- Open PR #3564 (sticky submit bar) waits for this work; #3589 and #3776 are dependency updates that may conflict in lockfiles.

### PR 1 (T1) delivery and learnings

- Merged 2026-12-28 as #3804 (`bd4c78262`).
- `reviews/agent_view.rs` adds `agent_view(&ReviewDoc) -> AgentView { reviewers, threads }`, `AgentThread` and `AgentReply`; `projection::submitted_feedback` removed; `SubmittedReview.comments` is `Vec<AgentThread>`; `tools/standalone.rs` updated too.
- `agent_thread` and `agent_reply` destructure without `..` so new stored fields require explicit handling.
- Field serialization order of `AgentThread` matters because feedback pages slice JSON by byte offset.
- `check_submitted` validates the whole selection and compares GitHub user id.
- Deferred optional review suggestions for T4: borrowed predicate in `check_submitted`, test partly resolved selection, test renamed GitHub login with same user id, reuse `ReviewAuthor::owns` instead of `same_author`, untangle `model.rs`/`agent_view.rs` import cycle.
- Deferred to T7 (from PR #3804 review): in `delivery/plan/compact.rs`, a very long plan URL repeated ~4 times can exceed `MACHINE_BYTES`; enforce `PLAN_URL_MAX` or handle oversized fixed overhead with a test.

### PR 2 (T2) delivery and learnings

- Merged 2026-12-29 as #3812 (`f9a8664e6`).
- `PlanContent::version() -> String` in `plan_source/version.rs` uses `PlanOrigin::{Nats, File}` to select hashing and prefix (`v1-nats-` / `v1-file-`).
- `PlanReviewView.plan_version` is sent back as `expected.plan_version`. T5/T6 call `plans.load(plan).await?.version()` on the same `PlanSource`.
- Compare for equality only; changing hashed fields or encoding requires a new `v<N>` prefix once approvals are stored. `versions_of_stored_text_are_pinned` pins one NATS and one file version string.
- Dependency order counts. Missing notes in file plans are skipped and change the version rather than failing. Servers with different `--plan-dir` roots can report different versions.
- Issue links (`github_owner_repo`, `github_issue`, `external_task_url`), `author` and unknown front matter stay out of the version.
- `rustqual` matches type names syntactically across the workspace; pick distinctive names to avoid unrelated findings.
- CI note from #3812: `macOS / Build` intermittently fails to acquire a runner; `.github/workflows/ci-rerun.yaml` automatically retries up to 6 attempts total, so don't manually rerun before attempt 6 fails.

### PR 3 (T3) implementation and review learnings

- Types in `reviews/ledger.rs` (comment/reply/doc fields in `reviews/model.rs`): `ReviewLedger`, `ReviewSubmission`, `ReviewVerdict`, `DeletedThread`, `SentText`, `CompletedBy::{Human(ReviewAuthor), Agent}`; `ReviewComment` gets `sent`, `reopened_by`, `reopened_in`, `completed_by`, `agent_version`; `ReviewReply` gets `sent`; `ReviewDoc.reviewers` and `.ledger` are both `Option` (XOR enforced); `ReviewAuthor::reviewer_id() -> Option<u64>`.
- `ReviewPolicy.submission_reviews: SubmissionReviews::{None, Plans, All}` in `reviews/config.rs`, default `None`. `ReviewStore::decode_doc` is the single decode entry point: checks format, then runs pure deterministic `upgrade` if the switch covers the target.
- Pure helpers: `ledger::last_sent`, `ledger::deleted_thread`, `ledger::standing_verdicts`, `ledger::sent_since`, and `ledger::unsent::unsent_changes`. The last four are test-only until T4-T8 wire them up (`#[cfg_attr(not(test), expect(dead_code, ..))]` plus `// qual:test_helper`).
- Writers must keep `sent.body` set only while current text differs from sent text, and never set `ReviewReply.sent` on agent replies.
- Temporary placeholders until T4/T5: `mutation::require_reviewers` rejects edit/delete/`/submit`/browser reply/complete on ledger reviews with `400 page_outdated`; `agent_view` returns empty for ledger reviews; `public_review` moved to `reviews/public_view.rs` and returns `reviewers: {}` for ledger reviews (T5 strips storage-only comment fields).
- Review follow-ups for T4:
  - Never-sent draft completed before upgrade has `completed_by: None`, so `unsent_changes` marks `will_reopen: true` (matches plan table; add a test and tighten `will_reopen` doc comment).
  - `ledger/unsent.rs`: comment author comes first only when original comment is unsent; add a sent reply by reviewer 6 to the fixture.
  - `ledger.rs`: test Comment after Request changes in `standing_verdicts`; note in module doc that an upgraded reply can carry a submission number its author never made.
  - `model.rs`: add the "Stored only" doc line on `ledger`.
  - `mutation.rs`: `require_reviewers` runs twice in three places (T4 replaces most).
  - `agent_view.rs`: `same_author` repeats `reviewer_id()`/`owns()`.
  - `store.rs`: `sweep` log drops the "both or neither" reason.
- Decision needed before T12 (T4 or T5): upgrading a record near 512 KiB adds `sent` to replies and can push it over the limit, blocking even deletes; decide whether writes that shrink the record below its upgraded size are allowed.

### T6 follow-up: plugin skill guidance

- PR #3811 (`3821ed9ed`) added `plugins/harnx-review/skills/review/SKILL.md`, which still states "A submit with no comments is an approval" (contradicts invariant 5).
- T6 must update that skill for both formats; T8 should check its `wait` exit-code table and `wait_command` text; T15 should check it and `plugins/harnx-review/README.md`.
