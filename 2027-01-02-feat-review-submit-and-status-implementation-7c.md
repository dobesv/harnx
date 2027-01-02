# Implement GitHub-style review submission and clear comment status in harnx-review

**Summary:** Implementation plan for issue #3802: 15 small pull requests (plus PR 7b and PR 7c), from stored send history through agent delivery to the new submit panel.

## Issue

https://github.com/dobesv/harnx/issues/3802

## Overview

Reviewers in harnx-review can't tell what has reached the agent, and submitting again or saving a comment silently withdraws earlier feedback. After this work, a submit sends everything the reviewer hasn't sent yet, with a verdict (Comment, Approve, Request changes) and an optional message. Earlier threads stay sent, and agents get explicit verdicts and only submitted text.

The approved spec is `review-comment-status-ux` (AC1-AC43, D1-D14).

### Visuals

- [Submit panel and thread status mockup](visual-7efc2a604134c4b8a16e04968bc1f767edce3c8cc87b42a7ccf1676c8f2924e4.html)
- [Submit decision flow](visual-3d9048f6ec9fca6877a396f8f15b5734ab68d5f272faa38ab7e2623d2ba5094d.html)

### Key Design Points

- **Switching by review kind:** `ReviewPolicy` has `submission_reviews: None | Plans | All`, default `None`. A stored record's own format wins over the setting; old `/submit` returns `400 page_outdated` on new-format records. T12 changes the default to `Plans` and T14 to `All`.
- **Stored model:** Optional `ledger` marks the new format (`submissions`, `deleted`) and omits `reviewers`. Each comment tracks `sent`, `reopened_by`, `reopened_in`, `completed_by`, and `agent_version`; each reply tracks `sent`.
- **Invariants:**
  1. Unsent text is never returned to an agent (`AgentThread` has no field for unsent text).
  2. The server decides what is unsent.
  3. A thread is visible to agents when any human message in it has been sent.
  4. Standing verdict is derived from the reviewer's latest Approve or Request changes, otherwise Commented.
  5. An empty list never means approval; only `verdict: approve` does.
  6. Ledger entries are never evicted; full records refuse writes (AC33).
- **Submit endpoint:** `POST .../submissions` with required `Idempotency-Key` and 256 KiB body limit. Checks run in order: replay (including on retry after plan load), plan version check for Approve on a plan, changed content against browser's acknowledged list (`expected`), nothing-to-send, write and notify.
- **Plan text version (AC14):** SHA-256 over length-prefixed title, summary, body, dependencies, and note summary/body (prefix `v1-nats-` or `v1-file-`). Leaves out status, timestamps, tags, assignee, executor, and branch.
- **Agent feedback and notifications:** New-format reviews return submissions, standing verdicts, and `AgentThread` lists; `current_plan_version` and `approval_note` sit in the envelope outside paged `text`. Notifications cover a submission range, never drop deliveries, and serialize per review/session within 64 KiB.
- **Wait cursors:** `2.<number>.<32-char hash>`; old 32-char cursors remain valid within 10,000 submissions.
- **Mixed versions and rollback:** Pre-T3 binaries fail to decode new-format records with `503 review_unavailable`. Upgrade all instances and CLIs together; rolling back one step from T12/T14 keeps converted reviews working.

## Tasks and Statuses

- [x] **T1 (PR 1): Build all agent output from a dedicated type** (`completed`) — Added `AgentThread` and `agent_view(&ReviewDoc)` in `reviews/agent_view.rs`; all agent outputs switched without changing bytes.
- [x] **T2 (PR 2): Plan text version** (`COMPLETED`) — Added `PlanContent::version()` in `plan_source/version.rs` and `plan_version` in `PlanReviewView`.
- [x] **T3 (PR 3): Add the ledger, the upgrade, the derived state and the policy switch** (`COMPLETED`) — Added `ReviewLedger`, `upgrade`, `unsent`, `ReviewPolicy.submission_reviews`, and `serde_compat` tests.
- [x] **T4 (PR 4): Apply the new rules when a review has a ledger** (`closed`) — Applied ledger mutation, completion, `agent_version`, and `comment_deleted` rules.
- [x] **T5 (PR 5): Add `POST .../submissions` and the browser's view of send state** (`COMPLETED`) — Added `POST .../submissions`, 256 KiB limit, `UPDATE_HEADROOM` (128 bytes), `public_view.rs` serializer, and `comment_id`/`reply_id`/`replayed` fields.
- [x] **T6 (PR 6): `reviews_feedback` for ledger reviews and agent guidance** (`COMPLETED`) — Returned submissions, standing verdicts, `AgentThread`, and plan envelope fields; updated agent guidance and `plugins/harnx-review/skills/review/SKILL.md`.
- [x] **T7 (PR 7): Send only what a submit contains, with its verdict and message** (`COMPLETED`) — Added `delivery::submissions_text`, `SubmissionRange`, `delivery/line.rs`, and `PlanNaming` for long plan URLs.
- [x] **T7b (PR 7b): Reliable submission notifications** (`COMPLETED`) — Recovered external steering after an ended turn (`replay_prompt_admission`), added bounded retries in `notify.rs` (5 tries, 197 s backoff, `TRIES_AT_ONCE = 4`), and serialized order via `delivery/line.rs`.
- [x] **T7c (PR 7c): Show comment and reply text as Markdown** (`closed`) — Extracted `SafeMarkdown` and exported `CommentMarkdown` in `review-web/src/components/PlanMarkdown.tsx`; updated `CommentThread.tsx`, `PlanWorkspace.tsx`, `review.css`, `docs/development/web.md`, changeset, unit tests, and Playwright e2e tests. T10 and T11 reuse `CommentMarkdown` for submission messages.
- [ ] **T8 (PR 8): `harnx-review wait` for new-format reviews** (`open`) — Not started.
- [ ] **T9 (PR 9): Thread status badges** (`open`) — Not started.
- [ ] **T10 (PR 10): Submit panel and acknowledged list** (`open`) — Not started.
- [ ] **T11 (PR 11): Plan page can show new-format reviews** (`open`) — Not started.
- [ ] **T12 (PR 12): Switch plan reviews** (`open`) — Not started.
- [ ] **T13 (PR 13): Commit and local pages can show new-format reviews** (`open`) — Not started.
- [ ] **T14 (PR 14): Switch commit and local reviews** (`open`) — Not started.
- [ ] **T15 (PR 15): Remove the old path and finish the docs** (`open`) — Not started.

## Decisions and learnings

### Decisions
- User decisions D1-D14 and AC1-AC43 are in `review-comment-status-ux`.
- Older versions intentionally cannot read new-format records (returns 503 rather than dropping history or exposing drafts).
- Browser keeps a separate acknowledged list so live updates cannot silently approve another tab's change (AC31).
- Connecting the UI and flipping `submission_reviews` are separate PRs.
- Reply after agent completion reopens the thread; task dependencies count as plan text; deliveries are never dropped.

### Delivery History
- **PR 1 (T1):** Merged as #3804 (`bd4c78262`).
- **PR 2 (T2):** Merged as #3812 (`f9a8664e6`).
- **PR 3 (T3):** Merged as #3816 (`633c8dccd`).
- **PR 4 (T4):** Merged as #3817. Noted pre-existing flaky runtime test `nats_experiment_lost_lease_before_successor_metadata_write_cannot_enroll`.
- **PR 5 (T5):** Merged as #3819.
- **PR 6 (T6):** Merged as #3821 (`78c8af5b4`).
- **PR 7 (T7):** Merged as #3862.
- **PR 7b (T7b):** Merged as #3867 (`b4aeceba1`).
- **PR 7c (T7c):** Open as https://github.com/dobesv/harnx/pull/3877. Follow-ups wrap submit-bar selection actions on 320px viewports (CI uses wider fonts; T9-T12 should also test e2e with DejaVu Sans via `FONTCONFIG_FILE`), fail closed when `onSelectCidUrl` is passed without `knownCidUrls`, fall back to plain source for text nested deeper than 100 levels or failing to render (comments, replies, plans), and exclude footnote references in GFM-discarded table cells from plan-mode table padding budgets. Flaky e2e test noted as #3874. Left open: limit on total table rows; screen-reader name of tables shown as source. Next: PR 8 (T8) after merge.

### Technical Learnings by Task
- **Repository knowledge:** `ReviewStore::mutate`/`mutate_changed` uses 16-attempt CAS. `public_review` is the single browser serializer. Limits: 512 KiB review, 16 KiB comment, 300 comments, 100 replies, 128 KiB default HTTP body (256 KiB on `/submissions`), 64 KiB notification, 32 KiB feedback page. Quality limits: 300 lines/file, 60 lines/fn, 5 params.
- **T1 (`t1-agent-view`):** `agent_thread` and `agent_reply` destructure exhaustively; `AgentThread` field order matters for byte-range paging.
- **T2 (`t2-plan-version`):** `PlanContent::version()` uses `PlanOrigin::{Nats,File}` prefixes; issue links, `author`, and unknown front matter stay excluded. `versions_of_stored_text_are_pinned` pins hashes; any format change requires a new `v<N>` prefix.
- **T3 (`t3-ledger`):** `ReviewStore::decode_doc` checks format and upgrades in memory when covered by `submission_reviews`. Rules check `doc.ledger.is_some()`, never the policy. `sent.body` is `Some` only while current text differs from sent text.
- **T4 (`t4-rules`, `t4-docs-fix`):** `mark_visible_change` increments `version` and clears `agent_version`; `mark_unsent_change` pins `agent_version` first. `public_review` shows `completed && reopened_by.is_none()`. T12 must add "Changes that reviewers haven't submitted don't affect the version" to `reply` and `resolve` tool descriptions.
- **T5 (`t5-submissions`):** NATS counts revision headers toward the 512 KiB record cap; `UPDATE_HEADROOM` reserves 128 bytes. `413` responses name the limit. Submissions store key digests in the ledger and never evict them.
- **T6 (`t6-feedback`, `t6-plugin-skill-guidance`):** `feedback_revision` hashes unfiltered agent JSON (excluding plan fields) for ledger reviews. `unsubmitted_by` names only reviewers with unsent text. `PlanSource::text_version` avoids loading attachments.
- **T7 (`t7-notifications`, `t7-followup-long-plan-url`):** Admission id hashes `target_fields`, generation, submission number, and session. `submissions_text` caps threads then messages within 64 KiB; `PlanNaming` avoids repeating long plan URLs.
- **T7b (`t7b-reliable-delivery`):** External steering recovers from ended turns via broker-side tail fence. `notify.rs` runs up to 5 tries per step (2/15/60/120 s pauses), max 4 concurrent session deliveries (`TRIES_AT_ONCE`). Remaining gaps: long A2A fixed turns, in-memory retries, empty/used-up reservations. T8 follow-ups: shutdown test assertion, `sessions_for` unreadable-row test, queued follow-up concurrency test.
- **T7c (`t7c-comment-markdown`, `t7c-followups`):**
  - `SafeMarkdown` extracted in `review-web/src/components/PlanMarkdown.tsx`; `CommentMarkdown` exported for comments, replies, and future submission messages (T10/T11).
  - `PlanMarkdown` retains front-matter stripping, CommonMark line breaks, and heading levels. `CommentMarkdown` keeps leading `---`, turns single line breaks into `<br>`, and remaps `#`-`######` to `h3`-`h6`.
  - Raw HTML stays escaped; blocked/empty links render as inert `<span>` with `InsideLinkContext`; images never mount `<img>`; footnote IDs use `useId()`. `CidLinkProps` requires `knownCidUrls` with `onSelectCidUrl`, and runtime `canSelectCidUrl` fails closed (`Boolean(onSelectCidUrl && knownCidUrls?.has(url))`).
  - Preserves block HTML/JSX indentation via `data.hChildren`, surplus-cell tables as `<pre><code>`, unused/duplicate link and footnote definitions, code fence info-line meta, and non-sequential ordered-list numbers (`<li value={n}>`). Strips a single leading BOM for source-slice alignment.
  - `collectFirstBindings` and `resolveReachableAndCapTables` run one reachability/binding pass capping document-wide GFM table padding at `2_000` missing cells and hoisting active bindings from unused/duplicate footnotes. In plan mode, cells at index `>= align.length` that GFM drops are skipped so invisible footnote references cannot consume the padding budget.
  - Deep/hostile Markdown guard: rejects >500 consecutive `*`/`_`/`~` outside pure separator lines (`hasLongDelimiterRun`, splitting on both CR and LF), measures real mdast depth iteratively after `remarkGfm` (`remarkGuardDepth`, `MAX_MDAST_DEPTH = 100`, swapping deeper trees directly to `.rv-markdown-plain-fallback` without throwing), and wraps `<ReactMarkdown>` in `MarkdownErrorBoundary` (resetting when `body` or `commentMode` changes) so unexpected parse/render errors fall back to plain source for only that item.
  - Module-level `ScrollablePre`, `MarkdownTable`, and `MarkdownOl` strip `react-markdown`'s `node` prop and preserve wrapper DOM nodes across CID prop updates; `useHorizontalScrollable` keeps `tabIndex`/`role`/`aria-label` accurate via `ResizeObserver` and `MutationObserver`.
  - Ordered lists with 3+ digit markers get `.rv-ol-wide` and `--rv-ol-digits` so markers keep hanging indent without clipping. Non-task items in mixed task lists keep bullets. `.rv-submit-select-actions` wraps (`flex-wrap: wrap`) so buttons do not overflow 320px viewports. Footnotes heading uses `rv-sr-only`.
  - Checks recorded on this work: `tsc -b`, `oxlint`, `vitest` (240), `build`, `e2e` (20), `check_changesets`.
