# Implement GitHub-style review submission and clear comment status in harnx-review

**Summary:** Implementation plan for issue #3802: 15 small pull requests, from the stored send history through agent delivery to the new submit panel.

**Issue:** https://github.com/dobesv/harnx/issues/3802

## Summary

Reviewers in harnx-review can't tell what has reached the agent, and submitting again or saving a comment silently withdraws earlier feedback. After this work, a submit sends everything the reviewer hasn't sent yet, with a verdict (Comment, Approve, Request changes) and an optional message. Earlier threads stay sent, and agents get explicit verdicts and only submitted text.

The approved spec defines AC1-AC43 and user decisions D1-D14. This plan refers to them by number and doesn't restate them. If a task here and the spec disagree, the spec applies.

## Context

### Goals and Non-Goals

Goals: AC1-AC43, and user decisions D1-D14 from the approved spec.

Example. Alice sends 3 threads with Request changes. She then saves one comment and replies in one of the 3. The button reads "Submit review (2 threads)". She submits Comment. The agent is notified about 2 threads, is told that her Request changes still stands, and is told how many earlier threads are open. All 4 threads are Sent.

Failure example. Alice's submit is saved but the response is lost. She retries. The page shows the original success and the agent isn't notified again. A comment she saved between the two attempts stays Not sent.

Non-goals: carrying comments across commits, holding back single comments, a sticky submit bar (#3564), showing agent link or delivery status, delivery retries, event sourcing, a history of every text revision, a second storage bucket, generated TypeScript types, and changing how `feedback_changed` restarts paging.

### Repository Knowledge

Checked at `82d7b7121`. Rust paths below are under `crates/harnx-review/src/`.

- **Stored model.** `reviews/model.rs` has `ReviewDoc`, `ReviewComment`, `ReviewReply` (with `id`) and `ReviewerReady`. No version field. `reviewers` is a required map used in `mutation.rs`, `threads.rs`, `projection.rs`, `cursor.rs` and tests. `submits` counts submits.
- **Records.** `ReviewStore::open_document` in `reviews/store.rs` is the only production code creating `ReviewDoc`. Records are decoded in `read`, `open_document` and `sweep`. Failures give `503 review_unavailable`; `sweep` logs and skips.
- **Settings.** `ReviewPolicy` (`reviews/config.rs`) is passed to every `ReviewStore` constructor, including the read-only one in `wait.rs`.
- **Writes.** Every mutation goes through `ReviewStore::mutate` or `mutate_changed` (CAS loop, up to 16 attempts, synchronous callback).
- **Browser output.** `ReviewVersion.review` serializes through `public_review` (compare, open, get, commit/plan mutations, replays, `ViewedWithReview`, `PlanReviewView`, plan `Created`). SSE carries only revisions.
- **Thread preconditions.** Browser reply/complete requests carry thread `version`; mismatch is `409 review_conflict`.
- **Draft exposure today.** `reviews/projection.rs::submitted_feedback` cloned whole comments including all replies. (Replaced by `agent_view` in T1.)
- **Delivery ordering.** `delivery/fence.rs` drops an older revision once a newer one was delivered, safe only while each prompt lists everything.
- **Idempotency.** `reviews/idempotency.rs` evicts at 128 entries or under size pressure, too weak for AC30.
- **Plan revisions.** A task status change bumps its revision, so item revisions can't drive AC14. Default "source" view shows raw front matter.
- **Limits.** Review record 512 KiB, comment body 16 KiB, 300 comments, 100 replies/comment, HTTP body 128 KiB (`policy.rs::HTTP_BODY_BYTES`), notification 64 KiB (`projection.rs::MACHINE_BYTES`), feedback page 32 KiB with 64 bytes headroom (`reviews/feedback.rs::feedback_page`).
- **`wait`.** File store only. Cursor is 32 hex chars hashing `submits` and `generation` (`reviews/cursor.rs`). Unknown cursor returns all feedback.
- **Pull request link.** `SubmitBar.tsx` hides it for plans and worktrees and shows it for local commits (`submitBar.spec.tsx` case 7c).
- **Web.** `SubmitBar.tsx` and `CommentThread.tsx` are shared by `App.tsx` and `PlanWorkspace.tsx`. Unsaved text is in `scopedDrafts` in `App.tsx`. Types in `types.ts` are hand-written.
- **Quality limits** (`cargo xtask quality`): 300 production lines/file, 60/function, 5 parameters.
- **History.** #3449 withdrawal on edit/add, #3482 idempotency, #3537 feedback paging, #3580 removed machine HTTP API, #3720 PR link, #3721 file store, #3727 `wait` and cursor. #3564 (sticky submit bar) should wait for this work.

### Decisions and Design

**Visuals**

- [Submit panel and thread status mockup](visual-7efc2a604134c4b8a16e04968bc1f767edce3c8cc87b42a7ccf1676c8f2924e4.html). Copy, order of controls, and badges (system light/dark mode). Adds a control border token with >= 3:1 contrast (`#818b98` light, `#768390` dark) and surface-background badges (>= 4.5:1).
- [Submit decision flow](visual-3d9048f6ec9fca6877a396f8f15b5734ab68d5f272faa38ab7e2623d2ba5094d.html). Check order and branch outcomes. The text below has more detail and applies if they differ.

**Switching on by review kind**

`ReviewPolicy` gets `submission_reviews: None | Plans | All`, default `None`. Internal setting (not an operator option). Controls only whether records of a kind are created in, or upgraded to, the new format. When off, the new endpoint returns `404` for old-format records. T12 changes default to `Plans`; T14 to `All`.

A stored record's own format always wins over the setting. Once converted, reads, mutations and `/submissions` follow the new rules and old `/submit` returns `400 page_outdated`. Rolling back one step (T14->T13 or T12->T11) keeps converted reviews working; going back further isn't supported (pre-T3 returns `503`).

**Stored model**

One optional field `ledger` marks the new format and holds submit history. Send state is stored on each message.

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
  key: Option<String>, request: Option<String>,  // idempotency key and digest
}
// ReviewComment additions
sent: Option<SentText { content_version, first: u64, last: u64, body: Option<String> }>
reopened_by: Option<ReviewAuthor>
reopened_in: Option<u64>
completed_by: Option<Human(ReviewAuthor) | Agent>
agent_version: Option<u64>          // None means equal to version
// ReviewReply addition
sent: Option<u64>                   // submission number; machine replies always visible
```

`SentText.body` holds the last sent text only while current text differs from it. `DeletedThread.last_sent` is the highest submission number on any message in the thread or in its `reopened_in`.

**Invariants**

1. Unsent text is never returned to an agent. All agent output builds from `AgentThread`, which cannot hold unsent text.
2. The server is the only place that computes what is unsent.
3. A thread is visible to agents when any human message in it has been sent.
4. Standing verdict is derived: latest Approve or Request changes, otherwise Commented if only Comment was submitted.
5. An empty list never means approval; only `verdict: approve` does.
6. Ledger entries are never evicted; when full, writes are refused (AC33).

**`agent_version` rules.** A submit raises `version` on every sent thread. That submit, an agent reply/resolve, and a human completion visible to agents set `agent_version` to the new `version`. An unsent edit, reply, or reopening raises only `version` (saving the prior value in `agent_version` if `None`). Agents always read/send `agent_version`; browsers keep using `version`.

**Completion rules.** Stored `completed` is what agents see; browsers see `completed` and no pending reopening.

| Event | Result |
| --- | --- |
| Human reopens a sent thread | `reopened_by` set; browser shows open+unsent; agents still see completed; only that person's submit sends it |
| Human reopens an unsent thread | Opens immediately |
| Any human completes it again before send | Pending reopening cleared |
| Agent resolves an open thread | Completed by agent |
| Agent resolves an already-completed thread | Succeeds; agent recorded as completer; pending reopening stays pending |
| Agent calls resolve with `completed=false` | Opens thread; pending reopening cleared |
| Reviewer sends changes in thread completed by agent or unknown (upgraded) | Thread reopens |
| Reviewer sends changes in thread completed by human | Stays completed unless that reviewer reopened it |
| Bob's submit reopens thread Alice had pending reopening on | Open for everyone; Alice's pending reopening cleared; her other unsent changes stay |

**Browser view.** `public_review` stays the only serializer. Omits kept sent text, keys, digests, `agent_version`, `completed_by`. New-format reviews add:

```ts
submissions: { number, author, verdict, message, threads, submitted_at }[]
standing: { author, verdict, submission: number, plan_version: string | null }[]
reviewers: {} // kept empty until T15
// comment:
sent: boolean
original_sent: boolean
unsent: { author, content_version: number | null, edited: boolean,
          replies: { count: number, last: string } | null,
          reopened: boolean, will_reopen: boolean }[]
```

**Submit request and response.** `POST .../submissions` on commit and plan route trees with required `Idempotency-Key` header and 256 KiB body limit.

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
1. **Replay** (same author and key, digest leaves out `expected`): return original submission with current review, no notification. Mismatched verdict/message gives `422 idempotency_key_reused`. Runs before loading the plan, inside each CAS attempt, and once more on a fresh read before step 2 returns any error.
2. **Plan check** (Approve on a plan only): load plan once before write. Load failure returns retryable store error. Different version gives `409 plan_changed`.
3. **Changed content** (inside each CAS attempt): `409 submission_changed` on mismatched `last_submission`, missing/different unsent content, or gone expected item (except missing reopening or missing thread with `own: false`).
4. **Nothing to send**: with no unsent content and no message, Comment/Request changes give `422 nothing_to_submit`; Approve gives `already_approved` if standing for this version, otherwise records it. `already_approved` writes nothing and does not store the key.
5. **Write**: mark only my messages sent, apply reopenings, append submission, notify agents for pushed commits and plans.

**Confirming changes from another tab (AC31).** Browser keeps an acknowledged list separate from displayed state: set on load and manual Refresh (not live updates/auto reloads); own mutations apply only their known effect (`replayed: true` leaves it untouched); submit success advances `last_submission` to max and clears `reopened`; `409` freezes reloaded snapshot, lists diffs, Confirm submits exact snapshot, Cancel preserves acknowledged list. Discarded on account/target/generation change; overall message stays in `scopedDrafts`.

**Plan text version (AC14).** SHA-256 over length-prefixed fields with items sorted by URL. Covers title, summary and body of plan and tasks, task dependencies, and summary and body of notes. Leaves out status, timestamps, tags, author, assignee, executor, branch, issue links and unknown front matter. File plans and unparseable records hash whole content. Prefixed `v1-nats-` or `v1-file-`.

**Agent feedback.** `reviews_feedback` keeps paging and `format: submitted_review_json`. New-format returns `{ submissions, reviewers, comments: AgentThread[], ... }` where `AgentThread` has `body: string | null` (null if original comment is a draft), `body_sent`, `reopened_in`, `replies` with `submission`, and `unsubmitted_by`. Plan freshness (`current_plan_version`, fixed `approval_note`) goes in the response envelope outside paged text, accounted for by `feedback_page`.

**Ranges of submissions.** Notification covers 1 submission; `wait` covers all after N. Lists submissions in range, each touched thread once with last sent text, deleted threads as a count, current standing verdicts/open count. Over 64 KiB: shorten threads, then messages; keep 50 newest submissions' reviewer/verdict; always keep open-thread count and retrieval args. New-format fence serializes deliveries per review and never drops them.

**`wait` position.** New cursors are `2.<number>.<32-char hash>`. Old 32-char cursors stay valid via bounded search of current count and 10,000 prior. Position 0 differs from none. Unrecognized/ahead/foreign cursor returns everything. Upgrading does not bump `submits`.

**Upgrade.** Upgraded submissions/messages use existing `submits` value (including 0); identity is author + number; `submitted_at` is empty.

**Mixed versions and rollback.** New-format records omit `reviewers`, so pre-T3 binaries fail to decode (`503 review_unavailable`) without corrupting them. All instances and CLI installs sharing a store must upgrade together. T12/T14 changesets and deployment doc must document this in released versions.

**Choices made in this plan**

| Case | Choice |
| --- | --- |
| Sent comment edited, then reverted to sent text | Nothing left to send |
| Reply after agent completed thread | Sending reply reopens it (previewed in UI) |
| Thread completed before upgrade gets new reply | Treated as agent-completed; sending reopens it |
| Another reviewer completes thread I reopened | My pending reopening is cleared |
| My original comment unsent, someone's reply sent | Badge "Sent, your comment not sent" |
| Several reviewers have unsent changes in one thread | One badge per reviewer |
| Task dependencies change | Approval becomes outdated |
| Checkbox in plan text / status line in file plan changes | Approval becomes outdated |
| Plan unreadable when approving | Nothing sent; retryable error |
| Manual Refresh of a plan | Counts as reloading the page |
| Old tab submits after switch | `400 page_outdated`, reload prompt |

## Prerequisites

- Start each PR from default branch after previous merges.
- Rust tests need `nats-server` on `PATH`; packaged e2e also needs `git-http-backend`, NATS 2.15.3, Playwright Chromium and `pnpm build`.
- Rust checks: `cargo fmt --all`, `cargo build --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test`, `cargo xtask quality`. Never use `cargo test`.
- Web checks: `pnpm exec tsc -b`, `pnpm exec oxlint`, `pnpm exec vitest run`, `pnpm build` (plus `umask 0002 && pnpm test:e2e` where noted).
- Run `python3 scripts/check_changesets.py` when adding a changeset. New files carry `SPDX-License-Identifier: MIT OR Apache-2.0`.

## Tasks

- [x] **T1 (PR 1 — status: `completed`)**: Build all agent output from a dedicated type (`AgentThread`, `agent_view`). Merged as #3804 (`bd4c78262`).
- [x] **T2 (PR 2 — status: `closed`)**: Compute the plan text version (`PlanContent::version()`, `PlanOrigin::{Nats,File}`) and return `plan_version` in `PlanReviewView`. Branch `feat/review-submit-and-status-implementation-2` from `main` `bd4c78262`.
- [ ] **T3 (PR 3)**: Add the ledger, upgrade, derived state and `submission_reviews` policy switch (off).
- [ ] **T4 (PR 4)**: Apply new comment, reply and completion rules when a review has a ledger (switch off).
- [ ] **T5 (PR 5)**: Add `POST .../submissions` and the browser's view of send state (returns 404 while switch off).
- [ ] **T6 (PR 6)**: Return submissions, verdicts and sent threads from `reviews_feedback`, and update agent guidance.
- [ ] **T7 (PR 7)**: Send only what a submit contains, with verdict and message; serialize deliveries without dropping.
- [ ] **T8 (PR 8)**: Return every submission since the cursor in `harnx-review wait`.
- [ ] **T9 (PR 9)**: Add browser types and thread status badge text.
- [ ] **T10 (PR 10)**: Build `ReviewSubmitPanel`, `SubmitConfirm` and `submitBaseline.ts`.
- [ ] **T11 (PR 11)**: Connect panel and badges to `PlanWorkspace.tsx` (switch off).
- [ ] **T12 (PR 12)**: Turn on `submission_reviews: Plans`.
- [ ] **T13 (PR 13)**: Connect panel and badges to `App.tsx` (switch off).
- [ ] **T14 (PR 14)**: Turn on `submission_reviews: All`.
- [ ] **T15 (PR 15)**: Remove old path and finish docs.

## Success Criteria

With T14 merged, verify on pushed-commit and plan reviews: (1) send 3 threads with Request changes + message; (2) add comment, edit thread, reply in another, submit Comment -> agent gets only those 3 and sees Request changes still stands; (3) agent replies/resolves using last read version while reviewer has unsent edit; (4) approve with open comments -> stay open, marked optional, commit review shows PR link; (5) pre-upgrade review loads with AC36 statuses.

AC coverage: T10-T14 (AC1, AC6-AC7, AC27-AC28, AC32, AC35); T5/T7/T10 (AC2-AC3, AC8-AC10, AC12, AC30, AC33); T4/T6/T7/T9/T11 (AC4, AC15-AC16, AC18-AC21, AC26); T11-T14 (AC5); T6/T7/T10 (AC11, AC22-AC23); T10/T13/T14 (AC13); T2/T5/T6/T10-T12 (AC14); T6/T7 (AC17, AC24); T8 (AC25); T5/T10-T14 (AC29, AC31, AC43); T9/T10/T13/T14 (AC34); T3/T12/T14 (AC36); T9/T10/T12/T14 (AC37-AC42). Limitation: accessibility checked with automated browser tests, not a real screen reader.

## Decisions and learnings

### Decisions
- User decisions D1-D14 and AC1-AC43 are in the approved spec; storage, API and architecture were delegated to the planner.
- **Older versions can't read new records:** omitting `reviewers` avoids older binaries dropping history or exposing unsent replies; cost is `503` on rollback before T3.
- **Separate acknowledged list in the browser:** prevents live updates from silently approving another tab's change (AC31).
- **Two switch steps behind `ReviewPolicy`:** prevents creating new-format records before agents can read them (15 PRs total).
- **No per-revision text history:** `wait` ranges show each thread once with last sent text.
- **Readable `wait` cursors:** submission number embedded; old cursors matched via bounded 10,000-step search.
- **Reply after agent completion reopens thread:** uniform rule, previewed before submit.
- **Task dependencies count as plan text;** status and bookkeeping stay out.
- **Deliveries are never dropped** for new-format reviews.

### Repository knowledge
- `reviews/mutation.rs`: `create_comment`, `edit_comment`, `delete_comment`, `submit` (calls `deliver_submitted`).
- `reviews/threads.rs`: `reply`, `complete`, `reply_submitted`, `complete_submitted`. `content_version` rises on edits; `version` on edits/replies/completions; KV `revision` on every write.
- Agent `reviews_reply` passes no idempotency key. Commit comment creation doesn't return `comment_id`; plan creation does.
- `ItemContent { url, kind, title, content, revision }` holds raw stored document; file plans hash the file for revision and have no status field.
- `ReviewTools.plans` is `Arc<dyn PlanSource>` in every mode; loading a NATS plan scans the bucket's keys so avoid loading when no plan approval stands.
- `PlanWorkspace` shows raw front matter in default source view; `reloadPlanAfterMutation` and manual Refresh share `executePlanLoad`, only Refresh bumps read epoch.
- `wait` polls file store every second; exit 0 with feedback, 3 on timeout.
- `reviews_feedback` pins KV revision (existing behavior, out of scope).
- No accessibility test tool installed; `src/test/setup.ts` fails tests on console errors.
- Docs describing old model: `crates/harnx-review/docs/state-api.md`, `docs/deployment/review.md`, `crates/harnx-review/README.md`, `reviews.rs` module comment, `packages/pantheon/agents/shared/{review-feedback-reviews,plan-review-feedback}.md`, `packages/pantheon/agents/coeus.md`.
- Open PRs: #3564 (sticky submit bar, wait for this work); #3589 and #3776 (lockfile updates).

### PR 1 delivery (T1)
- Merged 2026-12-28 as `bd4c78262` (PR #3804). CodeRabbit finding deferred to T7.

### T1 learnings (`agent_view`)
- `reviews/agent_view.rs` defines `agent_view(&ReviewDoc) -> AgentView { reviewers, threads }`, `AgentThread` and `AgentReply`. `SubmittedReview.comments` is `Vec<AgentThread>`. `tools/standalone.rs` also uses `agent_view`.
- `agent_thread` and `agent_reply` destructure without `..`, forcing T3/T4 to handle every new field explicitly.
- Serialized field order of `AgentThread` matters (feedback pages are byte ranges). New T3 fields must be skipped when unset.
- `check_submitted` validates the whole submitted selection and builds the full view per attempt.
- Test sandbox drops custom env vars; run binaries directly when a test reads one (`cargo nextest list -p harnx-review --lib --message-format json`).

### T2 learnings (`plan_version`)
- `PlanContent::version() -> String` in `plan_source/version.rs`. `PlanContent.origin: PlanOrigin::{Nats, File}` selects hashing and the `v1-nats-` / `v1-file-` prefix.
- `PlanReviewView.plan_version` is what the page will send as `expected.plan_version`. T5/T6 call `plans.load(plan).await?.version()`; T6 should load only when an approval stands.
- Compare for equality only. Changing hashed fields or encoding requires a new `v<N>-` prefix once approvals are stored (T5 onward). `versions_of_stored_text_are_pinned` pins one NATS and one file version string.
- Dependency order counts: reordering dependencies changes the version.
- File plan missing notes are skipped by `FilePlanSource::load` (changes version instead of failing). Different `--plan-dir` roots can produce different versions if notes fall outside roots.
- Issue links (`github_owner_repo`, `github_issue`, `external_task_url`), `author` and unknown front matter stay out of the version.
- `rustqual` matches type names syntactically across the workspace: naming a new type `Text` triggered 13 findings in untouched crates (`inquire::Text`), so pick distinctive names.

### T4 follow-ups from PR 1 review (optional)
- Use a borrowed predicate in `check_submitted` (avoid cloning every submitted thread) and share with `wait.rs` and `tools/standalone.rs`.
- Add `check_submitted` test for a partly resolved selection.
- Test renamed GitHub login with same user id.
- Reuse `ReviewAuthor::owns` instead of `same_author` in `agent_view.rs`.
- Move `SubmittedReview` to break mutual import between `model.rs` and `agent_view.rs`.

### T7 follow-up (long plan URL)
- From CodeRabbit on PR #3804 (deferred to T7): in `delivery/plan/compact.rs`, a ~16 KiB plan URL repeated ~4 times can exhaust `MACHINE_BYTES` (64 KiB) even when comment share saturates to zero. `PLAN_URL_MAX` (1024) is in `tools/specs.rs`; verify/enforce the bound or handle oversized fixed text, with a test.
