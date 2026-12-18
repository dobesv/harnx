# Plan review in harnx-review (local mode)

## Summary

Let `harnx-review` (local mode) open a `cid:plan:` plan, show its Markdown items and attachments, collect comments, and deliver them to the linking agent session.

## Issue

- `#3517` (this work)
- `#3518` (deferred follow-up: reviewing plans/artifacts published as git blobs or orphan commits)

## Context

### Goals and Non-Goals

- G1: In local mode (`harnx-review --local-mode`), an agent can create a plan review for a `cid:plan:<agent>/<session>/<slug>` URL and get a loopback browser URL to give the user.
- G2: The plan review page lists the plan index, tasks, notes and attachments referenced from them. Markdown items can be shown as source (with line numbers) or rendered.
- G3: Users can add line-range comments on the Markdown source of any plan item, and item-level comments on a whole item.
- G4: Users can add whole-attachment comments on attachments. HTML attachments are previewed in a sandboxed iframe with no scripts and no same-origin access. Raster image attachments (the `cid.rs` allowlist, no SVG) are shown inline; other types show metadata only. All get whole-attachment threads.
- G5: Submitting delivers the selected comments (best effort, 64 KiB cap) to the session(s) that linked the plan for the current generation (see A5a), through `harnx-session-delivery`, the same way commit reviews are delivered today. The agent can answer with `reviews_reply` and `reviews_resolve`.
- G6: Comments record the item revision they were made against. When the item has changed since, the UI shows an "item changed since comment" flag; comments are not re-anchored automatically.
- G7: Hosted mode rejects plan review: the tool returns an error and the plan HTTP routes are not served (or return a clear error) outside local mode.
- NG1: No reviewing of plans stored as git blobs/orphan commits (`#3518`). Keep the plan content source a small internal abstraction so a git-backed source can be added later.
- NG2: No line comments on HTML attachment source, and no click-to-pin comments on rendered mockups.
- NG3: No editing plans from the review UI. No new transport for feedback.
- NG4: No hosted-mode access model mapping GitHub identities to harnx session owners.

Example: Daedalus writes a plan, calls `reviews_link_plan { plan_url: "cid:plan:pantheon%2Fdaedalus/<session>/plan-review-tooling" }`, gets `{ plan_url, url: "http://127.0.0.1:<port>/plans/<encoded>", generation }`, and gives the URL to the user. The user comments on lines 14-15 of `plan.md` and on the whole `mockup.html` attachment, clicks Submit, and Daedalus receives a steering message listing each comment's item URL, revision, line range, quote and body plus instructions to reply/resolve with `plan_url`.

Failure behavior:
- Plan URL not found or not a plan index URL: tool returns an error; no review document is created.
- Plans KV / attachments object store bucket missing: open the buckets with `optional_plans_bucket` / `optional_attachments_bucket` (never create them); return a clear "plan store unavailable" error.
- Attachment over the size bound or not referenced from the plan: the attachment route refuses it; the sidebar still lists it with an explanation where applicable.
- Hosted mode: `reviews_link_plan` returns an error stating plan review requires local mode.

### Repository Knowledge

- Review server: `crates/harnx-review` (Axum) plus `review-web/` (React, `@pierre/diffs`). Local mode (`src/local.rs`) connects NATS from `HARNX_NATS_URL`, uses a GitHub token file (`--github-token-file` / `HARNX_REVIEW_GITHUB_TOKEN_FILE`) for reviewer identity via `LocalAccess::actor()`, and launches per worker scope from `packages/pantheon/tool_servers/reviews.yaml`.
- Data model: `ReviewTarget`, `ReviewDoc`, `CommentAnchor`, `Snapshot` (`deny_unknown_fields`), `target_parts`/`target_key`, viewed state keys (`v.{target_key}.{generation}.{user_digest}`), and registrations (`r.{repo_id}.pushed.{head_sha}.s.{storage_key}`).
- Delivery: `src/reviews/mutation.rs` calls `delivery::spawn` on submit, capped at 64 KiB with deterministic admission IDs (`review-v1-<sha256>`), sent as steering admissions via `SessionDelivery::deliver_text`.
- Tools: `src/tools/specs.rs`, `src/tools/dispatch.rs`, `src/tools.rs`, `--list-tools` validated by `crates/harnx-runtime/src/config_check/tool_listing.rs`.
- Plan store: `crates/harnx-blob-store` (`optional_plans_bucket`, `plans::list_documents`, `plans::get_document`, `media::optional_attachments_bucket`, `resolve_bounded`).
- HTML preview CSP: `crates/harnx-serve/src/cid.rs` (`?preview` sandbox CSP). Frontend Markdown uses `react-markdown ^10.1.0` + `remark-gfm ^4.0.1`; styles use `review-web/src/styles/review.css`.

### Decisions and Design

User decisions:
- U1: Plan review is local mode only for v1. Git blob/orphan-commit review is deferred to `#3518`.
- U2: HTML attachments get whole-attachment comments only; line comments on attachment source are deferred.

Agent choices:
- A1: Add `ReviewTarget::Plan { plan_url: String }`, where `plan_url` is the canonical plan index URL (`cid:plan:<agent>/<session>/<slug>`, no `/tasks/` or `/notes/` suffix). Rejected: modelling plans as a fake `Repository`/`Snapshot`, which would break URL rebasing and key validation.
- A2: Plan content comes through a `PlanSource` trait yielding items `{ url, kind: index|task|note, title, markdown, revision }` and attachments `{ url, mime_type, size }`, implemented by `NatsPlanSource` over `harnx-blob-store`.
- A3a: Each reviewable item's source is the exact stored record from `harnx_blob_store::plans::get_document` (front matter included) and its revision is that record's KV revision. Rendered view strips front matter. Comment creation sends `{ item_url, revision, lines }`; the server returns 409 if the current revision differs, otherwise derives and stores `PlanQuote { start, end, text }`. Stale threads keep their stored quote and flag "item changed since comment".
- A3: Backward-compatible schema: `ReviewDoc.repository` becomes `Option<Repository>` (`skip_serializing_if = "Option::is_none"`). `CommentAnchor` supports `AnchorLocation::Git` (unchanged flat shape) and `AnchorLocation::Plan { plan: PlanAnchor }` where `PlanAnchor` carries `{ item_url, revision?, lines?, quote? }`. Attachment anchors never carry `lines` or `revision`.
- A4: Separate KV key namespaces: documents `p.{sha256(target)}`, viewed `v.p.{sha256(target)}...`, registrations `p.{sha256(target)}.s.{storage_key}`. Hash JSON only after `Value::sort_all_objects()`. Viewed tracking and live SSE `events` are out of scope for plan reviews in v1; the page uses explicit Refresh and reloads after mutations.
- A5: `reviews_link_plan { plan_url }` validates the URL, checks the plan exists, opens/reuses the review document, captures the caller's delivery route, writes a registration, and returns `{ plan_url, url, generation }`. Errors outside local mode.
- A5a: One review document per plan; submit fans out to every current-generation registration and uses `reviews/projection.rs::submitted_projection`. Preserves generation, caller identity, and session-incarnation checks.
- A6: `reviews_reply` and `reviews_resolve` accept flat optional `{ repo_id, head_sha }` or `{ plan_url }` (exactly one, validated at runtime, `additionalProperties: false`).
- A7: Submit on a `Plan` target delivers a prompt with plan URL, generation, and per-comment id, version, item URL, revision (with changed/deleted status), line range or whole-item/attachment marker, quote, body, and reply/resolve instructions. Uses a plan-distinct `review-v1-` admission ID and 64 KiB cap with bounded fallback.
- A8: Local-mode authorization: browser plan routes serve only plans with a review document created via `reviews_link_plan`, and attachments only when referenced by that plan's items.
- A9: HTML attachments use a preview route with sandbox CSP (matching `cid.rs`, no scripts) and `<iframe sandbox>` (no `allow-scripts` or `allow-same-origin`). Local security middleware emits `X-Frame-Options: SAMEORIGIN` and `frame-ancestors 'self'` only on the preview route, keeping `DENY` everywhere else. Inline images use the raster allowlist (no SVG); 8 MiB size bound (`PLAN_ATTACHMENT_BYTES`).
- A10: Frontend adds a `/plans/<encoded>` route and `PlanWorkspace.tsx` reusing `CommentThread` and `SubmitBar` plus existing CSRF/idempotency helpers. Rendered Markdown uses `react-markdown` + `remark-gfm` with raw HTML disabled.
- A11: Daedalus receives `reviews_link_plan`, `reviews_reply`, `reviews_resolve`, and gated plan-review guidance.
- A12: Mixed-version caveat accepted: older binaries fail to deserialize `plan` records; documented.
- A13: Plan capability is wired only in local mode (`LocalRuntime::router` and local `ToolDeps`). Direct navigation to `/plans/<encoded>` serves the packaged SPA shell with single `encodeURIComponent` / `decodeURIComponent` round-tripping `%2F`. Missing buckets return "plan store unavailable" without breaking diff review.

Visual: [Plan review page mockup](visual-b9756446053911150726835683a1baf9b10853740e64b0e78919d1362058918c.html).

## Prerequisites

- Local NATS (`nats-server` 2.15.3) and `review-web` pnpm toolchain.

## Tasks

- [x] `t1` — **T1: Plan target, schema and plan content source (backend)** (completed): Added `ReviewTarget::Plan`, backward-compatible `ReviewDoc.repository: Option<Repository>`, `CommentAnchor` `AnchorLocation::{Git, Plan}`, `p.` KV key namespaces, `PlanSource`/`NatsPlanSource` over `harnx-blob-store`, `cid:media:` link scanning, and `plan_quote`.
- [x] `t2` — **T2: Plan HTTP API (local mode only)** (completed): Mounted `/plans/{plan}` SPA shell, `GET /api/plans/{plan}`, `GET /api/plans/{plan}/attachment` (sandbox CSP + `SAMEORIGIN` framing exception + 8 MiB limit), and comment/reply/complete/submit routes in local mode only with 409 item-revision checks and server-side quoting.
- [x] `t3` — **T3: Tools, registration and delivery for plans** (completed): Added `reviews_link_plan`, extended `reviews_reply`/`reviews_resolve` with flat `plan_url` target support, and implemented `Delivery::deliver_plan` with best-effort revision status, `review-v1-` plan admission IDs, and 64 KiB fallback.
- [x] `t4` — **T4: review-web plan review page** (completed): Added `/plans/<encoded>` route, `PlanWorkspace.tsx`, `PlanSidebar.tsx`, `PlanMarkdown.tsx`, `CommentThread`/`SubmitBar` support, Vitest coverage, and `local_plan_fixture` Playwright E2E test.
- [x] `t5` — **T5: Agent prompts, docs and changeset** (completed): Updated `daedalus.md`, `shared/plan-review-feedback.md`, `shared/review-feedback-reviews.md`, `docs/deployment/review.md`, `crates/harnx-review/README.md`, runtime prompt/config tests, and `.changeset/plan-review-local-mode.md`.
- [x] `feedback-pagination` — **Paginate submitted feedback for plans and diffs** (completed): Replaced branch-only plan feedback reader with shared native/HTTP submitted-only projection and 32 KiB cursor pager (`reviews_feedback` and `GET /api/plans/{plan}/feedback`), removed agent-facing browser fallback prompts, and preserved delivery fences.
- [x] `pr3537-feedback` — **Address PR3537 compatibility and state-race findings** (completed): Restored explicit `source=github` machine query compatibility, legacy 64 KiB machine response compatibility with `byte_offset=0` paging opt-in, stale Submit conflict GET handling after SSE, replay deselection preservation, and `Idempotency-Key` retention across 409 retries.
- [x] `integrate-pr3531` — **Rebase onto merged PR3531 and adapt feedback pagination/retries** (completed): Rebased through `main` (`#3531` background preparation, `#3530`/`#3543` retired bash review clients/waiters, `#3540` Coeus), added native `reviews_feedback` support to Coeus, and adapted tests and docs to native-only workflows.
- [x] `pr3537-create-recovery` — **Recover uncertain plan-comment creates without losing selection or replay state** (completed): Kept ordered newest-first `planPayloads` candidate stack across `409` conflicts and `422 idempotency_key_reused` in `PlanWorkspace.tsx` (`retry_original` / `rebase` / `reconcile_original` with `Check rev N save` for out-of-range line drafts), replaced visibility heuristics with per-generation `explicitSelectionTouchedRef`, and upgraded the `500_commit` Vitest fixture.
- [x] `pr3537-submit-notice` — **Preserve rejected Submit notice after confirmation becomes stale** (completed): Added `formatStaleSubmitConflictNotice` in `reviewState.ts` and `submitConflictRef` tracking in `App.tsx` and `PlanWorkspace.tsx` so forward revision/generation changes clear stale `Confirm` actions while retaining a visible rejection error notice.
- [x] `pr3537-browser-release-notes` — **Document plan workspace fixes and keep scoped guidance linked** (completed): Reconciled `docs/development/web.md` invariant 6 with the `planPayloads` candidate stack, kept `review-web/AGENTS.md` linked to the owning guide without duplication, and scoped `.changeset/review-web-plan-fixes.md` (`harnx: patch`) to the follow-up changes.
- [x] `wrap-followup-changeset` — **Wrap follow-up changeset paragraph** (completed): Wrapped the detail paragraph of `.changeset/review-web-plan-fixes.md` to <=80 columns while keeping the 144-character release heading sentence unwrapped and preserving frontmatter and wording verbatim.

## Success Criteria

- End to end in local mode: an agent links a plan, the user opens the URL, comments on Markdown lines and on an HTML attachment, submits, and the agent receives one steering message and can reply/resolve.
- Changed-item flag shown for comments on stale revisions.
- Hosted mode refuses plan review.
- Existing commit-review records and tools behave as before.
- `cargo xtask test`, `cargo xtask quality`, clippy, and `review-web` checks all pass; changeset present.

## Decisions and learnings

- **Schema & KV key isolation**: `ReviewDoc.repository` is optional and `CommentAnchor` uses an untagged `AnchorLocation` enum so existing commit-review documents round-trip byte-for-byte. Plan documents and registrations live under `p.` prefixes, separate from `r.`, and JSON objects are sorted via `Value::sort_all_objects()` before hashing.
- **Per-item source & security boundaries**: Item comments index raw stored KV documents (front matter included) while Rendered view strips front matter and disables raw HTML and `<img>` fetching (`MarkdownImage` avoids triggering remote fetches across SPA navigation where `PLAN_PAGE_CSP` does not reload). `plan_source/links.rs` enforces CommonMark bounds and token boundaries around 64-hex `cid:media:` hashes in bounded time. `Delivery` isolates plan quotes inside `<quoted-plan-content>` with close-tag escaping and uses `Fence::reserve` across item lookups.
- **Shared submitted-feedback pagination & native-only convergence**: `reviews/feedback.rs` projects submitted-only feedback in <=32 KiB envelopes keyed by `generation` and raw KV `revision` (invalidating cursors on any KV write, including private drafts). Following upstream removals of bash review clients and waiters, workflows and Coeus/Daedalus prompts use native `reviews_*` tools directly, while machine HTTP reads preserve legacy <=64 KiB responses unless `byte_offset=0` is requested.
- **Uncertain plan-comment candidate stack (`fix/plan-review-tooling` follow-up)**: Because `Idempotency::create` checks `idempotency.seen` on `(&body, &item_url, &revision, &lines)` before `comment_anchor` (`409 plan_item_changed`), a same-key rebase can commit on the server and lose its response before a further item edit. `UnsettledAttempt.planPayloads` retains every deduplicated uncertain candidate newest-first across `409`s and steps back through them on `422 idempotency_key_reused` (`retry_original` -> `rebase` -> `reconcile_original`, or `Check rev N save` when lines fall out of range) until saved acknowledgement or exhaustion.
- **Selection & stale Submit rejection preservation**: Per-generation `explicitSelectionTouchedRef` ensures delayed fresh `POST` creates revealed earlier by `Refresh` auto-select unless explicitly toggled/cleared, while replays preserve deselection. Forward revision or generation advances in `App.tsx` and `PlanWorkspace.tsx` clear stale `Confirm` conflict prompts while preserving a visible `submit_conflict_stale` rejection notice via `formatStaleSubmitConflictNotice`.
- **Follow-up changeset wrapping**: Wrapped the detail paragraph of `.changeset/review-web-plan-fixes.md` to <=80 columns while keeping the 144-character first sentence intact on one line so `knope` renders a complete `####` release heading without changing frontmatter or wording.
- **Accepted non-blocking follow-ups**: Five items from the final `fix/plan-review-tooling` review remain intentionally deferred: (1) remount or `Refresh -> Submit subset -> retry` may reselect excluded own comments (`PlanWorkspace.tsx`); (2) with 3+ uncertain candidates, a generic 422 before checking an earlier candidate can display `"Earlier save at rev N already committed"` prematurely; (3) `410 review_expired` retains dead-generation candidates in `'rebase'`; (4) failed `Check rev N save` may not restore keyboard focus; (5) optional regression cases for `forceReplayOriginal=true` + `422`, consecutive identical uncertain failures, and transient `500`/network during `reconcile_original`.
