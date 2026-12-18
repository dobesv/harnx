# Plan review in harnx-review (local mode)

Let harnx-review (local mode) open a `cid:plan` plan, show its Markdown items and attachments, collect comments, and deliver them to the linking agent session.

## Summary
`harnx-review` currently reviews git diffs only. This change lets a user review a harnx plan (`cid:plan:` index, tasks and notes) and its attachments in the same local-mode review UI, leave comments, and submit them to the agent session that sent the review link. The existing comment, submit, delivery and reply/resolve pipeline is reused; plan content is read directly from NATS through `harnx-blob-store`. Planners (Daedalus) get the tool so users can mark up plans before execution.

## Issue
- https://github.com/dobesv/harnx/issues/3517 (this work)
- https://github.com/dobesv/harnx/issues/3518 (deferred follow-up: reviewing plans/artifacts published as git blobs or orphan commits)

## Context

### Goals and Non-Goals
- G1: In local mode (`harnx-review --local-mode`), an agent can create a plan review for a `cid:plan:<agent>/<session>/<slug>` URL and get a loopback browser URL to give the user.
- G2: The plan review page lists the plan index, tasks, notes and attachments referenced from them. Markdown items can be shown as source (with line numbers) or rendered.
- G3: Users can add line-range comments on the Markdown source of any plan item, and item-level comments on a whole item.
- G4: Users can add whole-attachment comments on attachments. HTML attachments are previewed in a sandboxed iframe with no scripts and no same-origin access. Raster image attachments (the `cid.rs` allowlist, no SVG) are shown inline; other types show metadata only. All get whole-attachment threads.
- G5: Submitting delivers the selected comments (best effort, 64 KiB cap) to the session(s) that linked the plan for the current generation (see A5a), through `harnx-session-delivery`, the same way commit reviews are delivered today. The agent can answer with `reviews_reply` and `reviews_resolve`.
- G6: Comments record the item revision they were made against. When the item has changed since, the UI shows an "item changed since comment" flag; comments are not re-anchored automatically.
- G7: Hosted mode rejects plan review: the tool returns an error and the plan HTTP routes are not served (or return a clear error) outside local mode.
- NG1: No reviewing of plans stored as git blobs/orphan commits (#3518). The plan content source should be a small internal abstraction so a git-backed source can be added later, but no git source is built now.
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
Researched on branch `dobesv/plan-review-tooling` @ `c5a5c22da`:
- Review server: `crates/harnx-review` (Axum) plus `review-web/` (React, `@pierre/diffs`).
- Local mode: `src/local.rs` `LocalRuntime::start` connects NATS from `HARNX_NATS_URL` (`src/local/settings.rs`), builds a jetstream context and `ReviewStore`. Requires a GitHub token file (`--github-token-file` / `HARNX_REVIEW_GITHUB_TOKEN_FILE`) for actor identity on writes and feedback reads.
- Data model: `ReviewTarget`, `ReviewDoc.repository`, `CommentAnchor`, `Snapshot`, `target_parts` / `target_key`, viewed state keys, and registrations.
- Delivery: `src/reviews/mutation.rs` calls `delivery::spawn` (`src/delivery.rs`) on submit. Prompt is plain text capped at 64 KiB with deterministic admission id `review-v1-<sha256>`.
- Plan store: `crates/harnx-blob-store` (`plans.rs`, `media.rs`, `resolve.rs`), URL schemes in `crates/harnx-core/src/cid_url.rs`.
- Frontend: `review-web/src/lib/routes.ts`, `CommentThread.tsx`, `SubmitBar.tsx`, `App.tsx`, `review-web/src/styles/review.css`.

### Decisions and Design
User decisions:
- U1: Plan review is local mode only for v1. Git blob/orphan-commit review is deferred to #3518.
- U2: HTML attachments get whole-attachment comments only; line comments on attachment source are deferred.

Agent choices:
- A1: Add `ReviewTarget::Plan { plan_url: String }` where `plan_url` is the canonical plan index URL.
- A2: Plan content comes through `PlanSource`, implemented for NATS (`harnx-blob-store`).
- A3a: Each reviewable item's source is the exact stored record content returned by `harnx_blob_store::plans::get_document` (front matter included) and its KV revision.
- A3: Backward-compatible schema: `ReviewDoc.repository` becomes `Option<Repository>` (`skip_serializing_if = "Option::is_none"`). `CommentAnchor` gains `PlanAnchor { item_url, revision?, lines?, quote? }`.
- A4: Separate KV key namespaces (`p.<sha256(target)>`, `p.<sha256(target)>.s.<storage_key>`, `v.p.<sha256(target)>.…`), hashed after `Value::sort_all_objects()`. No viewed/SSE tracking for plans in v1; page uses explicit Refresh and reloads after mutations.
- A5 / A5a: New tool `reviews_link_plan { plan_url }` registers the calling session for the current generation and fans out submit deliveries across current-generation registrations.
- A6: `reviews_reply` and `reviews_resolve` accept either `{ repo_id, head_sha }` or `{ plan_url }` (flat optional properties, `additionalProperties: false`).
- A7: Plan submit delivery builds a 64 KiB-capped prompt with plan header, item URL, revision, changed-since marker, line range or whole-item/attachment marker, quote, body, and reply/resolve instructions.
- A8: Browser plan routes only serve plans with an existing linked review document and attachments referenced from that plan's items.
- A9: HTML attachments are served with a sandbox CSP (`frame-ancestors 'self'`, `X-Frame-Options: SAMEORIGIN` on preview only; `DENY` elsewhere) and rendered in `<iframe sandbox>` without `allow-scripts` or `allow-same-origin`; 8 MiB attachment size limit.
- A10: Separate `PlanWorkspace` component and `/plans/<encoded>` route reusing `CommentThread`, `SubmitBar`, and CSRF/idempotency helpers; `react-markdown` + `remark-gfm` with raw HTML disabled.
- A11: Daedalus gets `reviews_link_plan`, `reviews_reply`, and `reviews_resolve` plus gated plan-review prompt guidance.
- A12: Mixed-version caveat: older binaries reading a `plan` review record fail to deserialize it.
- A13: Local-mode-only composition in `LocalRuntime::router` and `main.rs`; single `encodeURIComponent` / decode round-trip preserving `%2F` in agent segment.

Visual: [Plan review page mockup](visual-b9756446053911150726835683a1baf9b10853740e64b0e78919d1362058918c.html).

## Tasks
- [x] `t1` — T1: Plan target, schema and plan content source (backend) (`completed`): Added `ReviewTarget::Plan`, backward-compatible `ReviewDoc.repository: Option<Repository>`, `CommentAnchor` plan variant (`PlanAnchor` / `PlanQuote`), `p.` KV key namespaces, and `PlanSource` / `NatsPlanSource` over optional NATS buckets.
- [x] `t2` — T2: Plan HTTP API (local mode only) (`completed`): Mounted `/plans/{plan}`, `/api/plans/{plan}`, `/api/plans/{plan}/attachment`, and comment/reply/complete/submit routes only in local mode, with server-side anchor/quote validation, stale revision detection (`409 plan_item_changed`), sandbox CSP and `SAMEORIGIN` preview framing.
- [x] `t3` — T3: Tools, registration and delivery for plans (`completed`): Implemented `reviews_link_plan`, updated `reviews_reply` / `reviews_resolve` to accept `plan_url`, and added plan submit delivery with deterministic admission IDs and 64 KiB fallback.
- [x] `t4` — T4: review-web plan review page (`completed`): Added `/plans/<encoded>` routing, `PlanWorkspace`, `PlanSidebar`, `PlanMarkdown` (`react-markdown` + `remark-gfm`, no raw HTML or auto-fetched `<img>`), sandboxed attachment previews, and `local_plan_fixture` Playwright E2E coverage.
- [x] `t5` — T5: Agent prompts, docs and changeset (`completed`): Updated Daedalus tool grants and gated `shared/plan-review-feedback.md`, updated `shared/review-feedback-reviews.md`, `docs/deployment/review.md`, `crates/harnx-review/README.md`, runtime prompt/config checks, and changeset.
- [x] `feedback-pagination` — Paginate submitted feedback for plans and diffs (`closed`): Replaced branch-only plan feedback reader with shared `reviews_feedback` tool (`plan_url` or `repo_id`+`head_sha`) and HTTP pagination (`GET /api/plans/{plan}/feedback`, `byte_offset` on machine diff reads) using <=32 KiB envelopes, generation + raw KV revision pins (`409 feedback_changed` on mutation), submitted-only privacy, and removal of agent-facing browser fallback instructions.
- [x] `integrate-pr3531` — Rebase onto merged PR3531 and adapt feedback pagination/retries (`closed`): Rebased cleanly across PR #3531 (async review preparation + `503 preparing`), PR #3530/#3543/#3541 (native-only main removing retired Bash review clients and waiter), and PR #3540 (Coeus), adding `reviews_feedback` grant and inline pinned-pagination/privacy/no-browser guidance to `packages/pantheon/agents/coeus.md` with offline and prompt-render coverage.
- [ ] `pr3537-feedback` — Address PR3537 compatibility and state-race findings (`active`, review-approved): Restored `source=github` query compatibility and legacy 64 KiB machine read compatibility (with explicit `byte_offset=0` 32 KiB paging opt-in), fixed stale 409 Submit conflict GET after newer SSE state in `App.tsx`, preserved deselection on already-visible replay comments and kept unsettled `Idempotency-Key` across retry 409 in `PlanWorkspace.tsx`, and added delivery fence reservation and `#fragment` base-href link fixes. Both main integration and Coeus delta received Aristarchus approval.

## Decisions and learnings

### Architecture and post-merge follow-ups
- **Shared submitted-feedback pagination (`crates/harnx-review/src/reviews/feedback.rs`)**: Both plan and diff targets share a submitted-only projection and <=32 KiB byte pager via `reviews_feedback` and HTTP `GET /api/plans/{plan}/feedback` / machine diff `byte_offset`. Cursors pin `generation` and the review document's raw KV `revision` with no retained historical snapshot; any KV write (including private draft edits) returns `409 feedback_changed`, instructing callers to discard partial pages and restart.
- **Legacy machine compatibility**: Unnegotiated machine HTTP diff feedback reads retain the full structured JSON shape up to the 64 KiB `machine_json` cap, while `byte_offset=0` explicitly opts into <=32 KiB paged `submitted_review_json` chunks. Native `reviews_feedback` and local `GET /api/plans/{plan}/feedback` paginate automatically at 32 KiB.
- **Delivery fence and quote safety**: `delivery/fence.rs` reserves targets synchronously in `Delivery::spawn` across item lookups so pruning cannot drop active ordering state. Plan quotes in delivered prompts are wrapped in `<quoted-plan-content>` with escaped close tags (`src/delivery/plan_quote.rs`), and `plan_source/links.rs` enforces token boundaries and CommonMark reference-definition bounds for `cid:media:` discovery.
- **Frontend invariants (`review-web/`)**: `PlanWorkspace` isolates `planLoadSeqRef` unmount bumps, retains unsettled `Idempotency-Key` across retry 409/5xx while clearing stale `planPayload` on retry 409 to avoid duplicate creates, preserves deselection of already-visible comments on idempotent replay, pins `SubmitConflictState` by `(generation, revision)` across SSE updates, resolves `#fragment` links against `window.location.href` under `<base href>`, keys attachment previews on `refreshNonce`, and never mounts Markdown `<img>` tags so SPA navigation cannot bypass `PLAN_PAGE_CSP`.
- **Native-only rebase & Coeus integration**: Preserved main's removal of retired Bash review clients (#3530), waiter (#3543), and offline-agent validation framework (#3541). Dropped the obsolete Windows client transport commit and changeset. Updated Coeus (`packages/pantheon/agents/coeus.md`) to grant `reviews_feedback` and document pinned pagination, submitted-only privacy, and no browser fallback without changing Coeus's existing link/reply/resolve workflow.

### Nonblocking review follow-ups
- `PlanWorkspace.tsx`: if a late initial create commits after a retry 409, a subsequent unchanged Save hits `422 idempotency_key_reused`; optional UX polish to guide inspect/discard recovery.
- `docs/deployment/review.md` and prompt fragments: clarify readers/providers/binary upgrade order before Pantheon updates.
- `review-web/AGENTS.md` and `docs/development/web.md`: trim stale `planPayload` replay wording after a definitive retry 409.
- `feedback.rs` / `projection.rs`: confirm exact legacy 64 KiB boundary accounting where the additive `revision` field consumes bytes.
- `coeus.md` / `coeus.yaml`: optional per-paragraph `reviews_feedback` capability guard for partial inventories, stable protocol tokens in assertions, and minor parameter formatting polish.
