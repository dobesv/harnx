# Implement GitHub-style review submission and clear comment status in harnx-review

Implementation plan for issue #3802: 15 small pull requests, from the stored send history through agent delivery to the new submit panel.

## Summary

Reviewers in harnx-review can't tell what has reached the agent, and submitting again or saving a comment silently withdraws earlier feedback. After this work, a submit sends everything the reviewer hasn't sent yet, with a verdict (Comment, Approve, Request changes) and an optional message. Earlier threads stay sent, and agents get explicit verdicts and only submitted text.

The approved spec is `review-comment-status-ux`. Its AC1-AC43 are the requirements. This plan refers to them by number and doesn't restate them. If a task here and the spec disagree, the spec applies.

## Issue

https://github.com/dobesv/harnx/issues/3802

## Context

### Goals and Non-Goals

Goals: AC1-AC43, and user decisions D1-D14 in the spec's `decisions` note.

Example. Alice sends 3 threads with Request changes. She then saves one comment and replies in one of the 3. The button reads "Submit review (2 threads)". She submits Comment. The agent is notified about 2 threads, is told that her Request changes still stands, and is told how many earlier threads are open. All 4 threads are Sent.

Failure example. Alice's submit is saved but the response is lost. She retries. The page shows the original success and the agent isn't notified again. A comment she saved between the two attempts stays Not sent.

Non-goals: carrying comments across commits, holding back single comments, a sticky submit bar (#3564), showing agent link or delivery status, delivery retries, an event-sourcing layer, a history of every text revision, a second storage bucket, generated TypeScript types, and changing how `feedback_changed` restarts paging.

### Decisions and Design

**Visuals**

- [Submit panel and thread status mockup](visual-7efc2a604134c4b8a16e04968bc1f767edce3c8cc87b42a7ccf1676c8f2924e4.html) — copy, control order, and badges (static, follows light/dark mode).
- [Submit decision flow](visual-3d9048f6ec9fca6877a396f8f15b5734ab68d5f272faa38ab7e2623d2ba5094d.html) — check order and branch outcomes.

**Switching on by review kind**

`ReviewPolicy` gets `submission_reviews: None | Plans | All`, default `None` (internal, not an operator option). For a kind not switched on, the new endpoint returns `404` for an old-format record. T12 changes the default to `Plans` and T14 to `All`. A stored record's own format always wins over the setting, so rolling back one step keeps converted reviews working. Going back further isn't supported; versions from before T3 return `503`.

**Stored model**

One optional field, `ledger`, marks the new format and holds the submit history; exactly one of `reviewers` or `ledger` is present.

```rust
ReviewDoc { reviewers: Option<BTreeMap<u64, ReviewerReady>>, ledger: Option<Ledger> }
Ledger { submissions: Vec<Submission>, deleted: Vec<DeletedThread { id, last_sent: u64 }> }
Submission { number: u64, author: ReviewAuthor, verdict: Comment | Approve | RequestChanges,
  message: Option<String>, threads: u32, submitted_at: Option<DateTime<Utc>>,
  plan_version: Option<String>, key: Option<String>, request: Option<String> }
// ReviewComment additions: sent (SentText { content_version, first, last, body }),
// reopened_by, reopened_in, completed_by (Human(ReviewAuthor) | Agent), agent_version.
// ReviewReply addition: sent: Option<u64> (machine replies are always visible).
```

`SentText.body` holds the last sent text only while current text differs from it. `DeletedThread.last_sent` is the highest submission number on any message in the thread or in its `reopened_in`.

**Invariants**

1. Unsent text is never returned to an agent. All agent output is built from `AgentThread`, which cannot hold unsent text.
2. The server is the only place that computes what is unsent.
3. A thread is visible to agents when any human message in it has been sent.
4. Standing verdict is derived: a reviewer's latest Approve or Request changes, else Commented if they only ever submitted Comment.
5. An empty list never means approval. Only `verdict: approve` does.
6. Ledger entries are never evicted. When a record is full, the write is refused (AC33).

**What changes `agent_version`.** A submit raises `version` on every thread it sends; that submit, an agent reply or resolve, and a visible human completion set `agent_version` to the new `version`. An unsent edit, reply or reopening raises only `version` (first pinning `agent_version` to the prior version if `None`). Agents use `agent_version`; browsers use `version`.

**Completion rules.** Stored `completed` is what agents see; browsers see `completed && reopened_by.is_none()`. Human reopening of a sent thread sets `reopened_by`; reopening an unsent thread opens immediately. Completing again clears pending reopening. Agent resolve records `Agent` (preserving pending reopening). Agent `completed=false` opens and clears pending reopening. Reviewer changes reopen agent-completed or unknown-completed threads, leave human-completed threads alone unless reopened by that reviewer. Bob reopening/submitting clears Alice's pending reopening.

**Browser view.** `public_review` stays the only serializer for browsers, stripping `sent.body`, keys, digests, `agent_version`, and `completed_by`. New-format reviews add `submissions`, `standing`, `reviewers: {}` (kept until T15), and per comment: `sent`, `original_sent`, `unsent` (one entry per author with `content_version`, `edited`, `replies`, `reopened`, `will_reopen`).

**Submit request and response.** `POST .../submissions` on commit and plan route trees with required `Idempotency-Key` and a 256 KiB body limit. Checks run in order: (1) Replay by author and key (digest excludes `expected`; `422 idempotency_key_reused` on mismatch; runs before plan load, inside each CAS attempt, and once more on fresh read before returning any plan error); (2) Plan check for Approve on a plan (`409 plan_changed` on mismatch); (3) Changed content inside CAS (`409 submission_changed`, ignoring missing reopening or missing thread with `own: false`); (4) Nothing to send (`422 nothing_to_submit` for Comment/Request changes, `already_approved` for standing Approve on matching version); (5) Write (mark only caller's messages sent, apply reopenings, append submission, notify agents in T7).

**Confirming changes from another tab (AC31).** The browser keeps a separate acknowledged list sent as `expected`, updated on load, manual Refresh, this tab's own known mutation effects (using `comment_id`/`reply_id` and `replayed`), and submit success. On `409`, it reloads, freezes the snapshot, shows differences, and asks confirmation.

**Plan text version (AC14).** SHA-256 over length-prefixed fields sorted by URL: title, summary, body of plan/tasks, task dependencies, and summary/body of notes. Leaves out status, timestamps, tags, assignee, executor, branch. Prefixed `v1-nats-` or `v1-file-`.

**What agents read.** `reviews_feedback` returns `submissions`, `reviewers` (standing verdicts), and `comments: AgentThread[]`, with envelope `current_plan_version` and `approval_note` added before paging.

**Ranges of submissions.** Notification covers one submission; `wait` covers submissions after N. Each thread appears once with last sent text; deleted threads with `last_sent > N` are reported as a count. Over 64 KiB, threads are shortened first, then messages; 50 newest submissions keep reviewer and verdict. Fence sends new-format deliveries one at a time without dropping.

**`wait` position.** New cursors are `2.<number>.<32-hex-hash>`; old 32-hex cursors stay valid within 10,000 prior counts. Position `0` is real and distinct from none.

**Upgrade.** Upgraded submissions and messages use the record's existing `submits` value as number (0 if absent), with empty `submitted_at`.

**Mixed versions and rollback.** New-format records omit `reviewers`, so pre-T3 binaries fail to decode and return `503 review_unavailable`. Upgrade all instances and CLIs together. Rollback one step from T12/T14/T15 keeps converted reviews working.

## Tasks

### PR 1: One agent-facing thread type
- [x] T1 (completed): Build all agent output from a dedicated type (`reviews/agent_view.rs`). Branch `dobesv/harnx-serve-confusing-ui-for-comments-status`. Merged as #3804 (`bd4c78262`).

### PR 2: Plan text version
- [x] T2 (COMPLETED): Compute `PlanContent::version()` and return `plan_version` with `PlanReviewView`. Branch `feat/review-submit-and-status-implementation-2`. Merged as #3812 (`f9a8664e6`).

### PR 3: Stored send history
- [x] T3 (COMPLETED): Add the ledger, upgrade, derived state, and `ReviewPolicy::submission_reviews` switch (default `None`). Branch `feat/review-submit-and-status-implementation-3`. Merged as #3816 (`633c8dccd`).

### PR 4: Comment, reply and completion rules for new-format reviews
- [x] T4 (closed): Apply ledger write rules, `agent_version`, completion table, `comment_deleted`, and `agent_view` filtering. Branch `feat/review-submit-and-status-implementation-4`. Merged as #3817 (`e3ac6a0e4`).

### PR 5: Submit endpoint (returns 404 while switch is off)
- [x] T5 (COMPLETED): Add `POST .../submissions`, browser send-state view, `comment_id`/`reply_id`/`replayed`, 128-byte update headroom, and nextest broker-group capping. Branch `feat/review-submit-and-status-implementation-5`. Merged as #3819.

### PR 6: What agents read, and their guidance
- [~] T6 (IN_PROGRESS): Return submissions, standing verdicts and sent threads from `reviews_feedback`. Load the plan version only when a plan approval stands (via `PlanSource::text_version`, skipping NATS attachment lookups). Return `404 comment_deleted` for deleted submitted threads. Update agent guidance (`review-feedback-reviews.md`, `plan-review-feedback.md`, `coeus.md`, `plugins/harnx-review/skills/review/SKILL.md`), tool specs, and `agent_tests/*.yaml`. Add `.changeset/pantheon-review-verdicts.md`. Branch `feat/review-submit-and-status-implementation-6`.

### PR 7: Notifications for new-format reviews
- [ ] T7 (open): Send only what a submit contains, with verdict and message. Fence sends one at a time without dropping. Handle lost-ack replays and `PLAN_URL_MAX` overhead. Depends on T6.

### PR 8: `harnx-review wait` for new-format reviews
- [ ] T8 (open): Return every submission since cursor with `2.<number>.<hash>` format and legacy cursor fallback. Depends on T7.

### PR 9: Thread status badges
- [ ] T9 (open): Add browser types, `threadStatus.ts`, `ThreadStatusBadges.tsx`, control border token and contrast-compliant badges. Depends on T5.

### PR 10: Submit panel
- [ ] T10 (open): Build `ReviewSubmitPanel.tsx`, `SubmitConfirm.tsx`, and `submitBaseline.ts`. Depends on T9.

### PR 11: Plan page can show new-format reviews
- [ ] T11 (open): Connect panel and badges to `PlanWorkspace.tsx` and `CommentThread.tsx`. Depends on T10.

### PR 12: Switch plan reviews
- [ ] T12 (open): Set default `submission_reviews` to `Plans`. Update tests, docs, e2e, and changeset. Depends on T7, T8, T11.

### PR 13: Commit and local pages can show new-format reviews
- [ ] T13 (open): Connect panel and badges to `App.tsx`, `DiffWorkspace.tsx`, `PrAction.tsx`. Depends on T12.

### PR 14: Switch commit and local reviews
- [ ] T14 (open): Set default `submission_reviews` to `All`. Update tests, docs, two-tab e2e, and changeset. Depends on T13.

### PR 15: Remove the old path and finish the docs
- [ ] T15 (open): Delete `SubmitBar.tsx`, switch, old submit logic, empty `reviewers`, old guidance. Keep upgrade, `reviewers` deserialization, `/submit` `page_outdated`, and old `wait` cursors. Depends on T14.

## Success Criteria

With T14 merged: (1) Send 3 threads with Request changes and message; (2) Add comment, edit one, reply in another, submit Comment — agent gets only those 3 and Request changes still stands; (3) Agent replies/resolves using last read version while reviewer has unsent edit; (4) Approve with open comments — they stay open, PR link shows for commit review; (5) Old review loads with AC36 statuses.

## Decisions and learnings

### Decisions
- User decisions D1-D14 and AC1-AC43 are in `review-comment-status-ux`.
- Older versions cannot read new records (omitting `reviewers` prevents dropping verdicts/history or leaking drafts; pre-T3 returns `503`).
- Browser keeps a separate acknowledged list so live updates cannot silently approve another tab's change.
- Two-step switch behind `ReviewPolicy::submission_reviews` prevents creating new-format records before agents and UI support them.
- Only last sent text is stored per thread; `wait` cursors include the submission number.
- Reply after agent completion reopens the thread; task dependencies count as plan text; deliveries are never dropped.

### Repository knowledge
- `reviews/mutation.rs`, `reviews/threads.rs`, `reviews/agent_view.rs`, `reviews/store.rs`, `reviews/idempotency.rs`, `reviews/public_view.rs` carry core review state and serialization.
- `ReviewPolicy` is passed to every `ReviewStore` constructor; `REVIEW_BYTES` is 512 KiB.
- `cargo xtask quality` enforces 300 production lines/file, 60/function, 5 parameters.
- Open PR #3564 (sticky submit bar) overlaps `SubmitBar.tsx` and should wait for this work.

### Delivery history
- PR 1 (T1): merged as #3804 (`bd4c78262`). CodeRabbit finding on long plan URL overhead deferred to T7.
- PR 2 (T2): merged as #3812 (`f9a8664e6`). CI note: `.github/workflows/ci-rerun.yaml` auto-reruns unacquired macOS runners up to 6 attempts.
- PR 3 (T3): merged as #3816 (`633c8dccd`).
- PR 4 (T4): merged as #3817 (`e3ac6a0e4`). CodeRabbit finding on tool version text fixed. Unrelated flaky test on main: `harnx-runtime nats_worker::activation_agent_tests::nats_experiment_lost_lease_before_successor_metadata_write_cannot_enroll`.
- PR 5 (T5): merged as #3819.

### T1 — Agent view
- `reviews/agent_view.rs` provides `agent_view(&ReviewDoc) -> AgentView { reviewers, threads }`, `AgentThread`, and `AgentReply`.
- `agent_thread` and `agent_reply` destructure stored structs exhaustively; serialized field order matters because feedback pages are byte ranges.

### T2 — Plan text version
- `PlanContent::version() -> String` in `plan_source/version.rs` uses `PlanOrigin::{Nats, File}` for `v1-nats-` / `v1-file-`.
- Compare for equality only; changing hashed fields or encoding requires a new `v<N>` prefix.
- Issue links, `author`, and unknown front matter stay out of the version; dependency order matters; missing notes in file plans are skipped.

### T3 — Ledger
- `ReviewLedger { submissions, deleted }`, `ReviewSubmission`, `ReviewVerdict`, `DeletedThread`, `SentText`, `CompletedBy`.
- `ReviewStore::decode_doc` is the sole decoder; decide old vs new rules from `doc.ledger.is_some()`.
- `sent.body` is `Some` only while current text differs from sent text; never set `ReviewReply.sent` on agent replies.

### T4 — Rules and docs follow-up
- `ledger/changes.rs`: `mark_visible_change`, `mark_unsent_change`, `edit_text`, `set_completed`.
- Human replies count all replies against 100; agent replies on ledger reviews count only visible replies (max 200 total).
- Docs clarified that plan feedback returns submitted content only and draft guarantees cover tools, prompts, and `wait`.

### T5 — Submissions and browser view
- `reviews/submission.rs`: `ReviewStore::submit_unsent` runs check order and returns `Submitted { version, outcome, replayed, submission }`.
- `reviews/storage.rs`: 128-byte `UPDATE_HEADROOM` on updates so near-full records return `413` instead of retrying for 15 s and returning `503`.
- New broker-backed test modules must be added to the broker filter in both profiles of `.config/nextest.toml`.
- T7 note: a write can commit and still report `503`, so retry returns `replayed: true`. `Submitted.submission` has private fields; read `ReviewSubmission` from `version.review.ledger`.

### T6 — Feedback for ledger reviews and agent guidance
- `reviews::feedback::read_feedback(plans, target, stored, query)` is async; both the tool and the plan `/feedback` route call it with their own `PlanSource`.
- `submissions` marks a ledger review; `reviewers` holds standing verdicts `{author, verdict, submission, open_threads, plan_version?}` where `open_threads` counts open submitted threads authored by that reviewer. Replies have no `submission` field and keep `id`.
- `feedback_revision(stored)`: raw KV revision for old reviews; 48-bit digest of the unfiltered agent JSON (excluding plan fields) for ledger reviews. `feedback_text` puts it into prompts before rebasing URLs; delivery fences and admission ids still use the raw revision.
- `current_plan_version` (null if unreadable or slower than 10 s) and fixed `approval_note` are added outside paged `text` only when a plan approval stands, obtained via `PlanSource::text_version` (NATS skips attachment lookups). A bad `byte_offset` is refused before loading the plan.
- `comment_id` of a deleted submitted thread returns `404 comment_deleted`; drafts and unknown ids return `comment_not_submitted`.
- `unsubmitted_by` is stored on the thread and set only by `send_changes`, naming only reviewers with unsent text (new/edited comment or reply); pending reopenings alone name nobody. Browsers' `unsent` still counts reopenings.
- `AgentView::has_feedback` (= `ready`) now includes verdict-only and message-only reviews; `wait` and link `--since` use `has_prompt_feedback` until T7/T8 replace the legacy prompt wording.
- PR #3811 added `plugins/harnx-review/skills/review/SKILL.md`; T6 updated it for both formats, and `runtime/cli.rs` verifies step 5 names the verdict fields.
- Follow-ups: T7/T8 pass feedback revision separately, move `ready` into `AgentView`, replace `"no comments (approved)"`, remove `has_prompt_feedback`, test `wait` on verdict-only review, check skill step 5 wording; T12 pass same switch setting to `wait`, update `docs/deployment/review.md`, settle cross-root file-plan version disagreement, and measure plans-bucket key scan cost.

### T7 — Long plan URL overhead follow-up
- Deferred from PR #3804: in `delivery/plan/compact.rs`, repeating a ~16 KiB plan URL can push the prompt past `MACHINE_BYTES` (64 KiB). `PLAN_URL_MAX` (1024) in `tools/specs.rs` should be enforced or oversized fixed text handled with a test.
