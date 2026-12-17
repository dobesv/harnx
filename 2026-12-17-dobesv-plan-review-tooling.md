# Plan review in harnx-review (local mode)

> Let `harnx-review` (local mode) open a `cid:plan` plan, show its Markdown items and attachments, collect comments, and deliver them to the linking agent session.

## Summary

`harnx-review` previously reviewed git diffs only. This change lets a user review a harnx plan (`cid:plan:` index, tasks and notes) and its attachments in the same local-mode review UI, leave comments, and submit them to the agent session that sent the review link. The existing comment, submit, delivery and reply/resolve pipeline is reused; plan content is read directly from NATS through `harnx-blob-store`. Planners (Daedalus) get the tool so users can mark up plans before execution.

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
- Plans KV / attachments object store bucket missing: open the buckets with `optional_plans_bucket` / `optional_attachments_bucket` (never create them); return a clear "plan store unavailable" error when `harnx_plans` is unavailable (and list attachments as unavailable if `harnx_attachments` is missing/unreadable).
- Attachment over the size bound or not referenced from the plan: the attachment route refuses it; the sidebar still lists it with an explanation where applicable.
- Hosted mode: `reviews_link_plan` returns an error stating plan review requires local mode.

### Repository Knowledge

Researched on branch `dobesv/plan-review-tooling` @ `c5a5c22da`:
- Review server: `crates/harnx-review` (Axum) plus `review-web/` (React, `@pierre/diffs`).
- Local mode: `src/local.rs` `LocalRuntime::start` connects NATS from `HARNX_NATS_URL` (`src/local/settings.rs`), builds a jetstream context and `ReviewStore`. It requires a GitHub token file (`--github-token-file` / `HARNX_REVIEW_GITHUB_TOKEN_FILE`) for reviewer identity (`ReviewAuthor::Github` from `LocalAccess::actor()`). Launched per worker scope from `packages/pantheon/tool_servers/reviews.yaml` (`--local-mode --addr 127.0.0.1:0`, `linger: never`).
- Data model: `ReviewTarget` (`src/model.rs`), `ReviewDoc` and `CommentAnchor` (`src/reviews/model.rs`), key validation in `src/reviews/validation.rs`, viewed state in `src/reviews/viewed.rs`, registrations in `src/reviews/registrations.rs`.
- Review-state HTTP routes (`src/reviews/api.rs`, `src/reviews/api/target.rs`): `/api/reviews/open` and `/api/reviews/{repo_id}/{head}/...`.
- Delivery: `src/reviews/mutation.rs` calls `delivery::spawn` (`src/delivery.rs`) on submit, capped at 64 KiB with deterministic admission ids (`review-v1-<sha256>`), sent as a steering admission via `SessionDelivery::deliver_text`.
- Tools: specs `src/tools/specs.rs`, dispatch `src/tools/dispatch.rs`, handlers `src/tools.rs`, `--list-tools` in `src/tools/listing.rs` (checked by `harnx-runtime/src/config_check/tool_listing.rs`).
- Plan store: `crates/harnx-blob-store` (`plans.rs`, `media.rs`, `resolve.rs`) and `crates/harnx-core/src/cid_url.rs`. `harnx-review -> harnx-blob-store` creates no dependency cycle.
- Attachments: `cid:media:` links in plan/task/note bodies. `crates/harnx-serve/src/cid.rs` serves `?preview` with a sandbox CSP.
- Frontend: routes in `review-web/src/lib/routes.ts`, comment UI in `CommentThread.tsx` and `SubmitBar.tsx`, `App.tsx` owns review dispatch and CSRF/epoch/idempotency helpers. Styles/tokens in `review-web/src/styles/review.css`.
- Agent prompts: `packages/pantheon/agents/atlas.md` and `sisyphus.md` list `reviews_*` tools and include `shared/review-feedback-reviews.md` gated on `reviews_link`. `daedalus.md` previously had no `reviews_*` tools.

### Decisions and Design

- A1: Add a dedicated `ReviewTarget::Plan { plan_url: String }` variant, where `plan_url` is the canonical plan index URL (`cid:plan:<agent>/<session>/<slug>`, no `/tasks/` or `/notes/` suffix).
- A2: Plan content comes through a small internal trait (`PlanSource`) yielding items `{ url, kind: index|task|note, title, content, revision }` and attachments `{ url, mime_type, size, unavailable, referenced_by }`. Only NATS (`NatsPlanSource` via `harnx-blob-store`) is implemented now as the seam for #3518.
- A3a (item source and revision contract): Each reviewable item's source is the stored record content returned by `harnx_blob_store::plans::get_document` for that item's own KV key (front matter included), and its revision is that record's KV revision. Line numbers are 1-based over that content; Rendered view strips front matter. Comment creation sends `{ item_url, revision, lines }`; the server re-reads the item, returns 409 if the current revision differs, otherwise derives and stores `PlanQuote { start, end, text }` server-side. Stale threads keep and display their stored quote with "item changed since comment" and are never re-anchored automatically.
- A3: Backward-compatible schema: `ReviewDoc.repository` becomes `Option<Repository>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`). `CommentAnchor` supports both `Git` (unchanged flat shape) and `Plan { plan: PlanAnchor }`. `PlanAnchor { item_url, revision?, lines?, quote? }`: attachment anchors never carry `revision`, `lines`, or `quote`.
- A4: Separate KV key namespaces: review documents `p.<sha256(target)>`, viewed `v.p.<sha256(target)>...`, registrations `p.<sha256(target)>.s.<storage_key>`. Hash JSON only after `Value::sort_all_objects()`. Viewed/collapsed tracking and live `events` SSE are out of scope for plan reviews in v1; the page has an explicit Refresh control and reloads after each mutation.
- A5: New tool `reviews_link_plan { plan_url }` mirrors `reviews_link`: validates the URL, checks the plan exists, opens/reuses the review document, captures the caller's delivery route with `harnx_session_delivery::capture_route`, writes a registration, and returns `{ plan_url, url, generation }`. Returns an error outside local mode.
- A6: `reviews_reply` and `reviews_resolve` accept either `{ repo_id, head_sha }` or `{ plan_url }` as flat optional fields (`additionalProperties: false`, validated at runtime).
- A5a (recipients and submit semantics): One review document per plan (keyed by `plan_url`). Submit fans out to every current-generation registration using the existing submit/projection semantics (`submitted_feedback`). Preserves registration generation, caller identity, and session-incarnation checks.
- A7: Submit on a `Plan` target triggers delivery with plan header, per-comment item URL, revision (and "changed since" / "no longer exists" / "current revision unknown" status), line range or whole-item/attachment marker, `<quoted-plan-content>`-framed quote, body, and instructions to use `reviews_reply`/`reviews_resolve` with `plan_url`. Deterministic admission id with `"plan"` prefix; 64 KiB cap with shared-room body/quote truncation (`compact.rs`).
- A8: Local-mode authorization: browser plan routes only serve plans that have a review document created through `reviews_link_plan`, and attachments only when the canonical `cid:media:` URL is referenced from that plan's items.
- A9: HTML attachments are served with a CSP matching `harnx-serve`'s cid preview policy plus `frame-ancestors 'self'` and `X-Frame-Options: SAMEORIGIN` on the preview route only (all other routes stay `X-Frame-Options: DENY`), shown in `<iframe sandbox>` without `allow-scripts` or `allow-same-origin`. Raster images use the `cid.rs` allowlist (SVG excluded); other types show metadata only. Size bound: 8 MiB (`PLAN_ATTACHMENT_BYTES`).
- A10: Frontend: `/plans/<encoded>` route and dedicated `PlanWorkspace.tsx` reusing `CommentThread`, `SubmitBar`, and CSRF/idempotency helpers. Rendered Markdown uses `react-markdown` + `remark-gfm` with raw HTML disabled and no automatic `<img>` fetching.
- A13 (composition points): Wired only in local mode (`LocalRuntime::router` and local tool deps). Direct navigation to `/plans/<encoded>` serves the packaged SPA shell with single `encodeURIComponent`/`decodeURIComponent` round-tripping `%2F` in the agent segment. Missing plan buckets return `plan_store_unavailable` without breaking diff review.
- A12: Mixed-version caveat accepted and documented in `docs/deployment/review.md`.

Visual: [Plan review page mockup](visual-b9756446053911150726835683a1baf9b10853740e64b0e78919d1362058918c.html).

## Prerequisites

- Local NATS (`nats-server` 2.15.3) and `review-web` toolchain (`pnpm`).

## Tasks

- [x] **T1: Plan target, schema and plan content source (backend)** (`pantheon/hephaestus`)
  - Added `harnx-blob-store` to `crates/harnx-review/Cargo.toml`, `ReviewTarget::Plan`, `Option<Repository>` on `ReviewDoc`, untagged `AnchorLocation::Git | Plan`, `PlanAnchor`/`PlanQuote`, `p.` key namespaces, and `PlanSource`/`NatsPlanSource` (`src/plan_source.rs`, `links.rs`, `nats.rs`).
- [x] **T2: Plan HTTP API (local mode only)** (`pantheon/hephaestus`)
  - Added `/plans/{plan}` SPA shell route (`src/http/assets.rs`) with `PLAN_PAGE_CSP` (`img-src 'self' data: blob:`), `/api/plans/{plan}` read view, `/api/plans/{plan}/attachment` preview with sandbox CSP and `SameOriginFraming`, comment/reply/complete/submit routes (`src/reviews/api/plan.rs`), server-side anchor/revision/line validation and quote derivation, and `docs/state-api.md` updates.
- [x] **T3: Tools, registration and delivery for plans** (`pantheon/hephaestus`)
  - Added `reviews_link_plan`, extended `reviews_reply`/`reviews_resolve` to accept `plan_url` or `repo_id`+`head_sha`, wired `ToolDeps.plans` in local mode only, implemented `deliver_plan` (`src/delivery/plan.rs`, `plan_quote.rs`), and added integration tests in `tests/it/local_mode/{tools,delivery}`.
- [x] **T4: review-web plan review page** (`pantheon/iris`)
  - Added `react-markdown` and `remark-gfm`, `/plans/<encoded>` route parsing, `PlanWorkspace.tsx`, `PlanSidebar.tsx`, `PlanMarkdown.tsx`, `SubmitBar.tsx` plan wording, unit specs (`planReview.spec.tsx`), and local-mode Playwright E2E (`local_plan_fixture.rs` + `plan.spec.ts`).
- [x] **T5: Agent prompts, docs and changeset** (`pantheon/arachne`)
  - Updated `packages/pantheon/agents/daedalus.md`, added `packages/pantheon/agents/shared/plan-review-feedback.md`, updated `review-feedback-reviews.md`, `docs/deployment/review.md`, `crates/harnx-review/README.md`, `.changeset/plan-review-local-mode.md`, and `harnx-runtime` prompt/config tests.

## Success Criteria

- End to end in local mode: agent links a plan, user opens the URL, comments on Markdown lines and HTML attachment, submits, agent receives steering message and replies/resolves.
- Changed-item flag and stored quote shown for comments on stale revisions.
- Hosted mode refuses plan review.
- Existing commit-review records and tools behave as before.
- `cargo xtask test`, `cargo xtask quality`, clippy, changeset check, and `review-web` checks pass.

## Decisions and learnings

### Backend schema, source & HTTP API (`T1`, `T2`, `T3`)
- **Serde compatibility**: `ReviewDoc.repository` is `Option<Repository>` (`skip_serializing_if = "Option::is_none"`). `CommentAnchor` flattens an untagged `AnchorLocation` (`Git(Box<GitAnchor>)` | `Plan { plan: PlanAnchor }`), preserving JSON compatibility for existing commit/local_commit/worktree records while keeping `PlanAnchor` strict (`deny_unknown_fields`).
- **Key isolation**: Plan documents use `p.<sha256(sorted target JSON)>`, viewed uses `v.p.<hex>.<gen>.<user>`, and registrations use `p.<hex>.s.<storage_key>`, never colliding with `r.*` git keys.
- **Per-record source & quote contract**: Line numbers index the full stored KV document (front matter included); Rendered view strips front matter. Quotes are derived server-side (`plan_quote`) with 201-line / 16 KiB limits. Comment creation verifies the plan index exists first (`404 plan_not_found`) before quoting index, task, or note anchors, and returns `comment_id` in `{revision, review, comment_id}` (also preserved in `IdempotencyRecord.created`).
- **Link discovery & canonical CID matching**: `plan_source/links.rs` scans for canonical `cid:media:<agent>/<sid>/<64-hex>` tokens bounded on both sides, rejecting `cid:media:` embedded in URL queries/fragments or invalid reference definitions (using bounded lookback up to CommonMark's 999-char label limit). `parse_canonical` enforces canonical spelling on both comment creation and attachment previews.
- **Degraded attachment metadata & lookup**: `NatsPlanSource` opens `harnx_attachments` only when items link media, runs up to 8 metadata lookups concurrently with a 5s timeout each, and distinguishes `Missing` (`NotFound`/deleted) from `Unavailable` (missing bucket, timeout, or broker error -> `reason: "unavailable"` in view, `503 attachment_unavailable` on preview), while missing `harnx_plans` yields `503 plan_store_unavailable`.
- **Bounded JSON responses**: `http.rs` `json_within` serializes directly into a bounded writer (8 MiB limit) without building the full string first, returning `413 resource_limit` (`plan_too_large`) when exceeded.
- **Delivery fencing, compaction & hardening**:
  - `src/delivery/fence.rs` and `outbox.rs` serialize deliveries per review target across `fenced_send` (shared by commit and plan delivery) and drop older-revision deliveries once a newer KV revision has reached at least one session log (`Admitted::delivered()`).
  - Over 64 KiB, `src/delivery/plan/compact.rs` preserves comments with shared room (1 KiB floor per comment, quote <= 1/4 of share, bounded char-boundary truncation) before falling back to `... and N more`.
  - `deliver_plan` looks up current item revisions concurrently (`changed since; current revision N`, `the item no longer exists`, or `current revision unknown`), frames quotes inside `<quoted-plan-content>...</quoted-plan-content>` (`plan_quote.rs`), and uses a `"plan"`-prefixed deterministic admission digest.

### Frontend & E2E invariants (`T4`)
- **Route & hash navigation**: `parseCompareRoute` checks `!(parts.length >= 4 && parts[2] === 'compare')` so a GitHub owner literally named `plans` still resolves to compare routes, while `/plans/<encoded>` decodes once via `decodeURIComponent` and validates canonical `cid:plan:` URLs preserving `%2F`. `App.tsx` ignores hash-only `popstate` transitions so GFM footnote/fragment jumps don't reset compare/plan view state.
- **Image & Markdown safety**: Client-side navigation from commit pages to plan pages bypasses `PLAN_PAGE_CSP`, so `PlanMarkdown` overrides `img` to never mount `<img>` tags (using `InsideLinkContext` to avoid nested `<a>` tags). Each `PlanMarkdown` instance uses a per-instance `useId()` `clobberPrefix` and remaps `footnote-label` / `aria-describedby` so footnote links stay scoped to their own card, and opens fragment links in the same tab while external links use `target="_blank" rel="noopener noreferrer"`.
- **Concurrency, conflict & focus invariants**:
  - `PlanWorkspace` fences full-view `GET` results and 409 submit-conflict refreshes by both `isCurrentEpoch` and `planLoadSeqRef`, decoupling `setSubmitConflict` from `applyFullPlanView` so superseded same-epoch conflict refreshes don't overwrite newer views or show stale `revision N -> N` banners.
  - `planLoadSeqRef` owns `planLoading` cleanup in `finally`, and an isolated `[]`-dependency unmount cleanup bumps `planLoadSeqRef.current += 1` so plan-to-plan remounting ignores the old workspace's pending `GET`.
  - Read-epoch mutation busy flags use per-request tokens (`readBusyTokenRef`), and line range edits are blocked while an item's line draft save is in flight (`createBusyKeys`).
  - Line drafts (`ActivePlanLineComposer`) capture their baseline `revision`; after `plan_item_changed` (or restored drafts without a baseline), saving requires explicit `Confirm rev N` (or selecting a new range), or cancellation when out of range.
  - `handleCreatePlanComment` auto-selects only the exact `comment_id` returned by the server. Stale line comments (from `stale_comments` or `comment.anchor.plan?.revision !== item.revision`) always stay detached in `.rv-file-annotations` with their stored quote.
  - Mobile sidebar dismissal restores focus to `Items` (`itemsButtonRef`), and mobile item/attachment selection focuses the target card.
- **Playwright fixture shutdown**: `fixture_cli::shutdown_signal()` handles both `ctrl_c()` and Unix `SIGTERM` for clean `startCargoFixture` teardown, and `plan.spec.ts` wraps browser setup in `try/finally` around `fixture.stop()`.

### Prompts, docs & verification (`T5`, CodeRabbit & rebase)
- `daedalus.md` gains `reviews_link_plan`, `reviews_reply`, and `reviews_resolve`, gating `{{plan_review_feedback}}` on `reviews_link_plan` via `selectattr`.
- `docs/deployment/review.md` documents local-mode requirements (`HARNX_REVIEW_GITHUB_TOKEN_FILE`), `harnx_plans`/`harnx_attachments` read access, sandboxed preview CSP/framing, 8 MiB bound, 64 KiB compact feedback cuts, and the mixed-version caveat.
- Verified on rebased `d3033caee` (base `7c75f802c`): `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `nextest -p harnx-review -p harnx-runtime` (4558/4559; `shipped_packages_validate_cleanly` passes with `PATH=target/debug`), `scripts/check_changesets.py` OK, `cargo xtask quality` 0 added vs `7c75f802c`, and `review-web` `tsc -b`, `oxlint`, `vitest` (138/138), `pnpm build`, and Playwright E2E (`packaged.spec.ts` + `plan.spec.ts`).
