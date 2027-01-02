# Implement GitHub-style review submission and clear comment status in harnx-review

Implementation plan for issue #3802: 15 small pull requests, from the stored send history through agent delivery to the new submit panel (plus PR 7b for reliable notification delivery and PR 7c for Markdown rendering of comments).

Issue: https://github.com/dobesv/harnx/issues/3802

## Summary

Reviewers in harnx-review can't tell what has reached the agent, and submitting again or saving a comment silently withdraws earlier feedback. After this work, a submit sends everything the reviewer hasn't sent yet, with a verdict (Comment, Approve, Request changes) and an optional message. Earlier threads stay sent, and agents get explicit verdicts and only submitted text.

The approved spec (`review-comment-status-ux`) defines AC1-AC43 and user decisions D1-D14. If this plan and the spec disagree, the spec applies.

## Context

### Goals and Non-Goals

Goals: AC1-AC43 and user decisions D1-D14.

Example: Alice sends 3 threads with Request changes, then saves one comment and replies in one of the 3. The button reads "Submit review (2 threads)". She submits Comment. The agent is notified about 2 threads, told that Request changes still stands, and told how many earlier threads are open. All 4 threads are Sent.

Failure example: Alice's submit is saved but the response is lost. She retries. The page shows the original success and the agent isn't notified again. A comment she saved between the two attempts stays Not sent.

Non-goals: carrying comments across commits, holding back single comments, sticky submit bar (#3564), showing agent link or delivery status, event sourcing, history of every text revision, a second storage bucket, generated TypeScript types, and changing how `feedback_changed` restarts paging. (Delivery retries for new-format reviews were added in T7b.)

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

**Agent feedback, ranges, and reliable delivery.** `reviews_feedback` returns `submissions`, standing `reviewers` (with `open_threads` and optional `plan_version`), and sent-only `AgentThread` entries. `current_plan_version` and `approval_note` sit outside paged `text` when a plan approval stands. Ranges list submissions in order, include each changed thread once with last sent text, count deleted threads with `last_sent` above N, report standing verdicts and open-thread counts, and fit within 64 KiB (cutting threads first, then messages, keeping up to 50 newest submissions' reviewer and verdict). New-format deliveries are ordered per session without dropping (`delivery/line.rs`) and retried in the background (`delivery/notify.rs`), with at most 4 session tries running at once. External steering prompts move off ended turns in the runtime (`nats_session/steering.rs`).

**`wait` position.** New cursors are `2.<number>.<32-char hash>`. Old 32-char cursors stay valid input (compared against current count and prior 10,000). Position 0 is distinct from none.

**Mixed versions and rollback.** New-format records omit `reviewers`, so pre-T3 binaries fail to decode them with `503 review_unavailable` instead of corrupting send history. All instances and CLI installs sharing a store must upgrade together. Going back one step from T12/T14/T15 keeps converted reviews working.

## Tasks

- [x] T1 (PR 1, #3804, completed): Build all agent output from a dedicated type (`AgentThread` / `agent_view`).
- [x] T2 (PR 2, #3812, completed): Compute plan text version (`PlanContent::version()`) and return `plan_version` with plan page.
- [x] T3 (PR 3, #3816, completed): Add ledger model, upgrade, derived state, and `ReviewPolicy.submission_reviews` switch (default off).
- [x] T4 (PR 4, #3817, closed): Apply new comment, edit, delete, reply, and completion rules for ledger reviews (`agent_version`, `comment_deleted`, leak test).
- [x] T5 (PR 5, #3819, completed): Add `POST .../submissions`, browser send-state serializer, `comment_id`/`reply_id`/`replayed`, and 128-byte KV update headroom.
- [x] T6 (PR 6, #3821, completed): Return submissions, standing verdicts, and sent threads from `reviews_feedback`; update agent guidance and plugin skill.
- [x] T7 (PR 7, #3862, completed): Notify linked agents of each submission with its verdict and message (`submissions_text`), never drop new-format deliveries, keep prompts within 64 KiB (including long plan URLs).
- [x] T7b (PR 7b, #3867, completed): Recover external steering prompts refused by an ended turn in the runtime, and retry failed new-format submission notifications in the background with per-session ordering and a 4-session concurrency cap (`delivery/notify.rs`, `delivery/line.rs`).
- [x] T7c (PR 7c, closed): Render comment and reply text as Markdown on plan, commit, and local pages using shared `SafeMarkdown` / `CommentMarkdown` without dropping writer text.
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
- PR 1 (T1) merged as #3804 (`bd4c78262`).
- PR 2 (T2) merged as #3812 (`f9a8664e6`).
- PR 3 (T3) merged as #3816 (`633c8dccd`).
- PR 4 (T4) merged as #3817.
- PR 5 (T5) merged as #3819.
- PR 6 (T6) merged as #3821 (`78c8af5b4`).
- PR 7 (T7) merged as #3862 on 2026-12-31.
- PR 7b (T7b) merged as #3867 on 2027-01-02 (`b4aeceba1`).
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

### T1-T6 summary
- T1 (`reviews/agent_view.rs`): `agent_view(&ReviewDoc)` builds `AgentView { reviewers, threads }` with `AgentThread` and `AgentReply`. `AgentThread` field order matters for feedback page byte slicing.
- T2 (`plan_source/version.rs`): `PlanContent::version()` uses `PlanOrigin::{Nats, File}` for `v1-nats-`/`v1-file-`. Dependency order counts; issue links, `author`, and unknown front matter stay excluded.
- T3 (`reviews/ledger.rs`): `ReviewPolicy::submission_reviews` controls creation/upgrade; behavior always follows `doc.ledger.is_some()`. Never set `ReviewReply.sent` on agent replies.
- T4 (`reviews/ledger/changes.rs`, `reviews/threads.rs`): `mark_visible_change` increments `version` and clears `agent_version`; `mark_unsent_change` pins `agent_version` first. `edit_text` clears `sent.body` when text reverts. Left for T12: note in `reply`/`resolve` tool descriptions that unsubmitted reviewer changes don't affect the version.
- T5 (`reviews/submission.rs`, `reviews/public_view.rs`): `submit_unsent` validates `expected`, stores untrimmed messages, digests `(user_id, key)` without eviction. `UPDATE_HEADROOM` reserves 128 bytes for NATS revision headers. New broker-backed test modules must be added to both profiles in `.config/nextest.toml`.
- T6 (`reviews/feedback.rs`, agent guidance): `read_feedback` is async, loads `PlanSource::text_version` only when a plan approval stands, and returns `feedback_revision` on ledger reviews. `unsubmitted_by` names only reviewers with unsent text. Open for T12: align `wait` and server `submission_reviews` settings; consider file-store plan root differences; measure NATS plans-bucket key scan latency.

### T7 & T7b summary
- T7 (`delivery/submission.rs`, `delivery/frame.rs`): `submissions_text` renders any `SubmissionRange` within 64 KiB; `submission_admission_id` hashes target fields, generation, submission number, and session; `PlanNaming` bounds very long plan URLs.
- T7b (`nats_session/steering.rs`, `delivery/notify.rs`, `delivery/line.rs`): `replay_prompt_admission` moves bindings off ended turns for external steering callers using a broker-side tail fence. New-format delivery retries up to 5 times (2, 15, 60, 120 s pauses) for listing keys (`sessions_for`, 30 s per try) and sending per session (120 s per try, max 4 concurrent tries via `TRIES_AT_ONCE`), keeping per-session order via `delivery/line.rs`. Remaining gaps documented in `docs/deployment/review.md` and `docs/github-pr-tools.md`. Follow-ups left for T8 in `t7b-reliable-delivery`.

### T7c learnings (`review-web/src/components/PlanMarkdown.tsx`, `CommentThread.tsx`, `review.css`)
- Extracted `SafeMarkdown` in `PlanMarkdown.tsx` and exported `CommentMarkdown` (both wrapped in `React.memo`). `PlanMarkdown` keeps `stripFrontMatter`, standard CommonMark line breaks, and heading levels. `CommentMarkdown` keeps leading `---` text intact, converts single line breaks to `<br>`, and remaps `#`–`######` to `h3`–`h6` with compact styling.
- Security and link rules in `SafeMarkdown`: raw HTML stays escaped (no `rehype-raw`), blocked/empty URLs render as `<span class="rv-markdown-blocked-link">` with `InsideLinkContext` set to `true`, images never mount `<img>`, and `cid:` links open eligible HTML attachments or invoke `onSelectCidUrl` when present in `knownCidUrls` (`CidLinkProps` requires `knownCidUrls` whenever `onSelectCidUrl` is passed) and render as inert spans otherwise. Each instance gets a unique `useId()`-based `clobberPrefix` for GFM footnotes.
- No silent text loss in `CommentMarkdown`: preserves block HTML/JSX indentation via `data.hChildren` (avoiding `trimLines`), tables with surplus body cells as source `<pre><code>`, unused/duplicate link and footnote definitions, code fence info-line meta (`.rv-markdown-code-meta`, shown once even in nested footnotes), and non-sequential ordered-list numbers (`<li value={n}>`). Single leading `\uFEFF` BOM is stripped before parsing so source slices stay aligned.
- Single reachability and binding pass (`collectFirstBindings` + `resolveReachableAndCapTables`, O(nodes)): caps document-wide GFM table padding at `MAX_PADDED_TABLE_CELLS = 2_000` across rendered flow and reachable footnotes before `remark-rehype`, hoisting active first bindings out of unused or duplicate footnotes. Genuine unpadded tables still render as `<table>`.
- Layout, overflow, and DOM stability: module-level `ScrollablePre`, `MarkdownTable`, and `MarkdownOl` strip `react-markdown`'s `node` prop via `ExtraProps` destructuring and preserve DOM nodes across CID prop refreshes. Overflowing code blocks and tables update `tabIndex={0}`, `role="region"`, and `aria-label` via `ResizeObserver` and `MutationObserver`. `.rv-ol-wide` adds hanging-indent padding only for ordered lists whose largest rendered number has 3+ digits (`--rv-ol-digits`), keeping ordinary lists at default `1.5em`. Mixed GFM task lists keep bullets on non-task items, and `footnoteLabelProperties` uses `rv-sr-only`.
- `CommentThread.tsx` renders `comment.body` and `reply.body` with `CommentMarkdown` and forwards `CidLinkProps` (passed by `PlanWorkspace.tsx`, omitted by `DiffWorkspace.tsx`). Edit boxes and `.rv-edit-conflict-body` stay raw source.
- For T10 and T11: reuse `<CommentMarkdown content={message} onSelectCidUrl={...} knownCidUrls={...} htmlAttachmentUrls={...} />` for submission messages (omit CID props on commit/local pages).
- Verification: `tsc -b`, `oxlint`, `vitest` (234 tests), `pnpm build`, Playwright e2e (19 tests), `check_changesets`, `git diff --check`. No Rust files touched.
