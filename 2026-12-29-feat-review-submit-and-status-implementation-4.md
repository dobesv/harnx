# Implement GitHub-style review submission and clear comment status in harnx-review

## Summary

Implementation plan for issue #3802: 15 small pull requests, from the stored send history through agent delivery to the new submit panel.

Reviewers in harnx-review can't tell what has reached the agent, and submitting again or saving a comment silently withdraws earlier feedback. After this work, a submit sends everything the reviewer hasn't sent yet, with a verdict (Comment, Approve, Request changes) and an optional message. Earlier threads stay sent, and agents get explicit verdicts and only submitted text.

The approved spec (`review-comment-status-ux`) defines AC1-AC43 and user decisions D1-D14. If this plan and the spec disagree, the spec applies.

## Issue

https://github.com/dobesv/harnx/issues/3802

## Context

### Goals and Non-Goals

Goals: AC1-AC43 and user decisions D1-D14. Task mapping is under Success Criteria.

Example. Alice sends 3 threads with Request changes. She then saves one comment and replies in one of the 3. The button reads "Submit review (2 threads)". She submits Comment. The agent is notified about 2 threads, is told that her Request changes still stands, and is told how many earlier threads are open. All 4 threads are Sent.

Failure example. Alice's submit is saved but the response is lost. She retries. The page shows the original success and the agent isn't notified again. A comment she saved between the two attempts stays Not sent.

Non-goals: carrying comments across commits, holding back single comments, a sticky submit bar (#3564), showing agent link or delivery status, delivery retries, event sourcing, history of every text revision, a second storage bucket, generated TypeScript types, and changing how `feedback_changed` restarts paging.

### Decisions and Design

**Visuals**

- [Submit panel and thread status mockup](visual-7efc2a604134c4b8a16e04968bc1f767edce3c8cc87b42a7ccf1676c8f2924e4.html). Static mockup following system light or dark mode. Adds a control border token with at least 3:1 contrast (`#818b98` light, `#768390` dark), and surface-colored badges for 4.5:1 contrast.
- [Submit decision flow](visual-3d9048f6ec9fca6877a396f8f15b5734ab68d5f272faa38ab7e2623d2ba5094d.html). Order of checks and branch outcomes.

**Switching on by review kind**

`ReviewPolicy` gets `submission_reviews: None | Plans | All`, default `None`. The setting decides whether records of a kind are created in, or upgraded to, the new format. For a kind not switched on, the new endpoint returns `404` for an old-format record. T12 changes the default to `Plans` and T14 to `All`.

A stored record's own format always wins over the setting. For a record already in the new format, reads, mutations and `/submissions` follow the new rules and old `/submit` returns `400 page_outdated`, whatever the setting says.

**Stored model**

One optional field, `ledger`, marks the new format and holds the submit history. Send state is stored on each message.

```rust
// ReviewDoc: exactly one of these two is present
reviewers: Option<BTreeMap<u64, ReviewerReady>>   // old format, always written when ledger is None
ledger: Option<Ledger>                            // new format

Ledger { submissions: Vec<Submission>, deleted: Vec<DeletedThread { id, last_sent: u64 }> }
Submission {
  number: u64,            // ReviewDoc.submits after the increment
  author: ReviewAuthor,   // always compared by github_user_id
  verdict: Comment | Approve | RequestChanges,
  message: Option<String>,
  threads: u32,           // how many threads it sent
  submitted_at: Option<DateTime<Utc>>,   // None for upgraded records
  plan_version: Option<String>,          // Approve on a plan only
  key: Option<String>, request: Option<String>,  // idempotency key and digest
}
// ReviewComment additions
sent: Option<SentText { content_version, first: u64, last: u64, body: Option<String> }>
reopened_by: Option<ReviewAuthor>   // a human reopening not yet sent
reopened_in: Option<u64>            // submission that last sent a reopening
completed_by: Option<Human(ReviewAuthor) | Agent>   // None on a completed thread: unknown
agent_version: Option<u64>          // None: equal to version
// ReviewReply addition
sent: Option<u64>                   // submission number; machine replies are always visible
```

`SentText.body` holds the last sent text only while the current text differs from it. `DeletedThread.last_sent` is the highest submission number on any message in the thread or in its `reopened_in`.

**Invariants**

1. Unsent text is never returned to an agent. All agent output is built from `AgentThread`, which has no field that can hold unsent text.
2. The server is the only place that works out what is unsent.
3. A thread is visible to agents when any human message in it has been sent.
4. Standing verdict is derived: a reviewer's latest Approve or Request changes, otherwise "Commented".
5. An empty list never means approval. Only `verdict: approve` does.
6. Ledger entries are never evicted. When a record is full, the write is refused (AC33).

**What changes `agent_version`.** A submit raises `version` on every thread it sends. That submit, an agent reply or resolve, and a human completion agents can see set `agent_version` to the new `version`. An unsent edit, reply or reopening raises only `version`; if `agent_version` is `None`, it is first set to the version before the change. Agents receive and validate against `agent_version`; browsers keep using `version`.

**Completion rules.** The stored `completed` is what agents see. Browsers see `completed && reopened_by.is_none()`.

| Event | Result |
| --- | --- |
| Human reopens a sent thread | `reopened_by` is set to that person. Browsers show it open and unsent. Agents still see it completed. Only that person's submit sends it. |
| Human reopens a thread never sent | Opens at once. Nothing extra to send. |
| Any human completes it again before send | Pending reopening is cleared. |
| Agent resolves an open thread | Completed by the agent. |
| Agent resolves an already completed thread | Succeeds. Agent recorded as completer; pending reopening stays pending. |
| Agent calls resolve with `completed=false` | Thread opens; any pending reopening is cleared. |
| Reviewer sends changes in thread completed by agent or unknown (upgraded) | Thread reopens. |
| Reviewer sends changes in thread completed by a human | Stays completed unless that reviewer reopened it. |
| Bob's submit reopens a thread with Alice's pending reopening | Thread opens for everyone; Alice's pending reopening is cleared. |

**Browser view.** `public_review` stays the single serializer, omitting `sent.body`, keys, digests, `agent_version` and `completed_by`. New-format reviews add `submissions`, `standing`, empty `reviewers: {}` until T15, and per-comment `sent`, `original_sent` and `unsent`.

**Submit request and response.** `POST .../submissions` on commit and plan route trees with required `Idempotency-Key` and a 256 KiB body limit. Checks run in order: (1) Replay (before plan load, inside each CAS attempt, and on a fresh read before step 2 errors), (2) Plan check (only for Approve on a plan; `409 plan_changed`), (3) Changed content inside CAS (`409 submission_changed`), (4) Nothing to send (`422 nothing_to_submit`, or `already_approved` without writing), (5) Write and notify agents for pushed commits or plans.

**Confirming changes from another tab (AC31).** The page keeps a separate acknowledged list sent as `expected`, updated only on page load, manual Refresh, and known effects of this tab's own writes. On `409`, the page reloads, freezes that snapshot, shows diffs, and submits only on Confirm.

**Plan text version (AC14).** SHA-256 over length-prefixed fields sorted by URL: title, summary and body of plan/tasks, task dependencies, and summary/body of notes. Leaves out status, timestamps, tags, assignee, executor and branch. File plans and unparseable records hash full content. Prefixed `v1-nats-` or `v1-file-`.

**What agents read.** `reviews_feedback` keeps paging and `format: submitted_review_json`, returning `submissions`, standing `reviewers` (with `open_threads` and optional `plan_version`), and `comments: AgentThread[]`. Plan freshness (`current_plan_version`, `approval_note`) lives in the response envelope outside paged text.

**Ranges of submissions and `wait`.** Notifications cover one submission; `wait` covers all submissions after N. Threads appear once with last sent text; deleted threads with `last_sent > N` are counted. Over the 64 KiB limit, threads shorten first, then messages; the 50 newest submissions keep reviewer and verdict. New cursors are `2.<number>.<32-char hash>`; old 32-char cursors remain valid input (matching current count and prior 10,000). For new-format reviews, the delivery fence serializes without dropping.

**Upgrade and mixed versions.** Upgraded submissions and messages reuse `ReviewDoc.submits` (including 0); `submitted_at` is empty. New-format records omit `reviewers`, so pre-T3 binaries fail to decode them (`503 review_unavailable`) rather than dropping history. All instances and CLI installs sharing a store must upgrade together.

**Alternatives rejected**

- Also writing legacy `reviewers` for rollback: loses verdicts/messages and can expose drafts.
- Mapping old checkbox UI onto new rules during rollout: unticked comments would stay sent.
- Comparing review revision on submit: agent replies would trigger confirmations.
- Keeping a copy of each thread per submission: too expensive; spec asks for last sent text only.

## Tasks

### PR 1: One agent-facing thread type (refactor; output unchanged)
- [x] **T1** (completed): Build all agent output from `AgentThread` via `agent_view(&ReviewDoc)`. Merged as #3804 (`bd4c78262`).

### PR 2: Plan text version (additive field)
- [x] **T2** (completed): Compute `PlanContent::version()` in `plan_source/version.rs` and return `plan_version` in `PlanReviewView`. Merged as #3812 (`f9a8664e6`).

### PR 3: Stored send history (types, pure rules, switch off)
- [x] **T3** (completed): Add `ReviewLedger`, `upgrade`, `unsent`, and `ReviewPolicy.submission_reviews` (default `None`). Merged as #3816 (`633c8dccd`).

### PR 4: Comment, reply and completion rules for new-format reviews (switch off)
- [x] **T4** (closed — this PR): Apply ledger write and agent-read rules in `reviews/mutation.rs`, `reviews/threads.rs`, `reviews/api/browser.rs`, `reviews/api/plan.rs`, `tools/threads.rs`, `reviews/agent_view.rs`, and `reviews/ledger/changes.rs`. Old-format reviews keep existing behavior. Docs updated in `crates/harnx-review/README.md`, `crates/harnx-review/docs/state-api.md`, and `docs/deployment/review.md`.

### PR 5: Submit endpoint (returns 404 while switch is off)
- [ ] **T5** (pending): Add `POST .../submissions`, 256 KiB limit, `public_review` browser view stripping storage-only fields, `comment_id`/`reply_id` with `replayed`, and `400 page_outdated` on old `/submit`.

### PR 6: What agents read, and their guidance
- [ ] **T6** (pending): Return submissions, verdicts and sent threads from `reviews_feedback` with envelope plan freshness; update agent guidance including `plugins/harnx-review/skills/review/SKILL.md`.

### PR 7: Notifications for new-format reviews (switch off)
- [ ] **T7** (pending): Send submission-scoped notifications via shared `delivery/submission.rs`; serialize without dropping in `delivery/fence.rs`.

### PR 8: `harnx-review wait` for new-format reviews (switch off)
- [ ] **T8** (pending): Implement `2.<number>.<hash>` cursors and range text; leave out `--since` when submissions exist.

### PR 9: Thread status badges (not displayed yet)
- [ ] **T9** (pending): Add browser types, `lib/threadStatus.ts`, `ThreadStatusBadges.tsx`, and contrast-safe styles.

### PR 10: Submit panel (not mounted yet)
- [ ] **T10** (pending): Build `ReviewSubmitPanel.tsx`, `SubmitConfirm.tsx`, and `lib/submitBaseline.ts`.

### PR 11: Plan page new-format support (switch off)
- [ ] **T11** (pending): Mount panel and badges in `PlanWorkspace.tsx` and `CommentThread.tsx` when `submissions` is present.

### PR 12: Switch plan reviews
- [ ] **T12** (pending): Set `SubmissionReviews::Plans` default; update e2e tests, deployment doc, and changeset.

### PR 13: Commit and local pages new-format support (switch off)
- [ ] **T13** (pending): Mount panel and badges in `App.tsx`, `DiffWorkspace.tsx`, and `PrAction.tsx` for new-format reviews.

### PR 14: Switch commit and local reviews
- [ ] **T14** (pending): Set `SubmissionReviews::All` default; add two-tab e2e case, update deployment doc and changeset.

### PR 15: Remove old path and finish docs
- [ ] **T15** (pending): Remove switch, old submit/selection code, legacy badge display, and old guidance; retain upgrade path and legacy cursor compatibility.

## Decisions and learnings

### Planner decisions
- Older binaries fail closed (`503 review_unavailable`) on ledger records instead of writing legacy `reviewers` and risking draft exposure or dropped history.
- Browser tracks a separate acknowledged list so live updates don't silently confirm another tab's edits (AC31).
- Two-step switch behind `ReviewPolicy.submission_reviews` ensures no new-format records are created until agent read/delivery paths are ready.
- No per-submission text history; `wait` ranges emit each thread once with its last sent text.
- Readable `wait` cursors carry the submission number; legacy 32-char cursors match within a 10,000-step window.
- A reply after an agent resolved a thread reopens it on submit, keeping the rule uniform.
- Task dependencies count as plan text; issue links, `author`, and unknown front matter stay excluded.
- Delivery fence stops dropping new-format deliveries and sends one at a time per review.

### Implementation notes (T1-T4)
- **T1 (`agent_view`):** `reviews/agent_view.rs` provides `AgentView` / `AgentThread` / `AgentReply`. Serialized field order matters because feedback pages are byte ranges.
- **T2 (`plan_version`):** `PlanContent::version()` uses `PlanOrigin::{Nats, File}` prefixes. Compare for equality only; changing hashed fields requires a new `v<N>` prefix. Missing notes in file plans change the version instead of erroring.
- **T3 (`ledger`):** `ReviewStore::decode_doc` is the single decode site. Old vs new behavior is decided solely by `doc.ledger.is_some()`. `sent.body` is set only while current text differs from sent text; agent replies never set `ReviewReply.sent`. `public_view.rs` still needs T5 to strip storage-only fields.
- **T4 (rules for ledger reviews):**
  - `ledger/changes.rs` provides `mark_visible_change`, `mark_unsent_change`, `edit_text`, and `set_completed`.
  - `agent_view::version_for_agents` falls back to `version` when `agent_version` is empty. `AgentThread.body` is `None` while the original comment is still a draft and only a reply was sent; `content_version` and `updated_at` are `None` on ledger reviews because unsent edits change them.
  - `ReviewStore::complete` takes a `BrowserActor` so machines cannot be recorded as human completers.
  - Completing an already-completed thread clears only the pending reopening (`completed_by` stays). A second reviewer reopening while one is pending changes nothing. Agent resolve on an agent-completed thread succeeds without bumping version. Agent `completed: false` on an open thread changes nothing.
  - Near-full records: no exception for writes that shrink a record if the result still exceeds the 512 KiB NATS/file-store cap (`REVIEW_BYTES`). Deletes whose result fits succeed.
  - Reply limit: on ledger reviews, agent replies count only visible replies (`agent_view::visible_replies`), while human replies count all replies (up to 200 total). Reaching the limit returns 413 `resource_limit` (`comment already has 100 or more replies`).
  - Accepted tradeoffs: the 512 KiB record cap includes unsent text; `agent_version` may jump by more than 1 across a visible change; guarantees cover tools, prompts and `wait`, not direct local store/browser access.
  - Docs updated in `crates/harnx-review/README.md`, `crates/harnx-review/docs/state-api.md`, and `docs/deployment/review.md`.

### Follow-ups for later PRs
- **T5:** Complete remaining completion-table submission tests (submitting edits/replies on agent/unknown/human completed threads, own reopening, Bob reopening over Alice's pending reopening); strip storage-only fields and expose `completed && reopened_by.is_none()` in `public_review`; add an old-format test asserting an agent reply gets 413 at 100 human replies; remove dead-code markers on `unsent_changes` and `standing_verdicts`.
- **T6:** Update `plugins/harnx-review/skills/review/SKILL.md` (added by #3811) alongside agent guidance; stop exposing raw storage revision in feedback so unsent writes don't trigger `feedback_changed`; use `deleted_by_reviewer` for `comment_id` filtering; load plans only when a plan approval stands.
- **T7:** Render `unsubmitted_by` in prompts and `wait` (AC26); handle draft-original placeholder in `body_text`; avoid emitting "no comments (approved)" for ledger reviews without threads; handle oversized fixed overhead from very long plan URLs against `MACHINE_BYTES`.
- **T8:** Check `wait` exit-code table and `wait_command` text in `plugins/harnx-review/skills/review/SKILL.md`.
- **T12/T14:** Document upgrade-together requirement and rollback behavior in terms of released versions; settle the `tools/specs.rs` wording ("unsent changes never affect this") which applies only to ledger reviews.
- **CI note from PR 2:** `.github/workflows/ci-rerun.yaml` automatically retries `macOS / Build` runner acquisition failures up to 6 attempts.

## Success Criteria

With T14 merged, verify on both a pushed-commit review and a plan review with a linked agent:
1. Send 3 threads with Request changes and a message; agent notification contains all of it.
2. Add a comment, edit one thread, reply in another, submit Comment; agent gets exactly those 3 threads and sees Request changes still stands.
3. While the reviewer has an unsent edit, agent replies and resolves using its last-read version; both succeed.
4. Approve with comments open; they stay open, agent sees them as optional, commit review shows PR link.
5. Open a pre-upgrade review; statuses match AC36.

Remaining limitation: accessibility is checked with automated browser tests, not with a real screen reader.
