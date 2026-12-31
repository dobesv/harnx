# Implement GitHub-style review submission and clear comment status in harnx-review

Implementation plan for issue #3802: 15 small pull requests, from the stored send history through agent delivery to the new submit panel.

Issue: https://github.com/dobesv/harnx/issues/3802

## Summary

Reviewers in harnx-review can't tell what has reached the agent, and submitting again or saving a comment silently withdraws earlier feedback. After this work, a submit sends everything the reviewer hasn't sent yet, with a verdict (Comment, Approve, Request changes) and an optional message. Earlier threads stay sent, and agents get explicit verdicts and only submitted text.

The approved spec (`review-comment-status-ux`) defines AC1-AC43 and user decisions D1-D14. If this plan and the spec disagree, the spec applies.

## Context

### Goals and Non-Goals

Goals: AC1-AC43 and user decisions D1-D14.

Example: Alice sends 3 threads with Request changes, then saves one comment and replies in one of the 3. The button reads "Submit review (2 threads)". She submits Comment. The agent is notified about 2 threads, told that Request changes still stands, and told how many earlier threads are open. All 4 threads are Sent.

Failure example: Alice's submit is saved but the response is lost. She retries. The page shows the original success and the agent isn't notified again. A comment she saved between the two attempts stays Not sent.

Non-goals: carrying comments across commits, holding back single comments, sticky submit bar (#3564), showing agent link or delivery status, delivery retries, event sourcing, history of every text revision, a second storage bucket, generated TypeScript types, and changing how `feedback_changed` restarts paging.

### Design Visuals

- [Submit panel and thread status mockup](visual-7efc2a604134c4b8a16e04968bc1f767edce3c8cc87b42a7ccf1676c8f2924e4.html)
- [Submit decision flow](visual-3d9048f6ec9fca6877a396f8f15b5734ab68d5f272faa38ab7e2623d2ba5094d.html)

### Key Design

**Switching on by review kind.** `ReviewPolicy` adds `submission_reviews: None | Plans | All`, defaulting to `None` until T12 (`Plans`) and T14 (`All`). The setting decides only whether records of a kind are created in, or upgraded to, the new format. A stored record's own format always wins over the setting: existing new-format records keep following the new rules and old `/submit` returns `400 page_outdated`.

**Stored model.** One optional field, `ledger`, marks the new format and holds the submit history (`submissions`, `deleted`). `ReviewDoc` carries either `reviewers` (legacy) or `ledger` (new), never both or neither. Send state lives on each comment (`sent`, `reopened_by`, `reopened_in`, `completed_by`, `agent_version`) and reply (`sent`). `SentText.body` keeps the last sent text only while current text differs from it.

**Invariants.**
1. Unsent text is never returned to an agent; all agent output is built from `AgentThread`.
2. The server is the only place that computes what is unsent.
3. A thread is visible to agents when any human message in it has been sent.
4. Standing verdict is derived: latest Approve or Request changes, otherwise Commented.
5. An empty list never means approval; only `verdict: approve` does.
6. Ledger entries are never evicted; full writes are refused (AC33).

**`agent_version` and completion rules.** A submit raises `version` on every thread it sends. That submit, an agent reply/resolve, and a visible human completion set `agent_version` to the new `version`. An unsent edit, reply, or reopening raises only `version` (first pinning `agent_version` to the pre-change version if `None`). Human reopening of a sent thread sets `reopened_by` so browsers show it open and unsent while agents still see it completed until that reviewer submits. Agent resolve on an already-completed thread records agent completion while keeping a pending reopening pending; agent `completed=false` clears any pending reopening. Changes submitted in a thread completed by an agent or unknown (upgraded) reopen it; human-completed threads stay completed unless reopened by that reviewer.

**Browser view.** `public_review` stays the single serializer for browsers, stripping kept sent text, keys, digests, `agent_version`, and `completed_by`. New-format reviews add `submissions`, `standing`, empty `reviewers`, and per-comment `sent`, `original_sent`, and `unsent`.

**Submit endpoint.** `POST .../submissions` on commit and plan route trees with required `Idempotency-Key` and a 256 KiB body limit. Checks run in order: (1) replay by author and key (before plan load, inside each CAS attempt, and once more before any plan error), (2) plan version check for Approve on a plan (`409 plan_changed`), (3) expected-content check inside CAS (`409 submission_changed`), (4) nothing-to-send (`422 nothing_to_submit` or `already_approved`), (5) write and notify for pushed commits or plans.

**Plan text version (AC14).** SHA-256 over length-prefixed fields sorted by URL covering title, summary, and body of plan and tasks, task dependencies, and note summary/body. Leaves out status, timestamps, tags, assignee, executor, branch, issue links, and author. Prefixed `v1-nats-` or `v1-file-`.

**Agent feedback and ranges.** `reviews_feedback` returns `submissions`, standing `reviewers` (with `open_threads` and optional `plan_version`), and sent-only `AgentThread` entries. `current_plan_version` and `approval_note` sit outside paged `text` when a plan approval stands. Ranges list submissions in order, include each changed thread once with last sent text, count deleted threads with `last_sent` above N, report standing verdicts and open-thread counts, and fit within 64 KiB (cutting threads first, then messages, keeping up to 50 newest submissions' reviewer and verdict). New-format delivery fences send one at a time and never drop deliveries.

**`wait` position.** New cursors are `2.<number>.<32-char hash>`. Old 32-char cursors stay valid input (compared against current count and prior 10,000). Position 0 is distinct from none.

**Mixed versions and rollback.** New-format records omit `reviewers`, so pre-T3 binaries fail to decode them with `503 review_unavailable` instead of corrupting send history. All instances and CLI installs sharing a store must upgrade together. Going back one step from T12/T14/T15 keeps converted reviews working.

## Tasks

- [x] T1 (PR 1, #3804, completed): Build all agent output from a dedicated type (`AgentThread` / `agent_view`).
- [x] T2 (PR 2, #3812, completed): Compute plan text version (`PlanContent::version()`) and return `plan_version` with plan page.
- [x] T3 (PR 3, #3816, completed): Add ledger model, upgrade, derived state, and `ReviewPolicy.submission_reviews` switch (default off).
- [x] T4 (PR 4, #3817, closed): Apply new comment, edit, delete, reply, and completion rules for ledger reviews (`agent_version`, `comment_deleted`, leak test).
- [x] T5 (PR 5, #3819, completed): Add `POST .../submissions`, browser send-state serializer, `comment_id`/`reply_id`/`replayed`, and 128-byte KV update headroom.
- [x] T6 (PR 6, #3821, completed): Return submissions, standing verdicts, and sent threads from `reviews_feedback`; update agent guidance and plugin skill.
- [x] T7 (PR 7, closed): Notify linked agents of each submission with its verdict and message (`submissions_text`), never drop new-format deliveries, keep prompts within 64 KiB (including long plan URLs).
- [ ] T8 (PR 8): Update `harnx-review wait` and standalone link tool for new-format submission ranges and `2.<n>.<hash>` cursors.
- [ ] T9 (PR 9): Add browser types and thread status badge text (AC40).
- [ ] T10 (PR 10): Build `ReviewSubmitPanel`, `SubmitConfirm`, and pure `submitBaseline.ts`.
- [ ] T11 (PR 11): Connect panel and badges to plan page (`PlanWorkspace`, `CommentThread`).
- [ ] T12 (PR 12): Switch default `submission_reviews` to `Plans` with e2e tests, deployment docs, and changeset.
- [ ] T13 (PR 13): Connect panel and badges to commit and local pages (`App`, `DiffWorkspace`, `PrAction`).
- [ ] T14 (PR 14): Switch default `submission_reviews` to `All` with e2e tests, deployment docs, and changeset.
- [ ] T15 (PR 15): Remove old path, legacy switch, unused helpers, and finish remaining docs.

## Decisions and learnings

### Delivery history
- PR 1 (T1) merged as #3804 (`bd4c78262`). PR 2 (T2) merged as #3812 (`f9a8664e6`). PR 3 (T3) merged as #3816 (`633c8dccd`). PR 4 (T4) merged as #3817. PR 5 (T5) merged as #3819. PR 6 (T6) merged as #3821 (`78c8af5b4`).
- Note on flaky unrelated test observed during PR 4: `harnx-runtime nats_worker::activation_agent_tests::nats_experiment_lost_lease_before_successor_metadata_write_cannot_enroll` occasionally times out on `acquire_lease`.
- Note on CI macOS runners observed during PR 2: `.github/workflows/ci-rerun.yaml` automatically retries runner-acquisition failures up to 6 attempts.

### Planner decisions
- Older versions cannot read new-format records (`reviewers` omitted) to avoid losing verdicts/messages or exposing unsent replies.
- Browsers track a separate acknowledged list so live updates cannot silently confirm another tab's changes (AC31).
- Connecting UI and enabling each review kind are split into separate PRs behind `ReviewPolicy.submission_reviews`.
- No per-revision comment text history is stored; ranges show each thread once with its last sent text.
- Readable `wait` cursors encode the submission number; legacy hashes search a 10,000-step window.
- Replying after an agent completed a thread reopens it on submit; task dependencies count as plan text; new-format deliveries are never dropped.

### Repository knowledge (checked at `82d7b7121`)
- All mutations go through `ReviewStore::mutate` / `mutate_changed` (16 CAS attempts, 512 KiB record cap, 16 KiB comment body cap, 300 comments, 100 replies per comment, 128 KiB default HTTP body, 64 KiB notification cap, 32 KiB feedback page).
- `cargo xtask quality` enforces 300 production lines/file, 60 lines/function, 5 parameters.
- Withdrawal on edit/add came from #3449; `wait`/cursor from #3727; PR link from #3720; file store from #3721. #3564 (sticky submit bar) overlaps `SubmitBar.tsx` and waits for this work.

### T1 learnings (`reviews/agent_view.rs`)
- `agent_view(&ReviewDoc)` builds `AgentView { reviewers, threads }` with `AgentThread` and `AgentReply`. `AgentThread` field order matters because feedback pages slice serialized JSON.

### T2 learnings (`plan_source/version.rs`)
- `PlanContent::version()` uses `PlanOrigin::{Nats, File}` for `v1-nats-`/`v1-file-` prefixes. Dependency order affects the version; missing notes on file plans change the version. Issue links, `author`, and unknown front matter stay excluded. `versions_of_stored_text_are_pinned` pins the v1 strings.

### T3 learnings (`reviews/ledger.rs`)
- `ReviewPolicy::submission_reviews` controls creation/upgrade; behavior always follows `doc.ledger.is_some()`. `standing_verdicts` relies on `submissions` append order. `sent.body` is `Some` only while current text differs from sent text. Never set `ReviewReply.sent` on agent replies. Upgraded records near 512 KiB may refuse writes until something is deleted.

### T4 learnings (`reviews/ledger/changes.rs`, `reviews/threads.rs`)
- `mark_visible_change` increments `version` and clears `agent_version`; `mark_unsent_change` pins `agent_version` before incrementing `version`. `edit_text` clears `sent.body` when text reverts. `set_completed` implements the completion table (completing again drops pending reopening while keeping `completed_by`).
- Agent reply limit counts visible replies only on ledger reviews; human replies count all replies (up to 200 total). Docs clarified that submitted-only guarantee applies to agent tools, prompts, and `wait` (not direct local file/browser access).
- Left for T12: note in `reply`/`resolve` tool descriptions that unsubmitted reviewer changes don't affect the version.

### T5 learnings (`reviews/submission.rs`, `reviews/public_view.rs`)
- `submit_unsent` validates `expected` without mutating, stores untrimmed message (blank becomes `None`), digests `(user_id, key)` inside the submission, and never evicts keys. Requests >256 KiB return JSON `413 resource_limit`.
- NATS counts revision headers (52-71 bytes) toward the 512 KiB record cap; `UPDATE_HEADROOM` reserves 128 bytes on updates in both stores so writes fail fast with `413` instead of retrying for 15 s into `503`.
- New broker-backed test modules must be added to both profiles in `.config/nextest.toml`.

### T6 learnings (`reviews/feedback.rs`, agent guidance)
- `read_feedback` is async and reads `PlanSource::text_version` (NATS skips attachment lookups) only when a plan approval stands; bad `byte_offset` is checked before loading the plan.
- `feedback_revision` returns a 48-bit digest of unfiltered agent JSON (without plan fields) on ledger reviews; raw revisions remain for fences and admission IDs.
- `unsubmitted_by` is stored on the thread during `send_changes` and names only reviewers with unsent text (not pending reopenings alone).
- `plugins/harnx-review/skills/review/SKILL.md` (added by #3811) was updated for both formats. PR 7 updates step 5 to note that a pushed commit after an approval needs its own new link and wait (matching step 6).
- Open for T12: align `wait` and server `submission_reviews` settings; consider file-store plan root differences; measure NATS plans-bucket key scan latency on approved plan feedback pages.

### T7 learnings (`delivery.rs`, `delivery/submission.rs`, `delivery/frame.rs`, `delivery/fence.rs`)
- `delivery::submissions_text(&ReviewVersion, &url_base, plans, SubmissionRange) -> Option<String>` renders any submission range for commits and plans within 64 KiB (with `SubmissionRange { after: Option<u64>, through: u64 }` in `reviews/ledger/range.rs`). `after: None` means from the start; `Some(0)` is distinct because upgraded records can have number 0.
- `ReviewStore::submit_unsent` announces every `outcome: submitted`, including replays; `already_approved` announces nothing. Old submits pass `News::Selections`, new ones `News::Submission(n)`.
- `submission_admission_id` hashes target fields (`commit`, repo id, lower-case head; or `plan`, plan URL), generation, submission number, and session (not display label or stored revision), so replays reuse the same admission ID and durable session-log checks prevent duplicate prompts.
- New-format fence uses `Reserved::turn()` (one at a time, never dropped, no revision recorded); legacy deliveries keep `admit()` dropping.
- `AgentView::ready` replaces `has_feedback`. Feedback revision is passed explicitly instead of mutating `ReviewVersion.revision`.
- Long plan URL follow-up (deferred from #3804): `PLAN_URL_MAX` (1024) is advertised in schema only; `PlanNaming` in `delivery/frame.rs` keeps prompts within 64 KiB by printing a long URL everywhere when it fits, once when that fits before cutting comments, or only its last 200 bytes. Changeset `.changeset/review-prompt-long-plan-url.md` covers this visible fix.
- Over 64 KiB: threads are cut first (at least 1 KiB each, dropping oldest replies), then messages; up to 50 newest submissions keep reviewer and verdict, with a note when earlier submissions are omitted (their threads are still included). Also reports how many other reviewers' Request changes still stand.
- Delivery is documented as best effort. Reproduced edge case (runtime behavior older than T7): if a session's turn ends between binding a prompt and appending it, append fails with `session admission already completed; cannot append late steering`, and the binding prevents later replays under the same admission ID from delivering to that session (`NatsSession::replay_prompt_admission` only moves dead-turn bindings for `AdmissionAuthority::Inherited`).
- Open decisions before T12: whether to let external steering callers move bindings off ended turns in the runtime, and whether to add bounded retries in `deliver_submission` for transient send failures.
- To do later: T8 connects `wait` to `submissions_text`, handles verdict/message-only feedback, and removes `has_prompt_feedback` on ledger reviews. T12/T14 merge the new-format delivery doc section in `docs/deployment/review.md`. T14 removes legacy `News::Selections`, `Reserved::admit`, `prompt`, `plan_prompt`, and `plan/compact.rs`.
