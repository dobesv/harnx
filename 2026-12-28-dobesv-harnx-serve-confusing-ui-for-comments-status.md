# Implement GitHub-style review submission and clear comment status in harnx-review

## Summary

Reviewers in harnx-review can't tell what has reached the agent, and submitting again or saving a comment silently withdraws earlier feedback. After this work, a submit sends everything the reviewer hasn't sent yet, with a verdict (Comment, Approve, Request changes) and an optional message. Earlier threads stay sent, and agents get explicit verdicts and only submitted text.

The approved spec is review-comment-status-ux. Its AC1-AC43 are the requirements; this plan refers to them by number. Read the spec before starting any task. If a task here and the spec disagree, the spec applies.

Issue: https://github.com/dobesv/harnx/issues/3802

## Context

### Goals and Non-Goals

Goals: AC1-AC43, and user decisions D1-D14 in the spec's `decisions` note.

Example: Alice sends 3 threads with Request changes. She then saves one comment and replies in one of the 3. The button reads "Submit review (2 threads)". She submits Comment. The agent is notified about 2 threads, is told her Request changes still stands, and is told how many earlier threads are open. All 4 threads are Sent.

Failure example: Alice's submit is saved but the response is lost. She retries. The page shows the original success and the agent isn't notified again. A comment saved between the two attempts stays Not sent.

Non-goals: carrying comments across commits, holding back single comments, sticky submit bar (#3564), showing agent link or delivery status, delivery retries, event sourcing, full text revision history, a second storage bucket, generated TypeScript types, and changing how `feedback_changed` restarts paging.

### Decisions and Design

**Visuals**

- [Submit panel and thread status mockup](visual-7efc2a604134c4b8a16e04968bc1f767edce3c8cc87b42a7ccf1676c8f2924e4.html) — copy, control order, and badges (static, light/dark mode). Adds a 3:1 control border token (`#818b98` light, `#768390` dark) and uses surface background for badges to meet 4.5:1 contrast.
- [Submit decision flow](visual-3d9048f6ec9fca6877a396f8f15b5734ab68d5f272faa38ab7e2623d2ba5094d.html) — check order and branch outcomes.

**Switching on by review kind**

`ReviewPolicy` gets `submission_reviews: None | Plans | All`, default `None` (internal, not an operator option). It only controls whether records of a kind are created in, or upgraded to, the new format. T12 sets default `Plans`; T14 sets `All`. A stored record's own format always wins: new-format records always follow new rules and return `400 page_outdated` on old `/submit`. Going back one step (T14->T13, T12->T11) keeps converted reviews working; pre-T3 binaries return `503 review_unavailable`.

**Stored model**

One optional field, `ledger`, marks the new format and holds submit history. Send state lives on each message.

```rust
// ReviewDoc: exactly one of these two is present
reviewers: Option<BTreeMap<u64, ReviewerReady>>   // old format, always written when ledger is None
ledger: Option<Ledger>                            // new format

Ledger { submissions: Vec<Submission>, deleted: Vec<DeletedThread { id, last_sent: u64 }> }
Submission {
  number: u64, author: ReviewAuthor,              // compared by github_user_id
  verdict: Comment | Approve | RequestChanges,
  message: Option<String>, threads: u32,
  submitted_at: Option<DateTime<Utc>>,            // None for upgraded records
  plan_version: Option<String>,                   // Approve on a plan only
  key: Option<String>, request: Option<String>,   // idempotency key and digest
}
// ReviewComment additions:
// sent: Option<SentText { content_version, first: u64, last: u64, body: Option<String> }>
// reopened_by: Option<ReviewAuthor>, reopened_in: Option<u64>
// completed_by: Option<Human(ReviewAuthor) | Agent>, agent_version: Option<u64>
// ReviewReply addition:
// sent: Option<u64>  (submission number; machine replies always visible)
```

`SentText.body` holds the last sent text only while current text differs from it. `DeletedThread.last_sent` is the highest submission number on any message in the thread or its `reopened_in`.

**Invariants**

1. Unsent text is never returned to an agent. All agent output is built from `AgentThread`, which has no field for unsent text.
2. The server is the only place that computes what is unsent.
3. A thread is visible to agents when any human message in it has been sent.
4. Standing verdict is derived: latest Approve or Request changes, else Commented.
5. An empty list never means approval. Only `verdict: approve` does.
6. Ledger entries are never evicted. When a record is full, writes are refused (AC33).

**`agent_version` and completion rules**

A submit raises `version` on sent threads. Submit, agent reply/resolve, and agent-visible human completion set `agent_version` to the new `version`. An unsent edit, reply or reopening raises only `version` (first copying prior `version` to `agent_version` if `None`). Agents always receive and check `agent_version`; browsers keep using `version`.

Stored `completed` is what agents see; browsers see `completed` with no pending reopening:
- Human reopens a sent thread: sets `reopened_by`; browsers see open/unsent, agents still see completed until that author submits.
- Human reopens an unsent thread: opens immediately.
- Any human completes again before send: clears pending reopening.
- Agent resolves open thread: completed by agent. Agent resolves already-completed: succeeds, marks agent as completer, preserves pending reopening.
- Agent calls resolve `completed=false`: opens and clears pending reopening.
- Reviewer sends changes in thread completed by agent or unknown (upgraded): reopens. Completed by human: stays completed unless that reviewer reopened it.
- Bob's submit reopens a thread with Alice's pending reopening: clears Alice's pending reopening without reporting it as her action.

**Browser view (`public_review`)**

Omits kept sent text, keys, digests, `agent_version`, and `completed_by`. Adds on new-format reviews:
- `review`: `submissions`, `standing`, `reviewers: {}` (kept empty until T15)
- `comment`: `sent`, `original_sent`, `unsent` (one entry per author with `content_version`, `edited`, `replies: { count, last }`, `reopened`, `will_reopen`)

**Submit endpoint (`POST .../submissions`)**

On both commit and plan route trees with required `Idempotency-Key` header and 256 KiB body limit. Request: `{ generation, verdict, message, expected: { last_submission, plan_version?, threads } }`. Response: `{ ...ReviewVersion, outcome: 'submitted' | 'already_approved', replayed, submission }`.

Check order after auth and generation checks:
1. Replay (same author + key, before plan load, inside each CAS attempt, and once more on fresh read before returning step-2 errors). Mismatched verdict/message -> `422 idempotency_key_reused`.
2. Plan check (Approve on plan only). Load plan once; load failure returns retryable plan-store error; mismatch -> `409 plan_changed`.
3. Changed content (inside CAS). `409 submission_changed` on mismatched `last_submission`, missing/differing unsent content, or gone expected items (exceptions: missing reopening, missing thread with `own: false`).
4. Nothing to send. Comment/Request changes -> `422 nothing_to_submit`. Approve -> `already_approved` if standing approval matches version (writes nothing, doesn't store key), else records it.
5. Write. Marks only caller's messages sent, applies reopenings, appends submission, notifies agents on pushed commit or plan.

**Acknowledged list (AC31)**

Page maintains an acknowledged list separate from display and sends it as `expected`. Set on page load and manual Refresh (not live updates or auto plan reloads). Own actions apply only their known effect; replays leave the list unchanged. On `409`, reloads, freezes snapshot, lists differences, and opens confirmation. Confirm submits that snapshot; Cancel preserves the list. Cleared on account/target/generation change.

**Plan text version (AC14)**

SHA-256 over length-prefixed fields sorted by URL: title, summary, body of plan/tasks, task dependencies, summary and body of notes. Excludes status, timestamps, tags, assignee, executor, branch. File plans and unparseable records hash full content. Prefixed `v1-nats-` or `v1-file-`.

**Agent feedback, ranges, and `wait`**

`reviews_feedback` keeps paging and `format: submitted_review_json`, returning `submissions`, standing `reviewers` (with `open_threads`, `plan_version?`), and `comments: AgentThread[]`. Plan freshness (`current_plan_version`, `approval_note`) goes in the response envelope outside paged text before `feedback_page` computes remaining space.

Notifications cover one submission; `wait` covers all submissions after number N. Threads appear once with last sent text; deleted threads with `last_sent > N` are reported as a count. Over 64 KiB, threads are shortened first, then messages; the 50 newest submissions keep reviewer and verdict. For new-format reviews, `delivery/fence.rs` serializes deliveries without dropping them.

New `wait` cursors are `2.<number>.<32-char hash>`. Old 32-char cursors stay valid (searched back 10,000 counts). Unrecognized/ahead/foreign cursors return everything submitted.

**Upgrade and mixed versions**

Upgraded records use existing `submits` value (including 0) and empty `submitted_at`. New-format records omit `reviewers`, so pre-T3 binaries fail to decode and return `503 review_unavailable` instead of corrupting send history. Upgrade all instances and CLI installs together.

**Choices made in this plan**

- Editing a sent comment back to its sent text leaves nothing to send.
- Replying after agent completion reopens the thread (and pre-upgrade completions count as agent-completed).
- Another reviewer completing a thread clears my pending reopening.
- Unsent own comment with sent reply shows "Sent, your comment not sent".
- Multiple reviewers with unsent changes show one badge per reviewer.
- Task dependency changes, checkbox changes in plan text, and status lines in file plans invalidate approvals.
- Unreadable plan on Approve sends nothing and is retryable.
- Manual Refresh counts as page reload; old tab submit after switch gets `400 page_outdated`.

## Tasks

- [ ] **T1 (PR 1): Build all agent output from a dedicated type** (in progress; branch `dobesv/harnx-serve-confusing-ui-for-comments-status`)
  - Depends on: none
  - Files: new `reviews/agent_view.rs`; `reviews/projection.rs`, `reviews/feedback.rs`, `reviews/threads.rs`, `delivery.rs`, `delivery/plan.rs`, `delivery/plan/compact.rs`, `wait.rs` (plus `delivery/plan_quote.rs`, `reviews/model.rs`, `reviews.rs`, `tools/standalone.rs`)
  - Changes: Add `AgentThread` and `agent_view(&ReviewDoc)`. Prompts, `reviews_feedback`, plan feedback route, `wait` and `check_submitted` use it instead of `ReviewComment`. Output bytes unchanged.

- [ ] **T2 (PR 2): Compute the plan text version and return it with the plan page** (not started)
  - Depends on: none
  - Files: new `plan_source/version.rs`; `plan_source.rs`, `plan_source/nats.rs`, `plan_source/files/source.rs`, `reviews/api/plan/view.rs`, `docs/state-api.md`
  - Changes: Record source in `PlanContent`, hash per AC14 using `parse_plan`/`parse_task`/`parse_note`, add `plan_version` to `PlanReviewView`.

- [ ] **T3 (PR 3): Add the ledger, upgrade, derived state and policy switch** (not started)
  - Depends on: T1
  - Files: `reviews/model.rs`, `reviews/config.rs`, `reviews/store.rs`; new `reviews/ledger.rs`, `reviews/ledger/upgrade.rs`, `reviews/ledger/unsent.rs`; compile fixes across `reviews/` and tests
  - Changes: Add stored-model fields, optional `reviewers`/`ledger` (mutually exclusive), `submission_reviews` policy switch (default `None`), pure `upgrade`, unsent/standing/range helpers. AC36.

- [ ] **T4 (PR 4): Apply new comment, reply and completion rules for ledger reviews** (not started)
  - Depends on: T3
  - Files: `reviews/mutation.rs`, `reviews/threads.rs`, `reviews/api/browser.rs`, `reviews/api/plan.rs`, `tools/threads.rs`, `reviews/agent_view.rs`
  - Changes: Ledger-only rules for create/edit/delete, completion table, `agent_version`, invariant 3 in `check_submitted`, `404 comment_deleted`, sent-only `agent_view` with `unsubmitted_by`. AC4, AC15, AC16, AC18-AC21, AC26.

- [ ] **T5 (PR 5): Add `POST .../submissions` and browser send-state view** (not started)
  - Depends on: T2, T4
  - Files: new `reviews/submission.rs`, `reviews/submission/check.rs`, `reviews/public_view.rs`; `reviews/api.rs`, `reviews/api/browser.rs`, `reviews/api/plan.rs`, `reviews/model.rs`, `docs/state-api.md`
  - Changes: Implement submit route (256 KiB limit), check order, `public_review` browser shape, `comment_id`/`reply_id` with `replayed`, `400 page_outdated` on old `/submit`. AC2, AC3, AC8-AC10, AC12, AC26, AC30, AC31, AC33.

- [ ] **T6 (PR 6): Return submissions, verdicts and sent threads from `reviews_feedback`** (not started)
  - Depends on: T5
  - Files: `reviews/feedback.rs`, `reviews/agent_view.rs`, `tools/feedback.rs`, `tools/specs.rs`, `docs/state-api.md`, Pantheon guidance files (`review-feedback-reviews.md`, `plan-review-feedback.md`, `coeus.md`) and tests
  - Changes: New-format feedback JSON, lazy plan load for freshness envelope, `comment_deleted` filter, updated agent guidance. AC14, AC17, AC18, AC23, AC24, AC26.

- [ ] **T7 (PR 7): Notify agents with only submitted content, verdict and message** (not started)
  - Depends on: T6
  - Files: `delivery.rs`, `delivery/fence.rs`, `delivery/ordering_tests.rs`, `delivery/plan.rs`, `delivery/plan/compact.rs`, `reviews/submission.rs`; new `delivery/submission.rs`
  - Changes: `feedback_text(version, since)` range rendering with 64 KiB cap; fence serializes without dropping for new-format reviews. AC11, AC12, AC17, AC22, AC23.

- [ ] **T8 (PR 8): Return every submission since cursor in `harnx-review wait`** (not started)
  - Depends on: T7
  - Files: `wait.rs`, `reviews/cursor.rs`, `tools/standalone.rs`, crate `README.md`, `docs/state-api.md`
  - Changes: Implement `2.<number>.<hash>` cursors with legacy 10k fallback and range text. AC25.

- [ ] **T9 (PR 9): Add browser types and thread status badges** (not started)
  - Depends on: T5
  - Files under `review-web/src/`: `types.ts`, new `lib/threadStatus.ts`, `components/ThreadStatusBadges.tsx`, `styles/review.css`, tests
  - Changes: Types for browser view and submit API, Terms-table mapping with "submitted" wording for local kinds, contrast-safe tokens/badges. AC40.

- [ ] **T10 (PR 10): Build submit panel and acknowledged list** (not started)
  - Depends on: T9
  - Files under `review-web/src/`: new `components/ReviewSubmitPanel.tsx`, `components/SubmitConfirm.tsx`, `lib/submitBaseline.ts`; `lib/api.ts`, `styles/review.css`, tests
  - Changes: Panel matching mockup, pure baseline rules, stable idempotency key, sync ref submit guard with `aria-disabled`, PR link rule. AC1, AC6-AC11, AC13, AC14, AC27-AC29, AC31-AC35, AC37-AC39, AC41, AC43.

- [ ] **T11 (PR 11): Connect panel and badges to plan page** (not started)
  - Depends on: T10
  - Files under `review-web/src/`: `components/PlanWorkspace.tsx`, `components/CommentThread.tsx`, `planReview.spec.tsx`
  - Changes: Mount panel for reviews with `submissions`, keep `SubmitBar` otherwise, show badges/reopen note/AC21 delete confirm, count unsaved drafts. AC5, AC14, AC21, AC31, AC32.

- [ ] **T12 (PR 12): Turn on new format for plan reviews** (not started)
  - Depends on: T7, T8, T11
  - Files: `reviews/config.rs`, plan integration/e2e tests, `docs/deployment/review.md`, new `.changeset/*.md`
  - Changes: Default `Plans`. Document coordinated upgrade and rollback behaviour.

- [ ] **T13 (PR 13): Connect panel and badges to commit and local page** (not started)
  - Depends on: T12
  - Files under `review-web/src/`: `App.tsx`, `components/DiffWorkspace.tsx`, `components/PrAction.tsx`, page tests
  - Changes: Same as T11 in `App.tsx`. Live updates don't acknowledge changes. AC5, AC13, AC31, AC32, AC34.

- [ ] **T14 (PR 14): Turn on new format for remaining reviews** (not started)
  - Depends on: T13
  - Files: `reviews/config.rs`, `nats_reviews`/`local_mode` tests, `packaged.spec.ts`, `docs/deployment/review.md`, new `.changeset/*.md`
  - Changes: Default `All`. Add two-tab live-update confirmation e2e case.

- [ ] **T15 (PR 15): Delete unused code and finish docs** (not started)
  - Depends on: T14
  - Files: remove `SubmitBar.tsx`/`submitBar.spec.tsx`; clean up web, Rust, docs and Pantheon guidance
  - Changes: Remove switch, old submit logic (keep `/submit` as `page_outdated`), selection state, empty `reviewers`. Keep upgrade reader and old `wait` cursors.

## Success Criteria

With T14 merged, against pushed-commit and plan reviews:
1. Send 3 threads with Request changes and a message; agent notification includes all of it.
2. Add comment, edit one thread, reply in another, submit Comment; agent gets those 3 marked new/edited and hears Request changes still stands.
3. While reviewer has unsent edit, agent replies and resolves using last-read version; both succeed.
4. Approve with open comments; they stay open, agent sees them as optional, commit review shows PR link.
5. Open a pre-change review; loads with AC36 statuses.

Remaining limitation: accessibility is checked with automated browser tests, not a real screen reader.

## Decisions and learnings

### Decisions

D1-D14 and AC1-AC43 come from the approved spec; storage, API and architecture were delegated.

- **Older versions can't read new records.** Rejected writing legacy `reviewers` alongside `ledger`: older binaries would drop verdicts, messages and send history on write and could expose unsent replies. Pre-T3 binaries return `503 review_unavailable`.
- **Acknowledged list in browser.** Separate from display so live updates don't silently approve changes from another tab (AC31).
- **Two switch steps behind internal policy.** Prevents API callers creating new-format records before agents can read them.
- **No full text history.** `wait` ranges show each thread once with last sent text.
- **Readable `wait` cursors.** Submission number embedded; old cursors matched within a 10,000-count search.
- **Reply after agent completion reopens the thread.**
- **Task dependencies count as plan text.**
- **Deliveries are never dropped** for new-format reviews.

### Repository knowledge (at `82d7b7121`)

- `reviews/mutation.rs`: `create_comment` clears author's submitted set; `edit_comment`/`delete_comment` call `clear_selected`; `submit` replaces set, bumps `submits`, triggers `delivery::spawn`.
- `reviews/threads.rs`: `reply`/`complete` (browser), `reply_submitted`/`complete_submitted` (agent). Unknown/deleted/draft ids currently all give `404 comment_not_submitted`.
- `content_version` bumps on text edits; `version` on edits/replies/completion; KV `revision` on every write.
- Limits: record 512 KiB, comment 16 KiB, 300 comments, 100 replies, HTTP 128 KiB, notification 64 KiB, feedback page 32 KiB.
- Quality limits (`cargo xtask quality`): 300 production lines/file, 60/function, 5 parameters.
- `ReviewTools.plans` and `wait::Review.plans` already supply `PlanSource`.
- `PlanWorkspace` shows raw front matter in source view; `executePlanLoad` handles both auto reload and manual Refresh (only Refresh bumps read epoch).
- `docs/development/web.md` lists invariants: CSRF per action, epoch fences, draft retention, rate-limit cooldown, lazy file loading, plan load sequence.
- History: #3449 withdrawal, #3482 idempotency, #3537 feedback paging, #3580 removed machine HTTP API, #3720 PR link, #3721 file store, #3727 `wait`/cursor. Open #3564 (sticky submit bar) waits for this work.

### T1 learnings

- `reviews/agent_view.rs` adds `agent_view(&ReviewDoc) -> AgentView { reviewers, threads }`, `AgentThread`, and `AgentReply`. `projection::submitted_feedback` is removed. `SubmittedReview.comments` is now `Vec<AgentThread>`, and `tools/standalone.rs` also uses `agent_view`.
- `agent_thread` and `agent_reply` destructure stored structs without `..`, so adding fields in T3 will require explicit handling (`sent: _`) until T4 uses them.
- Serialized field order of `AgentThread` is part of the feedback page byte-range format. `submitted_threads_serialize_as_their_stored_comments` asserts exact JSON equality with stored comments; T3 fields must skip serialization when unset.
- `check_submitted` now requires the reviewer's whole selection to resolve, matching feedback (mutations already can't produce a partly resolved selection because `clear_selected` drops the whole reviewer).
- `check_submitted` currently builds the full view on every attempt, copying submitted threads (512 KiB record cap).
- The test sandbox drops custom env vars; run tests needing them via the binary path from `cargo nextest list -p harnx-review --lib --message-format json`.

### Optional PR 1 review follow-ups for T4

- Replace `check_submitted` full clone with a borrowed predicate validating the whole selection (reusable by `wait.rs` and `tools/standalone.rs`).
- Add a `check_submitted` test with a partly resolved selection.
- Test a renamed GitHub login with the same user id.
- `same_author` in `agent_view.rs` repeats `ReviewAuthor::owns`.
- `model.rs` and `agent_view.rs` import each other; moving `SubmittedReview` breaks the cycle.